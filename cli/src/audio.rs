//! Audio work that both chime formats need: reading WAV files and preparing
//! the sound. `wtg` and `mp3` do the encoding.

use anyhow::{bail, ensure, Context, Result};
use std::path::Path;

/// Whether a file name ends in `ext`, in capitals or not.
pub fn has_extension(path: &Path, ext: &str) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

/// Read a WAV file and mix it to mono. Returns the samples, from -1 to 1, and
/// the sample rate.
pub fn read_wav(path: &Path) -> Result<(Vec<f32>, u32)> {
    let mut r = match hound::WavReader::open(path) {
        Ok(r) => r,
        Err(hound::Error::IoError(e))
            if e.kind() == std::io::ErrorKind::NotFound =>
        {
            bail!("cannot find {}", path.display())
        }
        Err(e) => bail!(
            "{} is not a WAV file this program can read ({e}).\nConvert it \
            first: ffmpeg -i \"{}\" -c:a pcm_s16le chime.wav",
            path.display(),
            path.display()
        ),
    };
    let spec = r.spec();
    let bad = || format!("{} is damaged", path.display());
    let all: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => {
            r.samples::<f32>().collect::<Result<_, _>>().with_context(bad)?
        }
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1i64 << (spec.bits_per_sample - 1)) as f32;
            r.samples::<i32>()
                .map(|s| s.map(|v| v as f32 * scale))
                .collect::<Result<_, _>>()
                .with_context(bad)?
        }
    };
    let ch = spec.channels.max(1) as usize;
    Ok((
        all.chunks_exact(ch)
            .map(|f| f.iter().sum::<f32>() / ch as f32)
            .collect(),
        spec.sample_rate,
    ))
}

/// Make a sound ready for encoding: change its sample rate to `to` and, unless
/// `raw`, trim the silence and even out the volume.
pub fn prepare(
    samples: &[f32],
    rate: u32,
    to: u32,
    raw: bool,
) -> Result<Vec<i16>> {
    ensure!(!samples.is_empty() && rate > 0, "it contains no sound");
    ensure!(
        samples.iter().all(|s| s.is_finite()),
        "it contains invalid samples"
    );
    ensure!(
        samples.len() as u64 <= 60 * rate as u64,
        "it is longer than a minute"
    );
    let mut s = resample(samples, rate, to);
    if !raw {
        let peak = s.iter().fold(0f32, |m, v| m.max(v.abs()));
        ensure!(peak > 0.001, "it is silent");
        let loud = |v: &f32| v.abs() > peak * 0.005;
        let (first, last) = (
            s.iter().position(loud).unwrap(),
            s.iter().rposition(loud).unwrap(),
        );
        // The amplifier may need a moment to switch on, and the end must not
        // click.
        let mut t = vec![0.0; to as usize / 10];
        t.extend(s[first..=last].iter().map(|v| v * 0.7 / peak));
        t.extend(vec![0.0; to as usize / 20]);
        s = t;
    }
    Ok(s.iter()
        .map(|v| (v * 32767.0).round().clamp(-32768.0, 32767.0) as i16)
        .collect())
}

/// Change the sample rate without adding noise (windowed-sinc filter).
fn resample(x: &[f32], rate: u32, to: u32) -> Vec<f32> {
    if rate == to {
        return x.to_vec();
    }
    use std::f64::consts::PI;
    const LOBES: f64 = 24.0;
    let step = rate as f64 / to as f64;
    // Cut-off as a fraction of the input rate: just below the lower Nyquist
    // limit.
    let cut = 0.5 * 0.94 * (1.0 / step).min(1.0);
    let half = LOBES / (2.0 * cut);
    let n = (x.len() as f64 / step).ceil() as usize;
    (0..n)
        .map(|i| {
            let t = i as f64 * step;
            let from = (t - half).ceil().max(0.0) as usize;
            let to = ((t + half).floor() as usize).min(x.len() - 1);
            let mut sum = 0.0;
            for (k, v) in x.iter().enumerate().take(to + 1).skip(from) {
                let d = k as f64 - t;
                let a = 2.0 * PI * cut * d;
                let sinc = if a.abs() < 1e-9 { 1.0 } else { a.sin() / a };
                let w = 0.42
                    + 0.5 * (PI * d / half).cos()
                    + 0.08 * (2.0 * PI * d / half).cos();
                sum += *v as f64 * sinc * w;
            }
            (sum * 2.0 * cut) as f32
        })
        .collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A pure tone, as test input.
    pub fn sine(rate: u32, hz: f64, secs: f64) -> Vec<f32> {
        (0..(rate as f64 * secs) as usize)
            .map(|i| {
                (i as f64 / rate as f64 * hz * std::f64::consts::TAU).sin()
                    as f32
                    * 0.5
            })
            .collect()
    }
    /// How loud some samples are.
    fn level(s: &[f32]) -> f32 {
        (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt()
    }

    /// Voice passes unchanged, and what is too high is removed.
    #[test]
    fn resampling_keeps_the_voice_band_only() {
        for rate in [8000, 11025, 16000, 44100, 48000] {
            let s = resample(&sine(rate, 1000.0, 0.5), rate, 8000);
            assert!((s.len() as i32 - 4000).abs() <= 1, "{rate}");
            assert!((level(&s[400..3600]) - 0.3535).abs() < 0.01, "{rate}");
        }
        let s = resample(&sine(44100, 6000.0, 0.5), 44100, 8000);
        assert!(level(&s[400..3600]) < 0.001);
    }

    /// Empty, silent and very long sounds are refused.
    #[test]
    fn rejects_unusable_audio() {
        assert!(prepare(&[], 8000, 8000, false).is_err());
        assert!(prepare(&[0.0; 8000], 8000, 8000, false).is_err());
        assert!(prepare(&[0.1; 8000 * 61], 8000, 8000, false).is_err());
    }
}
