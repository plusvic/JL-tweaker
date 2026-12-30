//! Reading and writing the flash of a chip in flash mode.
//!
//! The chip looks like a USB disk and takes special disk (SCSI) commands:
//! first those of its built-in boot code, then those of a small program, the
//! loader, that we copy into its memory. This module knows those commands, and
//! `link` carries them to the chip.
//!
//! The protocol comes from kagaimiq's jl-uboot-tool. The command that burns
//! the chip key is left out on purpose: it is permanent and can make a chip
//! unusable.

use crate::image::{changed_sectors, crc16, SECTOR};
use crate::link::{Data, Link};
use anyhow::{bail, ensure, Context, Result};

/// What differs between chip families when talking to the chip. What differs
/// in the contents of the flash is in `firmware`.
pub struct Family {
    /// Name the chip gives over USB.
    pub id: &'static str,
    /// The name JieLi sells it under.
    pub series: &'static str,
    /// The program that we copy into the chip's memory.
    loader: &'static [u8],
    /// Where in the chip's memory it goes.
    loader_addr: u32,
    /// Tells that program which kind of flash the chip has. All of them mean
    /// the usual kind, SPI NOR.
    loader_arg: u16,
    /// Only true once every checksum has been checked against a real backup.
    pub can_write: bool,
}

/// The supported families. To add one, add its loader here.
static FAMILIES: [Family; 4] = [
    Family {
        id: "BR25",
        series: "AC696N",
        loader: include_bytes!("../loader/br25loader.bin"),
        loader_addr: 0x12000,
        loader_arg: 1,
        can_write: true,
    },
    Family {
        id: "BR23",
        series: "AC695N",
        loader: include_bytes!("../loader/br23loader.bin"),
        loader_addr: 0x12000,
        loader_arg: 1,
        can_write: false,
    },
    Family {
        id: "BR21",
        series: "AC692N",
        loader: include_bytes!("../loader/br21loader.bin"),
        loader_addr: 0x2000,
        loader_arg: 1,
        can_write: true,
    },
    Family {
        id: "BR17",
        series: "AC690N",
        loader: include_bytes!("../loader/br17loader.bin"),
        loader_addr: 0x2000,
        loader_arg: 0x11,
        can_write: true,
    },
];

/// What a chip in flash mode calls itself.
const UBOOT: &str = "UBOOT1.00";
/// What a chip calls itself while its own firmware acts as a USB disk.
const UDISK: &str = "UDISK";

/// Bytes read with one command.
const READ_CHUNK: usize = 512;
/// Bytes written with one command.
const WRITE_CHUNK: usize = 256;

// Command numbers.
const ERASE_SECTOR: u16 = 0xFB01;
const WRITE_FLASH: u16 = 0xFB04;
const READ_FLASH: u16 = 0xFD05;
const WRITE_MEMORY: u16 = 0xFB06;
const JUMP: u16 = 0xFB08;
const READ_KEY: u16 = 0xFC09;
const ONLINE_DEVICE: u16 = 0xFC0A;

/// Something that can carry commands to a chip. It is `Link` in the program,
/// and could be something else in a test.
pub trait Transport {
    /// Send one command, with or without data, and return the answer.
    fn scsi(&mut self, cdb: &[u8], data: Data) -> Result<Vec<u8>>;
    /// Take a module that runs its own firmware as a USB disk to flash mode.
    fn switch_to_flash_mode(&mut self) -> Result<()>;
}
impl Transport for Link {
    fn scsi(&mut self, cdb: &[u8], data: Data) -> Result<Vec<u8>> {
        Link::scsi(self, cdb, data)
    }
    fn switch_to_flash_mode(&mut self) -> Result<()> {
        Link::switch_to_flash_mode(self)
    }
}

/// A connected chip, ready for reading and writing.
pub struct Chip<'a, T: Transport> {
    /// The connection to it.
    t: &'a mut T,
    pub family: &'static Family,
    /// The chip key. Firmware for this chip is encrypted with it.
    pub key: u16,
    /// Maker and model of the flash memory.
    pub flash_id: u32,
    /// Size of the flash memory, in bytes.
    pub flash_size: usize,
}

/// Build a command: its number, its arguments, and filler up to 16 bytes.
fn cdb(cmd: u16, args: &[u8]) -> [u8; 16] {
    let mut c = [0xFF; 16];
    c[..2].copy_from_slice(&cmd.to_be_bytes());
    c[2..2 + args.len()].copy_from_slice(args);
    c
}

/// Address, length and data checksum, as the write commands want them.
fn write_args(addr: u32, data: &[u8]) -> Vec<u8> {
    let mut a = addr.to_be_bytes().to_vec();
    a.extend((data.len() as u16).to_be_bytes());
    a.push(0);
    a.extend(crc16(data).to_le_bytes());
    a
}

