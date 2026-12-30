//! What the two firmware formats, SYDFS and JLFS, have in common: checksums,
//! encryption, and the types that their decoders and the rest of the program
//! exchange.

use anyhow::{ensure, Result};
use std::ops::Range;

/// Smallest part of the flash that can be erased.
pub const SECTOR: usize = 0x1000;
/// Longest Bluetooth name that any firmware takes, in bytes.
pub const MAX_NAME: usize = 31;

/// The CRC16 that JieLi uses everywhere: in the flash, in flash-mode commands
/// and also in our own serial protocol.
pub fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0u16, |mut c, &b| {
        c ^= (b as u16) << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 { (c << 1) ^ 0x1021 } else { c << 1 };
        }
        c
    })
}

/// Encrypt or decrypt (same operation) `range` of a whole flash image. The
/// keystream depends on the distance to `base`.
pub fn crypt(image: &mut [u8], range: Range<usize>, base: usize, key: u16) {
    for start in range.clone().step_by(32) {
        let mut k = key ^ ((start - base) >> 2) as u16;
        for b in &mut image[start..(start + 32).min(range.end)] {
            *b ^= k as u8;
            k = if k & 0x8000 != 0 { (k << 1) ^ 0x1021 } else { k << 1 };
        }
    }
}

/// Read a 16-bit little-endian number.
pub fn u16le(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}
/// Read a 32-bit little-endian number.
pub fn u32le(b: &[u8], at: usize) -> usize {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as usize
}

/// Settings that can be changed. When reading, `None` means that this firmware
/// doesn't have it. When writing, it means to leave it alone.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Settings {
    /// How loud the module's own chimes are.
    pub chime_volume: Option<u8>,
    /// Minutes without a connection before the module switches off.
    pub auto_off: Option<u8>,
}

/// One of the module's chimes, as the MP3 or WTG file that its firmware has.
#[derive(Debug, Clone, PartialEq)]
pub struct Chime {
    /// The name that the module's firmware uses.
    pub name: String,
    /// The encoded sound.
    pub data: Vec<u8>,
}

/// Error for a name that doesn't fit. The limit depends on the firmware.
#[derive(Debug)]
pub struct NameTooLong {
    /// Size of the name that was refused.
    pub bytes: usize,
    /// The most that fits.
    pub limit: usize,
}
impl std::fmt::Display for NameTooLong {
    /// The message that the user sees.
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "the name takes {} bytes; the limit is {} (accented letters take \
            2, emoji 4)",
            self.bytes, self.limit
        )
    }
}
impl std::error::Error for NameTooLong {}

/// Check a Bluetooth name against the rules that hold for every firmware. Each
/// decoder then checks its own maximum length.
pub fn check_name(name: &str) -> Result<()> {
    ensure!(!name.trim().is_empty(), "the name is empty");
    ensure!(name.trim() == name, "the name starts or ends with a space");
    ensure!(
        !name.chars().any(char::is_control),
        "the name contains control characters"
    );
    ensure!(
        name.len() <= MAX_NAME,
        NameTooLong { bytes: name.len(), limit: MAX_NAME }
    );
    Ok(())
}

/// The sectors in which two images differ, which are the only ones that need
/// writing.
pub fn changed_sectors(a: &[u8], b: &[u8]) -> Vec<usize> {
    a.chunks(SECTOR)
        .zip(b.chunks(SECTOR))
        .enumerate()
        .filter(|(_, (x, y))| x != y)
        .map(|(i, _)| i * SECTOR)
        .collect()
}
