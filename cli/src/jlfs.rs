//! Firmware in the JLFS format: decoding, checks, the Bluetooth name, the settings
//! and the chimes.
//!
//! JLFS is JieLi's newer format for the contents of the flash, and the name that
//! their own SDK gives it. BR22 (AC693N), BR23 (AC695N), BR25 (AC696N) and most
//! later chips use it; we have only tried BR25. Older chips use SYDFS, which is in
//! the `sydfs` module.
//!
//! In JLFS, every file has a 32-byte header with its name, position, size and two
//! checksums: one of its contents and one of the header itself. So, unlike in
//! SYDFS, a list of files needs no header of its own.
//!
//! The headers that we use start at 0x1000, after the boot code. Everything from
//! there to the end of the resources is XORed with a keystream made from the chip
//! key.
//!
//! The file with the name and the settings, `cfg_tool.bin`, is in one of two
//! places: after the program, as in the AC6969A that we know, or inside the
//! program area, as in the AC6965A.

use crate::image::{
    check_name, crc16, crypt, u16le, u32le, Chime, Settings, MAX_NAME,
};
use anyhow::{bail, ensure, Context, Result};
use std::ops::Range;

/// Where the firmware starts. The boot code before it is never touched.
const BASE: usize = 0x1000;

// Setting numbers, from JieLi's syscfg_id.h.
/// The Bluetooth name.
const NAME_ID: u16 = 101;
/// On, maximum volume, start-up volume, chime volume.
const AUDIO_ID: u16 = 524;
/// Minutes without a connection before switching off.
const AUTO_OFF_ID: u16 = 603;

/// A 32-byte header, which describes a file, a folder or an area of the flash.
#[derive(Debug, Clone)]
struct Header {
    /// Where the header itself is.
    at: usize,
    /// CRC16 of the contents.
    data_crc: u16,
    /// Position of the contents. What it counts from depends on the header.
    offset: usize,
    /// Size in bytes. For the program and the resources after it, such as
    /// `cfg_tool.bin`, this includes the header itself.
    size: usize,
    /// Name of what it describes, such as `cfg_tool.bin`.
    name: String,
}

impl Header {
    /// Read the header at `at`, or `None` if there is no valid one there.
    fn read(decrypted: &[u8], at: usize) -> Option<Header> {
        let h = decrypted.get(at..at + 32)?;
        if crc16(&h[2..]) != u16le(h, 0) {
            return None;
        }
        let name = h[16..].split(|&b| b == 0).next().unwrap_or(&[]);
        Some(Header {
            at,
            data_crc: u16le(h, 2),
            offset: u32le(h, 4),
            size: u32le(h, 8),
            name: String::from_utf8_lossy(name).into_owned(),
        })
    }
}

/// Correct the two checksums of the header at `at`, after a change in the
/// contents that it describes or in the header itself.
fn update_header(decrypted: &mut [u8], at: usize, contents: Range<usize>) {
    let c = crc16(&decrypted[contents]);
    decrypted[at + 2..at + 4].copy_from_slice(&c.to_le_bytes());
    let c = crc16(&decrypted[at + 2..at + 32]);
    decrypted[at..at + 2].copy_from_slice(&c.to_le_bytes());
}

/// One setting in `cfg_tool.bin`: crc8, id and length (3 bytes), data.
#[derive(Debug, Clone, Copy)]
struct Record {
    /// Setting number, such as `NAME_ID`.
    id: u16,
    /// Where the record starts in the flash. Its data is 4 bytes further on.
    at: usize,
    /// Size of the data, in bytes.
    len: usize,
}

/// One file of the chimes folder.
struct ChimeFile {
    /// Its header. Positions in it count from the start of the folder.
    header: Header,
    /// Its contents.
    data: Vec<u8>,
}