/// The chip sends its key scrambled. This gives the real one.
fn unscramble_key(b: [u8; 2]) -> u16 {
    // "孟黎我爱你，玉林" in GB2312.
    const MAGIC: [u8; 16] = [
        0xC3, 0xCF, 0xC0, 0xE8, 0xCE, 0xD2, 0xB0, 0xAE, 0xC4, 0xE3, 0xA3, 0xAC,
        0xD3, 0xF1, 0xC1, 0xD6,
    ];
    let step = |crc: u16, byte: u8| {
        let mut c = crc ^ (byte as u16) << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 { (c << 1) ^ 0x1021 } else { c << 1 };
        }
        c
    };
    let mut crc = step(step(0xFFFF, 0xFF), 0xFF);
    let mut out = [b[1], b[0]];
    for (i, o) in out.iter_mut().enumerate() {
        crc = step(crc, MAGIC[i]);
        *o ^= crc as u8;
    }
    u16::from_le_bytes(out)
}

/// Ask the chip who it is: its family, and what is running on it.
fn identify(t: &mut impl Transport) -> Result<(String, String)> {
    let inquiry = [0x12, 0, 0, 0, 36, 0];
    let mut inq = t.scsi(&inquiry, Data::In(36));
    for _ in 0..2 {
        if inq.is_err() {
            inq = t.scsi(&inquiry, Data::In(36));
        }
    }
    let inq = inq.context("cannot identify the module")?;
    ensure!(inq.len() == 36, "cannot identify the module");
    let text = |r: std::ops::Range<usize>| {
        String::from_utf8_lossy(&inq[r]).trim().to_string()
    };
    Ok((text(8..16), text(16..32)))
}

impl<'a, T: Transport> Chip<'a, T> {
    /// Identify the chip and start the loader. The module must already be in
    /// flash mode, which is the job of `Link::enter`.
    pub fn connect(t: &'a mut T) -> Result<Self> {
        let (vendor, mut product) = identify(t)?;
        if FAMILIES.iter().any(|f| f.id == vendor) && product == UDISK {
            t.switch_to_flash_mode()
                .context("cannot switch the module to flash mode")?;
            product = identify(t)?.1;
            ensure!(
                product != UDISK,
                "the module keeps running its own firmware instead of going \
                to flash mode. Disconnect its 5V for 10 seconds and try again"
            );
        }
        let family = FAMILIES
            .iter()
            .find(|f| f.id == vendor && product == UBOOT)
            .with_context(|| {
                let known: Vec<_> = FAMILIES
                    .iter()
                    .map(|f| format!("{} ({})", f.series, f.id))
                    .collect();
                format!(
                    "this is a {vendor} chip ({product}), which is not \
                    supported. Supported: {}",
                    known.join(", ")
                )
            })?;
        let mut chip = Chip { t, family, key: 0, flash_id: 0, flash_size: 0 };

        for (i, block) in family.loader.chunks(512).enumerate() {
            let c = cdb(
                WRITE_MEMORY,
                &write_args(family.loader_addr + i as u32 * 512, block),
            );
            chip.send(&c, || Data::Out(block))
                .context("cannot load the flash program into the chip")?;
        }
        let mut args = family.loader_addr.to_be_bytes().to_vec();
        args.extend(family.loader_arg.to_be_bytes());
        chip.exec(JUMP, &args)
            .context("cannot start the flash program in the chip")?;

        let r = chip.exec(ONLINE_DEVICE, &[])?;
        ensure!(
            r[0] == 0x03,
            "the chip has no SPI NOR flash (type {:#04x})",
            r[0]
        );
        chip.flash_id = u32::from_le_bytes([r[2], r[3], r[4], r[5]]);
        let bits = chip.flash_id & 0xFF;
        ensure!(
            (0x12..=0x15).contains(&bits),
            "unknown flash memory {:#08x}",
            chip.flash_id
        );
        chip.flash_size = 1 << bits;

        let r = chip.exec(READ_KEY, &0x00AC_6900u32.to_be_bytes())?;
        chip.key = unscramble_key([r[4], r[5]]);
        Ok(chip)
    }

