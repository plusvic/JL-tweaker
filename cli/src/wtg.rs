//! Chimes for AC695N and AC696N chips, in JieLi's WTG format.
//!
//! WTG is G.729, a telephone codec (8 kHz mono, 8 kbit/s, 10 bytes per 10 ms),
//! with another bit order: each value is stored lowest bit first, and the
//! pitch parity bit is not used. So a library does the encoding, and this
//! module changes the order.

use crate::audio::{has_extension, prepare, read_wav};
use anyhow::{ensure, Context, Result};
use g729_sys::{Decoder, Encoder};
use std::path::Path;

/// Samples per second.
const RATE: u32 = 8000;
/// Samples in one frame.
const FRAME: usize = 80;
/// Size of one encoded frame.
const FRAME_BYTES: usize = 10;
/// Bits per value, in the order both formats use.
const WIDTHS: [u32; 11] = [8, 10, 8, 1, 13, 4, 7, 5, 13, 4, 7];
/// Position in `WIDTHS` of the pitch value.
const PITCH: usize = 2;
/// Position in `WIDTHS` of the pitch parity bit.
const PARITY: usize = 3;

/// How long a chime plays.
pub fn seconds(data: &[u8]) -> f64 {
    data.len() as f64 / 1000.0
}

/// Turn one standard G.729 frame into a WTG frame.
fn to_wtg(frame: &[u8]) -> [u8; FRAME_BYTES] {
    let bits = frame.iter().fold(0u128, |v, &b| v << 8 | b as u128);
    let (mut out, mut left, mut at) = (0u128, 80, 0);
    for (i, w) in WIDTHS.iter().enumerate() {
        left -= w;
        let value = if i == PARITY { 0 } else { bits >> left & ((1 << w) - 1) };
        out |= value << at;
        at += w;
    }
    out.to_le_bytes()[..FRAME_BYTES].try_into().unwrap()
}

/// Turn one WTG frame into a standard G.729 frame.
fn from_wtg(frame: &[u8]) -> [u8; FRAME_BYTES] {
    let mut bits = frame.iter().rev().fold(0u128, |v, &b| v << 8 | b as u128);
    let (mut out, mut pitch) = (0u128, 0u128);
    for (i, w) in WIDTHS.iter().enumerate() {
        let mut value = bits & ((1 << w) - 1);
        bits >>= w;
        match i {
            PITCH => pitch = value,
            PARITY => value = 1 ^ ((pitch >> 2).count_ones() & 1) as u128,
            _ => {}
        }
        out = out << w | value;
    }
    out.to_be_bytes()[16 - FRAME_BYTES..].try_into().unwrap()
}

/// Encode samples as WTG.
pub fn encode(samples: &[i16]) -> Vec<u8> {
    let mut enc = Encoder::new(false);
    let mut out = Vec::new();
    for chunk in samples.chunks(FRAME) {
        let mut frame = [0i16; FRAME];
        frame[..chunk.len()].copy_from_slice(chunk);
        out.extend(to_wtg(&enc.encode(&frame)));
    }
    out
}

/// Decode WTG to samples.
pub fn decode(wtg: &[u8]) -> Vec<i16> {
    let mut dec = Decoder::new();
    wtg.as_chunks::<FRAME_BYTES>().0.iter()
        .flat_map(|f| dec.decode(&from_wtg(f), false, false, false))
        .collect()
}

/// Read a chime for the module: a WAV file, or a WTG file saved by `export`.
pub fn load(path: &Path, raw: bool) -> Result<Vec<u8>> {
    if has_extension(path, "wtg") {
        let d = std::fs::read(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        ensure!(
            !d.is_empty() && d.len() % FRAME_BYTES == 0,
            "{} is not a valid WTG file",
            path.display()
        );
        return Ok(d);
    }
    let (samples, rate) = read_wav(path)?;
    prepare(&samples, rate, RATE, raw)
        .map(|s| encode(&s))
        .with_context(|| format!("cannot use {}", path.display()))
}

/// The chime as the module should play it, as a WAV file. Used to export
/// chimes and to preview new ones.
pub fn to_wav(wtg: &[u8]) -> Result<Vec<u8>> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut buf = std::io::Cursor::new(Vec::new());
    let mut w = hound::WavWriter::new(&mut buf, spec)?;
    for s in decode(wtg) {
        w.write_sample(s)?;
    }
    w.finalize()?;
    Ok(buf.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::audio::tests::sine;

    /// Checked against the first frame of JieLi's own chimes.
    #[test]
    fn bit_order() {
        // First frame of every JieLi chime: start of silence.
        let wtg = [0x78, 0x4A, 0xF5, 0x06, 0x00, 0x6F, 0xDD, 0x00, 0xE0, 0xAD];
        let std = from_wtg(&wtg);
        // Standard G.729 starts silence with 78 52 80...: same first 18 bits.
        assert_eq!((std[0], std[1], std[2] >> 6), (0x78, 0x52, 0b10));
        let mut unused_cleared = wtg;
        unused_cleared[3] &= !4;
        assert_eq!(to_wtg(&std), unused_cleared);
    }

    /// A tone must still be the same tone after encoding and decoding.
    #[test]
    fn a_sine_survives_encoding() {
        let pcm =
            prepare(&sine(44100, 800.0, 0.5), 44100, RATE, false).unwrap();
        let wtg = encode(&pcm);
        assert_eq!(wtg.len(), 650); // 0.5 s plus 0.15 s of padding
        let out = decode(&wtg);
        // Energy at 800 Hz against total energy, in the steady part.
        let part = &out[2000..3600];
        let (mut re, mut im, mut total) = (0.0, 0.0, 0.0);
        for (i, &v) in part.iter().enumerate() {
            let a = i as f64 * 800.0 / 8000.0 * std::f64::consts::TAU;
            re += v as f64 * a.cos();
            im += v as f64 * a.sin();
            total += (v as f64).powi(2);
        }
        let share = 2.0 * (re * re + im * im) / part.len() as f64 / total;
        assert!(share > 0.9, "{share}");
    }
}