/// Decoded flash contents in the JLFS format. It only exists if every check
/// passed, so it is safe to change. All positions count from the start of the
/// flash.
#[derive(Debug)]
pub struct JlfsImage {
    /// The whole flash, exactly as it is in the module.
    raw: Vec<u8>,
    /// The same size and offsets as `raw`, with everything from `BASE`
    /// decrypted. The areas that the module writes by itself, such as `btif`,
    /// are not encrypted in the flash, so read those from `raw`.
    decrypted: Vec<u8>,
    /// The chip key, which the firmware is encrypted with.
    pub key: u16,
    /// Where the module keeps its Bluetooth address (JieLi's "BTIF" area). It
    /// is blank until the module first starts, when it makes up a random
    /// address.
    pub btif: Range<usize>,
    /// Header of `cfg_tool.bin`, the file with the name and the settings.
    config: Header,
    /// Where the contents of `cfg_tool.bin` are.
    config_data: Range<usize>,
    /// Where the program area ends. Its header has a checksum of everything
    /// up to here.
    app_end: usize,
    /// Header of the folder with the chimes, which JieLi calls "tone". `None`
    /// if the firmware has no chimes.
    chime_folder: Option<Header>,
    /// Every setting in `cfg_tool.bin`, in the order they are stored.
    records: Vec<Record>,
}

/// Work out the chip key by trying all of them, or `None` if this is not JLFS
/// firmware. The right key turns the start into a known header.
pub fn find_key(raw: &[u8]) -> Option<u16> {
    let head = raw.get(BASE..BASE + 32)?;
    (0..=u16::MAX).find(|&key| {
        // Header plus padding, so that offsets match the real position.
        let mut img = vec![0u8; BASE + 32];
        img[BASE..].copy_from_slice(head);
        crypt(&mut img, BASE..BASE + 32, BASE, key);
        &img[BASE + 16..BASE + 29] == b"app_area_head"
            && Header::read(&img, BASE).is_some()
    })
}