    /// Send a command, and again if it fails. Only for commands that can be
    /// repeated safely, which is all of them except `JUMP`.
    fn send<'d>(
        &mut self,
        cdb: &[u8],
        data: impl Fn() -> Data<'d>,
    ) -> Result<Vec<u8>> {
        let mut last = self.t.scsi(cdb, data());
        for _ in 0..2 {
            if last.is_ok() {
                break;
            }
            last = self.t.scsi(cdb, data());
        }
        last
    }

    /// Send a command that only answers with a short status, and return it.
    fn exec(&mut self, cmd: u16, args: &[u8]) -> Result<Vec<u8>> {
        let c = cdb(cmd, args);
        let r = if cmd == JUMP {
            self.t.scsi(&c, Data::In(16))
        } else {
            self.send(&c, || Data::In(16))
        }?;
        ensure!(
            r.len() == 16 && r[..2] == cmd.to_be_bytes(),
            "unexpected reply to command {cmd:#06x}"
        );
        Ok(r[2..].to_vec())
    }

    /// Read part of the flash. `progress` gets the number of bytes read so
    /// far.
    pub fn read(
        &mut self,
        addr: usize,
        len: usize,
        mut progress: impl FnMut(usize),
    ) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let n = READ_CHUNK.min(len - out.len());
            let mut args = ((addr + out.len()) as u32).to_be_bytes().to_vec();
            args.extend((n as u16).to_be_bytes());
            let d = self.send(&cdb(READ_FLASH, &args), || Data::In(n))?;
            ensure!(d.len() == n, "the chip sent too little data");
            out.extend(d);
            progress(out.len());
        }
        Ok(out)
    }

    /// Erase one sector, write it and check that it reads back correctly.
    fn write_sector(&mut self, addr: usize, data: &[u8]) -> Result<()> {
        assert!(addr.is_multiple_of(SECTOR) && data.len() == SECTOR);
        self.exec(ERASE_SECTOR, &(addr as u32).to_be_bytes())?;
        for (i, block) in data.chunks(WRITE_CHUNK).enumerate() {
            let at = (addr + i * WRITE_CHUNK) as u32;
            self.t.scsi(
                &cdb(WRITE_FLASH, &write_args(at, block)),
                Data::Out(block),
            )?;
        }
        ensure!(
            self.read(addr, SECTOR, |_| ())? == data,
            "data did not read back correctly"
        );
        Ok(())
    }

    /// Refuse families that we only know how to read.
    pub fn check_can_write(&self) -> Result<()> {
        ensure!(
            self.family.can_write,
            "{} chips are read-only for now: writing has not been tested on a \
            real module",
            self.family.series
        );
        Ok(())
    }

    /// Turn the flash contents `current` into `target`, writing only the
    /// sectors that differ, and compare everything at the end. This is the
    /// only way that the program writes to a module.
    pub fn update(
        &mut self,
        current: &[u8],
        target: &[u8],
        mut progress: impl FnMut(usize, usize),
    ) -> Result<()> {
        assert_eq!(current.len(), target.len());
        self.check_can_write()?;
        let sectors = changed_sectors(current, target);
        for (i, &at) in sectors.iter().enumerate() {
            let mut attempt = 1;
            while let Err(e) = self.write_sector(at, &target[at..at + SECTOR]) {
                if attempt == 3 {
                    return Err(e).with_context(|| {
                        format!("could not write the block at {at:#x}")
                    });
                }
                attempt += 1;
            }
            progress(i + 1, sectors.len());
        }
        if self.read(0, target.len(), |_| ())? != target {
            bail!("the final check found a difference");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes as text, to compare them easily.
    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// Our commands must equal those of the original Python tool.
    #[test]
    fn commands_match_jl_uboot_tool() {
        let d: Vec<u8> = (0..16).collect();
        let sect = 0x3C000u32.to_be_bytes();
        for (got, want) in [
            (
                cdb(WRITE_MEMORY, &write_args(0x12000, &d)),
                "fb06000120000010003d51ffffffffff",
            ),
            (
                cdb(JUMP, &[0, 1, 0x20, 0, 0, 1]),
                "fb08000120000001ffffffffffffffff",
            ),
            (cdb(ONLINE_DEVICE, &[]), "fc0affffffffffffffffffffffffffff"),
            (cdb(ERASE_SECTOR, &sect), "fb010003c000ffffffffffffffffffff"),
            (
                cdb(READ_FLASH, &[0, 3, 0xC0, 0, 2, 0]),
                "fd050003c0000200ffffffffffffffff",
            ),
            (
                cdb(WRITE_FLASH, &write_args(0x3C100, &d)),
                "fb040003c1000010003d51ffffffffff",
            ),
            (
                cdb(READ_KEY, &0x00AC_6900u32.to_be_bytes()),
                "fc0900ac6900ffffffffffffffffffff",
            ),
        ] {
            assert_eq!(hex(&got), want);
        }
    }

    /// The same for unscrambling the chip key.
    #[test]
    fn key_matches_jl_uboot_tool() {
        assert_eq!(unscramble_key([0, 0]), 0xa42f);
    }
}
