//! Chimes for AC692N and AC690N chips: MP3, 16 kHz mono at 24 kbit/s, like the ones that
//! the modules come with.

use crate::audio::{prepare, read_wav};
use anyhow::{anyhow, bail, ensure, Context, Result};
use mp3lame_encoder::{Bitrate, Builder, FlushGap, Mode, MonoPcm, Quality};
use std::path::Path;

/// Samples per second.
const RATE: u32 = 16000;
/// Size of one second at the bit rate used for new chimes.
pub const BYTES_PER_SECOND: usize = 3000;

/// Encode samples as MP3, with the same settings as the original chimes.
pub fn encode(samples: &[i16]) -> Result<Vec<u8>> {
    let fail = |e| anyhow!("the MP3 encoder failed: {e:?}");
    let mut b = Builder::new().context("cannot start the MP3 encoder")?;
    b.set_num_channels(1).map_err(fail)?;
    b.set_sample_rate(RATE).map_err(fail)?;
    b.set_output_sample_rate(std::num::NonZeroU32::new(RATE)).map_err(fail)?;
    b.set_mode(Mode::Mono).map_err(fail)?;
    b.set_brate(Bitrate::Kbps24).map_err(fail)?;
    b.set_quality(Quality::Best).map_err(fail)?;
    b.set_to_write_vbr_tag(false).map_err(fail)?;
    let mut enc = b.build().map_err(fail)?;
    let mut out = Vec::with_capacity(
        mp3lame_encoder::max_required_buffer_size(samples.len()) + 7200,
    );
    enc.encode_to_vec(MonoPcm(samples), &mut out)
        .map_err(|e| anyhow!("the MP3 encoder failed: {e:?}"))?;
    enc.flush_to_vec::<FlushGap>(&mut out)
        .map_err(|e| anyhow!("the MP3 encoder failed: {e:?}"))?;
    ensure!(is_mono(&out)?, "internal check of the MP3 failed");
    Ok(out)
}

/// Check that an MP3 is complete and not above 24 kHz, and tell whether it is
/// mono.
pub fn is_mono(d: &[u8]) -> Result<bool> {
    measure(d).map(|(_, mono)| mono)
}

/// How long an MP3 plays.
pub fn seconds(d: &[u8]) -> Result<f64> {
    measure(d).map(|(seconds, _)| seconds)
}

/// Go through all the frames of an MP3. Returns how long it plays, and whether
/// it is mono. Some modules come with stereo chimes.
fn measure(d: &[u8]) -> Result<(f64, bool)> {
    let mut at = 0;
    if d.starts_with(b"ID3") {
        ensure!(d.len() > 10, "it is cut short");
        at = 10 + d[6..10].iter().fold(0, |n, &b| n << 7 | (b & 0x7F) as usize);
    }
    let (mut secs, mut first, mut mono) = (0.0, None, true);
    while at < d.len() {
        if first.is_some() && d[at..].starts_with(b"TAG") {
            break;
        }
        let h = d.get(at..at + 4).context("it is cut short")?;
        ensure!(
            h[0] == 0xFF && h[1] & 0xE0 == 0xE0 && h[1] & 6 == 2,
            "it is not an MP3 file, or it is damaged"
        );
        let rate = match (h[1] >> 3 & 3, h[2] >> 2 & 3) {
            (2, i @ 0..=2) => [22050, 24000, 16000][i as usize],
            (0, i @ 0..=2) => [11025, 12000, 8000][i as usize],
            (3, 0..=2) => bail!("its sample rate is too high for the module"),
            _ => bail!("it is not an MP3 file, or it is damaged"),
        };
        mono &= h[3] >> 6 == 3;
        ensure!(*first.get_or_insert(rate) == rate, "its sample rate changes");
        let kbps =
            [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0]
                [(h[2] >> 4) as usize];
        ensure!(kbps > 0, "it uses an unknown bit rate");
        at += 72 * kbps * 1000 / rate + (h[2] >> 1 & 1) as usize;
        secs += 576.0 / rate as f64;
    }
    ensure!(first.is_some() && at <= d.len(), "it is cut short");
    Ok((secs, mono))
}

/// Read a chime for the module: a WAV file, or an MP3 saved by `export`.
pub fn load(path: &Path, raw: bool) -> Result<Vec<u8>> {
    if crate::audio::has_extension(path, "mp3") {
        let d = std::fs::read(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        is_mono(&d).with_context(|| {
            format!(
                "cannot use {0} as it is.\nConvert it first: ffmpeg -i \
                \"{0}\" -c:a pcm_s16le chime.wav\nCause",
                path.display()
            )
        })?;
        return Ok(d);
    }
    let (samples, rate) = read_wav(path)?;
    let pcm = prepare(&samples, rate, RATE, raw)
        .with_context(|| format!("cannot use {}", path.display()))?;
    encode(&pcm)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::tests::sine;

    /// New chimes must look like the original ones to the module.
    #[test]
    fn encodes_like_the_originals() {
        let pcm =
            prepare(&sine(44100, 800.0, 1.0), 44100, RATE, false).unwrap();
        let mp3 = encode(&pcm).unwrap();
        // Same first header as the module's own chimes.
        assert_eq!(mp3[..4], [0xFF, 0xF3, 0x38, 0xC4]);
        let s = seconds(&mp3).unwrap();
        assert!((1.15..1.35).contains(&s), "{s}");
        assert_eq!(mp3.len(), (s * BYTES_PER_SECOND as f64).round() as usize);
    }

    /// Damaged and cut-off files are refused, and stereo is recognised.
    #[test]
    fn rejects_other_files() {
        let mp3 = encode(
            &prepare(&sine(16000, 800.0, 0.5), 16000, RATE, false).unwrap(),
        )
        .unwrap();
        for (at, value) in [(1, 0xFB), (0, 0), (216, 0)] {
            let mut bad = mp3.clone();
            bad[at] = value;
            assert!(is_mono(&bad).is_err());
        }
        assert!(is_mono(&mp3).unwrap());
        let mut stereo = mp3.clone();
        stereo[3] = 0x44;
        assert!(!is_mono(&stereo).unwrap());
        assert!(
            seconds(&mp3[..mp3.len() - 1]).is_err()
                && seconds(&[]).is_err()
                && seconds(b"ID3").is_err()
        );
    }
}