impl JlfsImage {
    /// Decrypt the firmware, find the name, settings and chimes in it, and
    /// check every checksum on the way.
    pub fn parse(raw: &[u8]) -> Result<JlfsImage> {
        ensure!(
            matches!(raw.len(), 0x40000 | 0x80000 | 0x100000 | 0x200000),
            "not a full flash backup ({} bytes)",
            raw.len()
        );
        let key = find_key(raw).context(
            "no valid firmware header found (unknown layout, or the image is \
            damaged)",
        )?;
        let mut decrypted = raw.to_vec();
        crypt(&mut decrypted, BASE..raw.len(), BASE, key);

        let mut headers = Vec::new();
        let mut at = BASE;
        while let Some(h) = Header::read(&decrypted, at) {
            headers.push(h);
            at += 32;
        }
        let get = |name: &str| {
            headers
                .iter()
                .find(|h| h.name == name)
                .with_context(|| format!("firmware has no {name} section"))
        };
        let (area, vm, btif) =
            (get("app_area_head")?, get("VM")?, get("BTIF")?);

        let app_end = BASE
            .checked_add(area.size)
            .filter(|&e| e > BASE + 32 && e < raw.len());
        let app_end = app_end.context("program size makes no sense")?;
        ensure!(
            crc16(&decrypted[BASE + 32..app_end]) == area.data_crc,
            "program checksum is wrong: the image is damaged"
        );
        ensure!(
            vm.offset > app_end && vm.offset < raw.len(),
            "settings area makes no sense"
        );
        // The module rewrites everything from here on by itself.
        let volatile_start = vm.offset - 0x20;
        let btif_end = btif
            .offset
            .checked_add(btif.size)
            .filter(|&e| e <= raw.len() && btif.offset >= vm.offset);
        let btif = btif.offset
            ..btif_end.context("Bluetooth data area makes no sense")?;

        // The settings can be inside the program area. In that case they have a
        // header next to the one of the program, and positions count from BASE.
        let inside = headers.iter().find(|h| h.name == "cfg_tool.bin").cloned();

        // Resources follow the program, one after another. The settings are
        // among them, unless they were inside.
        let mut at = app_end;
        let mut chime_folder = None;
        let mut after = None;
        while let Some(h) = Header::read(&decrypted, at) {
            ensure!(
                h.size > 32 && at + h.size <= volatile_start,
                "resource {} makes no sense",
                h.name
            );
            at += h.size;
            match h.name.as_str() {
                "cfg_tool.bin" => {
                    after = Some(h);
                    break;
                }
                "tone" => chime_folder = Some(h),
                _ => {}
            }
        }
        let (config, config_data) = match (inside, after) {
            (Some(h), None) => {
                let start = BASE + h.offset;
                let data = start..start.saturating_add(h.size);
                ensure!(
                    h.size > 4 && start > h.at && data.end <= app_end,
                    "settings block makes no sense"
                );
                (h, data)
            }
            (None, Some(h)) => {
                let data = h.at + 32..h.at + h.size;
                (h, data)
            }
            (None, None) => {
                bail!("firmware has no cfg_tool.bin settings block")
            }
            (Some(_), Some(_)) => bail!("firmware has two settings blocks"),
        };
        ensure!(
            crc16(&decrypted[config_data.clone()]) == config.data_crc,
            "settings checksum is wrong: the image is damaged"
        );

        // Records: crc8, 12-bit id, 12-bit length, data. All must be valid.
        let start = config_data.start;
        let end = start + 4 + u32le(&decrypted, start);
        let mut at = start + 4;
        let mut records = Vec::new();
        ensure!(end <= config_data.end, "settings block makes no sense");
        while at < end {
            ensure!(
                at + 4 <= end,
                "settings records are not in the expected format"
            );
            let id = decrypted[at + 1] as u16
                | ((decrypted[at + 2] & 0x0F) as u16) << 8;
            let len = (decrypted[at + 2] >> 4) as usize
                | (decrypted[at + 3] as usize) << 4;
            ensure!(
                at + 4 + len <= end,
                "settings records are not in the expected format"
            );
            let ok =
                crc16(&decrypted[at + 4..at + 4 + len]) as u8 == decrypted[at];
            ensure!(ok, "settings record {id:#x} has a wrong checksum");
            records.push(Record { id, at, len });
            at += 4 + len;
        }
        // One count byte, then 32-byte name slots each followed by one byte.
        let name = records
            .iter()
            .find(|r| r.id == NAME_ID)
            .context("firmware has no Bluetooth name record")?;
        ensure!(
            name.len > MAX_NAME + 1,
            "the name record is not in the expected format"
        );
        let image = JlfsImage {
            raw: raw.to_vec(),
            decrypted,
            key,
            btif,
            config,
            config_data,
            app_end,
            chime_folder,
            records,
        };
        ensure!(
            image.name_slot().contains(&0),
            "the name record is not in the expected format"
        );
        Ok(image)
    }

    /// The bytes that hold the name, including the zeros after it.
    fn name_slot(&self) -> &[u8] {
        &self.setting(NAME_ID).expect("checked by parse")[1..MAX_NAME + 2]
    }

    /// The module's Bluetooth name.
    pub fn name(&self) -> String {
        let slot = self.name_slot();
        let len = slot.iter().position(|&b| b == 0).unwrap_or(slot.len());
        String::from_utf8_lossy(&slot[..len]).into_owned()
    }

    /// The same image with another Bluetooth name. Nothing else changes except
    /// the checksums that cover the name.
    pub fn with_name(&self, name: &str) -> Result<Vec<u8>> {
        check_name(name)?;
        let mut slot = [0; MAX_NAME + 1];
        slot[..name.len()].copy_from_slice(name.as_bytes());
        let (raw, check) = self.with_changes(&[(NAME_ID, 1, &slot)])?;
        ensure!(check.name() == name, "internal check of the new name failed");
        Ok(raw)
    }

    /// The data of one setting, if this firmware has it.
    fn setting(&self, id: u16) -> Option<&[u8]> {
        self.records
            .iter()
            .find(|r| r.id == id)
            .map(|r| &self.decrypted[r.at + 4..r.at + 4 + r.len])
    }

    /// The setting with the volumes, if it looks as expected.
    fn audio(&self) -> Option<&[u8]> {
        self.setting(AUDIO_ID).filter(|d| d.len() == 4 && d[1] > 0)
    }

    /// The highest volume that the module allows.
    pub fn max_volume(&self) -> Option<u8> {
        self.audio().map(|d| d[1])
    }

    /// The current values of the settings we can change.
    pub fn settings(&self) -> Settings {
        Settings {
            chime_volume: self.audio().map(|d| d[3]),
            auto_off: self
                .setting(AUTO_OFF_ID)
                .filter(|d| d.len() == 1)
                .map(|d| d[0]),
        }
    }

    /// The same image with the given settings changed; `None` leaves one
    /// alone.
    pub fn with_settings(&self, new: Settings) -> Result<Vec<u8>> {
        let old = self.settings();
        let mut changes: Vec<(u16, usize, &[u8])> = Vec::new();
        let (volume, minutes) =
            ([new.chime_volume.unwrap_or(0)], [new.auto_off.unwrap_or(0)]);
        // In JieLi's code, 0 does not mean "off" for either of these: a chime
        // volume of 0 plays at full volume, and 0 minutes is "at once".
        if new.chime_volume.is_some() {
            let max = self
                .max_volume()
                .context("this firmware has no chime volume setting")?;
            ensure!(
                (1..=max).contains(&volume[0]),
                "the chime volume must be from 1 to {max} (0 would play at \
                full volume)"
            );
            changes.push((AUDIO_ID, 3, &volume));
        }
        if new.auto_off.is_some() {
            ensure!(
                old.auto_off.is_some(),
                "this firmware has no switch-off time setting"
            );
            ensure!(
                minutes[0] > 0,
                "the switch-off time must be from 1 to 255 minutes (0 could \
                switch it off at once)"
            );
            changes.push((AUTO_OFF_ID, 0, &minutes));
        }
        let (raw, check) = self.with_changes(&changes)?;
        let want = Settings {
            chime_volume: new.chime_volume.or(old.chime_volume),
            auto_off: new.auto_off.or(old.auto_off),
        };
        ensure!(
            check.settings() == want,
            "internal check of the new settings failed"
        );
        Ok(raw)
    }

    /// Overwrite parts of some settings (id, offset, bytes) and fix the
    /// checksums that cover them. The name is a setting too, so this is used
    /// for both.
    fn with_changes(
        &self,
        changes: &[(u16, usize, &[u8])],
    ) -> Result<(Vec<u8>, JlfsImage)> {
        let mut p = self.decrypted.clone();
        let h = self.config.at;
        let mut allowed = vec![h..h + 4];
        for &(id, offset, bytes) in changes {
            let r = self
                .records
                .iter()
                .find(|r| r.id == id)
                .context("setting not found")?;
            ensure!(offset + bytes.len() <= r.len, "setting is too short");
            let data = r.at + 4..r.at + 4 + r.len;
            let at = data.start + offset;
            p[at..at + bytes.len()].copy_from_slice(bytes);
            p[r.at] = crc16(&p[data]) as u8;
            allowed.push(r.at..r.at + 1);
            allowed.push(at..at + bytes.len());
        }
        update_header(&mut p, h, self.config_data.clone());
        // Inside the program area, its own checksum changes too.
        if self.config_data.end <= self.app_end {
            allowed.push(BASE..BASE + 4);
            update_header(&mut p, BASE, BASE + 32..self.app_end);
        }
        self.finish(p, |i| allowed.iter().any(|r| r.contains(&i)))
    }

    /// The last step of every change: encrypt, decode the result as the module
    /// would, and make sure that nothing changed outside `allowed`.
    fn finish(
        &self,
        mut p: Vec<u8>,
        allowed: impl Fn(usize) -> bool,
    ) -> Result<(Vec<u8>, JlfsImage)> {
        let len = p.len();
        crypt(&mut p, BASE..len, BASE, self.key);
        let check = JlfsImage::parse(&p)
            .context("internal check of the new image failed")?;
        if let Some(i) = (0..len).find(|&i| p[i] != self.raw[i] && !allowed(i))
        {
            bail!("internal check failed: unexpected change at {i:#x}");
        }
        Ok((p, check))
    }

    // ---- Chimes ----
    //
    // The chimes folder, which JieLi calls "tone", is a 32-byte header, one
    // 32-byte header per file, then the files. Offsets count from the folder's
    // start and are multiples of 16.

    /// All the files in the chimes folder, including the ones that are not
    /// chimes.
    fn chime_files(&self) -> Result<(&Header, Vec<ChimeFile>)> {
        let folder = self
            .chime_folder
            .as_ref()
            .context("this firmware has no chimes folder")?;
        let bytes = &self.decrypted[folder.at..folder.at + folder.size];
        ensure!(
            crc16(&bytes[32..]) == folder.data_crc,
            "the checksum of the chimes is wrong"
        );
        let mut files = Vec::new();
        let mut at = folder.offset;
        loop {
            let h = Header::read(bytes, at)
                .context("the chimes folder is not in the expected format")?;
            let data = h
                .offset
                .checked_add(h.size)
                .and_then(|end| bytes.get(h.offset..end));
            let data = data
                .context("the chimes folder is not in the expected format")?
                .to_vec();
            ensure!(
                crc16(&data) == h.data_crc,
                "the checksum of {} is wrong",
                h.name
            );
            let last = u16le(bytes, at + 14) == 1;
            files.push(ChimeFile { header: h, data });
            if last {
                break;
            }
            at += 32;
        }
        // Rebuilding the untouched folder must give the same bytes. If it does
        // not, the layout is not the one we know and changing it is not safe.
        ensure!(
            self.build_folder(folder, &files)? == bytes,
            "the chimes folder is not in the expected format"
        );
        Ok((folder, files))
    }

    /// Put the chimes folder together again from its files. It keeps its size,
    /// so nothing after it moves.
    fn build_folder(
        &self,
        folder: &Header,
        files: &[ChimeFile],
    ) -> Result<Vec<u8>> {
        let mut out = vec![0xFF; folder.size];
        let align = |n: usize| (n + 15) & !15;
        let needed =
            files.iter().fold(folder.offset + 32 * files.len(), |pos, f| {
                align(pos) + f.data.len()
            });
        if needed > folder.size {
            bail!(
                "the chimes are too long by {:.2} seconds. Shorten them, or \
                also replace another chime with a shorter one",
                (needed - folder.size) as f64 / 1000.0
            );
        }
        out[..folder.offset].copy_from_slice(
            &self.decrypted[folder.at..folder.at + folder.offset],
        );
        let mut pos = align(folder.offset + 32 * files.len());
        for (i, f) in files.iter().enumerate() {
            let mut h = self.decrypted
                [folder.at + f.header.at..folder.at + f.header.at + 32]
                .to_vec();
            h[2..4].copy_from_slice(&crc16(&f.data).to_le_bytes());
            h[4..8].copy_from_slice(&(pos as u32).to_le_bytes());
            h[8..12].copy_from_slice(&(f.data.len() as u32).to_le_bytes());
            let c = crc16(&h[2..]);
            h[..2].copy_from_slice(&c.to_le_bytes());
            let at = folder.offset + 32 * i;
            out[at..at + 32].copy_from_slice(&h);
            out[pos..pos + f.data.len()].copy_from_slice(&f.data);
            pos = align(pos + f.data.len());
        }
        let c = crc16(&out[32..]);
        out[2..4].copy_from_slice(&c.to_le_bytes());
        let c = crc16(&out[2..32]);
        out[..2].copy_from_slice(&c.to_le_bytes());
        Ok(out)
    }

    /// The module's chimes, as WTG files.
    pub fn chimes(&self) -> Result<Vec<Chime>> {
        let (_, files) = self.chime_files()?;
        let chimes = files.into_iter().filter_map(|f| {
            let name = f.header.name.strip_suffix(".wtg")?.to_string();
            Some(Chime { name, data: f.data })
        });
        Ok(chimes.collect())
    }

    /// Bytes available for all chimes together.
    pub fn chime_space(&self) -> Result<usize> {
        let (folder, files) = self.chime_files()?;
        let is_wtg = |f: &&ChimeFile| f.header.name.ends_with(".wtg");
        let start = files
            .iter()
            .filter(is_wtg)
            .map(|f| f.header.offset)
            .min()
            .context("this firmware has no chimes")?;
        // Other files, such as MP3 chimes, keep the space that they have.
        let others: usize = files
            .iter()
            .filter(|f| !is_wtg(f) && f.header.offset > start)
            .map(|f| f.data.len().next_multiple_of(16))
            .sum();
        Ok(folder.size - start - others)
    }

    /// The same image with some chimes replaced.
    pub fn with_chimes(&self, new: &[Chime]) -> Result<Vec<u8>> {
        let (folder, mut files) = self.chime_files()?;
        for (i, s) in new.iter().enumerate() {
            ensure!(
                !new[..i].iter().any(|o| o.name == s.name),
                "{} is given twice",
                s.name
            );
            ensure!(
                !s.data.is_empty() && s.data.len() % 10 == 0,
                "{} is not a valid chime",
                s.name
            );
            let file = files.iter_mut().find(|f| {
                f.header.name.strip_suffix(".wtg") == Some(s.name.as_str())
            });
            file.with_context(|| {
                format!("the module has no chime called {}", s.name)
            })?
            .data = s.data.clone();
        }
        let (at, size) = (folder.at, folder.size);
        let mut p = self.decrypted.clone();
        p[at..at + size].copy_from_slice(&self.build_folder(folder, &files)?);
        let (raw, check) = self.finish(p, |i| (at..at + size).contains(&i))?;
        let after = check.chimes()?;
        ensure!(
            new.iter().all(|s| after.contains(s)),
            "internal check of the new chimes failed"
        );
        Ok(raw)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A small made-up image in the real format, so that the tests don't need
    /// a real backup.
    pub fn sample(key: u16, name: &str) -> Vec<u8> {
        let mut p = vec![0xFFu8; 0x40000];
        let header = |p: &mut [u8],
                      at: usize,
                      name: &str,
                      off: usize,
                      size: usize,
                      crc: u16| {
            p[at + 2..at + 4].copy_from_slice(&crc.to_le_bytes());
            p[at + 4..at + 8].copy_from_slice(&(off as u32).to_le_bytes());
            p[at + 8..at + 12].copy_from_slice(&(size as u32).to_le_bytes());
            p[at + 12..at + 32].fill(0);
            p[at + 16..at + 16 + name.len()].copy_from_slice(name.as_bytes());
            let c = crc16(&p[at + 2..at + 32]);
            p[at..at + 2].copy_from_slice(&c.to_le_bytes());
        };
        let app_end = 0x8000;
        for (i, b) in p[0x1100..app_end].iter_mut().enumerate() {
            *b = (i * 7) as u8;
        }
        header(&mut p, 0x1020, "VM", 0x3CF00, 0x2E00, 0xFFFF);
        header(&mut p, 0x1040, "BTIF", 0x3FD00, 0x200, 0xFFFF);
        let c = crc16(&p[0x1020..app_end]);
        header(&mut p, 0x1000, "app_area_head", 0, app_end - 0x1000, c);
        let files: [(&str, Vec<u8>); 3] = [
            ("index.idx", vec![9; 13]),
            ("a.wtg", vec![1; 50]),
            ("b.wtg", vec![2; 70]),
        ];
        let mut pos = 0x80;
        for (i, (n, d)) in files.iter().enumerate() {
            let at = app_end + 32 + 32 * i;
            header(&mut p, at, n, pos, d.len(), crc16(d));
            p[at + 14] = (i == 2) as u8;
            let c = crc16(&p[at + 2..at + 32]);
            p[at..at + 2].copy_from_slice(&c.to_le_bytes());
            p[app_end + pos..app_end + pos + d.len()].copy_from_slice(d);
            pos = (pos + d.len() + 15) & !15;
        }
        assert!(pos <= 0x120);
        let chimes = crc16(&p[app_end + 32..app_end + 0x120]);
        header(&mut p, app_end, "tone", 32, 0x120, chimes);

        let cfg = app_end + 0x120;
        let mut data = vec![0u8; 660];
        data[0] = 1;
        data[1..1 + name.len()].copy_from_slice(name.as_bytes());
        let mut body = vec![];
        for (id, d) in [
            (0x66u16, vec![0xFFu8; 6]),
            (0x65, data),
            (603, vec![3]),
            (524, vec![1, 31, 25, 25]),
        ] {
            body.push(crc16(&d) as u8);
            body.push(id as u8);
            body.push((id >> 8) as u8 | ((d.len() & 15) << 4) as u8);
            body.push((d.len() >> 4) as u8);
            body.extend(d);
        }
        p[cfg + 32..cfg + 36]
            .copy_from_slice(&(body.len() as u32).to_le_bytes());
        p[cfg + 36..cfg + 36 + body.len()].copy_from_slice(&body);
        let size = 36 + body.len();
        let c = crc16(&p[cfg + 32..cfg + size]);
        header(&mut p, cfg, "cfg_tool.bin", 32, size, c);
        crypt(&mut p, BASE..0x40000, BASE, key);
        p[0x3CEE0..].fill(0x5A); // unencrypted runtime data
        p
    }

    /// The same image, but with the settings inside the program area.
    fn sample_inside(key: u16, name: &str) -> Vec<u8> {
        let mut p = sample(key, name);
        crypt(&mut p, BASE..0x3CEE0, BASE, key);
        let (app_end, cfg) = (0x8000, 0x8120);
        let size = u32le(&p, cfg + 8) - 32;
        let data = p[cfg + 32..cfg + 32 + size].to_vec();
        p[app_end - size..app_end].copy_from_slice(&data);
        p.copy_within(cfg..cfg + 32, 0x1060);
        let offset = (app_end - size - BASE) as u32;
        p[0x1064..0x1068].copy_from_slice(&offset.to_le_bytes());
        p[0x1068..0x106C].copy_from_slice(&(size as u32).to_le_bytes());
        p[cfg..cfg + 32 + size].fill(0xFF);
        update_header(&mut p, 0x1060, app_end - size..app_end);
        update_header(&mut p, BASE, BASE + 32..app_end);
        crypt(&mut p, BASE..0x3CEE0, BASE, key);
        p
    }

    /// Both places for the settings work the same.
    #[test]
    fn settings_inside_the_program() {
        let raw = sample_inside(0x077A, "Old name");
        let img = JlfsImage::parse(&raw).unwrap();
        assert_eq!((img.key, img.name().as_str()), (0x077A, "Old name"));
        let new = img.with_name("A longer new name").unwrap();
        let back = JlfsImage::parse(&new).unwrap();
        assert_eq!(back.name(), "A longer new name");
        assert_eq!(back.with_name("Old name").unwrap(), raw);
        let quiet = Settings { chime_volume: Some(9), auto_off: None };
        let new = img.with_settings(quiet).unwrap();
        let back = JlfsImage::parse(&new).unwrap();
        assert_eq!(back.settings().chime_volume, Some(9));
        let chime = Chime { name: "b".into(), data: vec![7; 20] };
        let new = img.with_chimes(&[chime.clone()]).unwrap();
        let back = JlfsImage::parse(&new).unwrap();
        assert_eq!(back.chimes().unwrap()[1], chime);
        for at in [0x1005, 0x1065, 0x2000, 0x7FF0] {
            let mut bad = raw.clone();
            bad[at] ^= 1;
            assert!(JlfsImage::parse(&bad).is_err(), "{at:#x}");
        }
    }

    /// Renaming works and can be undone exactly.
    #[test]
    fn reads_and_renames() {
        for key in [0x0218, 0xFFFF, 0x1234] {
            let raw = sample(key, "Old name");
            let img = JlfsImage::parse(&raw).unwrap();
            assert_eq!((img.key, img.name().as_str()), (key, "Old name"));
            assert_eq!(img.with_name("Old name").unwrap(), raw);
            for name in ["A", "Cocina ñ", "1234567890123456789012345678901"] {
                let new = img.with_name(name).unwrap();
                let back = JlfsImage::parse(&new).unwrap();
                assert_eq!(back.name(), name);
                assert_eq!(back.with_name("Old name").unwrap(), raw);
            }
        }
    }

    /// New chimes fit, move the others, and are refused when too long.
    #[test]
    fn replaces_chimes() {
        let raw = sample(0x0218, "x");
        let img = JlfsImage::parse(&raw).unwrap();
        let old = img.chimes().unwrap();
        assert_eq!(
            old.iter()
                .map(|s| (s.name.as_str(), s.data.len()))
                .collect::<Vec<_>>(),
            [("a", 50), ("b", 70)]
        );
        assert_eq!(img.chime_space().unwrap(), 0x120 - 0x90);
        let s =
            |name: &str, len| Chime { name: name.into(), data: vec![7; len] };
        // Longer first chime, shorter second one: the second has to move.
        let new = img.with_chimes(&[s("a", 90), s("b", 30)]).unwrap();
        let back = JlfsImage::parse(&new).unwrap();
        assert_eq!(back.chimes().unwrap(), [s("a", 90), s("b", 30)]);
        assert_eq!(back.name(), "x");
        assert_eq!(back.with_chimes(&old).unwrap(), raw);
        for bad in [
            vec![s("a", 100)],
            vec![s("a", 15)],
            vec![s("a", 0)],
            vec![s("c", 10)],
            vec![s("a", 10), s("a", 10)],
        ] {
            assert!(img.with_chimes(&bad).is_err());
        }
    }

    /// Settings change one by one, and bad values are refused.
    #[test]
    fn changes_settings() {
        let raw = sample(0x0218, "x");
        let img = JlfsImage::parse(&raw).unwrap();
        let set = |chime_volume, auto_off| Settings { chime_volume, auto_off };
        assert_eq!(
            (img.settings(), img.max_volume()),
            (set(Some(25), Some(3)), Some(31))
        );
        let new =
            JlfsImage::parse(&img.with_settings(set(Some(10), None)).unwrap())
                .unwrap();
        assert_eq!(
            (new.settings(), new.name()),
            (set(Some(10), Some(3)), "x".into())
        );
        let new = JlfsImage::parse(
            &new.with_settings(set(Some(31), Some(255))).unwrap(),
        )
        .unwrap();
        assert_eq!(new.settings(), set(Some(31), Some(255)));
        assert_eq!(new.with_settings(set(Some(25), Some(3))).unwrap(), raw);
        for bad in [
            set(Some(0), None),
            set(Some(32), None),
            set(None, Some(0)),
            set(Some(5), Some(0)),
        ] {
            assert!(img.with_settings(bad).is_err());
        }
    }

    /// Names that are empty, too long or unprintable are refused.
    #[test]
    fn rejects_bad_names() {
        let img = JlfsImage::parse(&sample(1, "x")).unwrap();
        for bad in [
            "",
            "  ",
            " a",
            "a\n",
            "12345678901234567890123456789012",
            "ññññññññññññññññ",
        ] {
            assert!(img.with_name(bad).is_err(), "{bad:?}");
        }
    }

    /// One wrong bit anywhere that matters must be noticed.
    #[test]
    fn rejects_damage() {
        let good = sample(0x0218, "x");
        for at in [0x1005, 0x2000, 0x8130, 0x8150, 0x8200] {
            let mut bad = good.clone();
            bad[at] ^= 1;
            assert!(JlfsImage::parse(&bad).is_err(), "{at:#x}");
        }
        assert!(JlfsImage::parse(&vec![0xFF; 0x40000]).is_err());
        assert!(JlfsImage::parse(&good[..0x3FFFF]).is_err());
    }
}
