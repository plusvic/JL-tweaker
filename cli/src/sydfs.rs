//! Firmware in the SYDFS format: decoding, checks, the Bluetooth name and the
//! chimes.
//!
//! SYDFS is JieLi's older format for the contents of the flash. BR17 (AC690N),
//! BR20 (AC691N) and BR21 (AC692N) chips use it; we have only tried BR17 and
//! BR21. Newer chips use JLFS, which is in the `jlfs` module. The name comes from
//! kagaimiq's notes (<https://github.com/kagaimiq/jielie>), which also call it
//! SDFILE.
//!
//! A SYDFS file list has a 32-byte header, which says how many files there are,
//! and then a 32-byte entry for each file. The firmware has three lists, one
//! inside the other:
//!
//! 1. At 0, scrambled with a fixed key: uboot.boot, an index and user.app.
//! 2. The index, in the clear: user.app again, sys.cfg and a few others. This
//!    one has no header.
//! 3. Inside user.app, XORed with a keystream made from the chip key: the
//!    program, bt_cfg.bin (which holds the name) and the chimes, as MP3.
//!
//! Every list and file has a CRC16, so a new name changes ten checksums.
//!
//! BR17 firmware is older than BR21 firmware, and differs in two ways. The
//! checksum of the index is the one that it had while it was still empty, and the
//! name has no checksum of its own.
//!
//! The BR17 module that we know also copies `bt_cfg.bin` to its "BTIF" area when
//! it starts for the first time, and from then on it takes its name from there. So
//! a new name has to go in both places.

use crate::image::{crc16, crypt, u16le, u32le, Chime, NameTooLong};
use crate::mp3::BYTES_PER_SECOND;
use anyhow::{bail, ensure, Context, Result};
use std::ops::Range;

/// Key that the first list is scrambled with, the same in all chips.
const FIXED_KEY: u16 = 0xFFFF;
/// Position in `bt_cfg.bin` of the number of names. Before it are a crc16 and the
/// length (16 bit), and after it the names.
const NAME_COUNT: usize = 4;

/// Position in `bt_cfg.bin` of the PIN, four digits. It comes after room for 20
/// names of 32 bytes. After it are the Bluetooth address (6 bytes) and the
/// values in `RadioSettings`, one byte each.
const PIN: usize = NAME_COUNT + 1 + 20 * 32;

/// Where a module's own copy of `bt_cfg.bin` is, counted from the start of its
/// "BTIF" area.
const COPY_AT: usize = 0x20;

/// The settings in `bt_cfg.bin`, which we can only read. JieLi's configuration
/// tool shows them in this order, as "RF POWER", "dac_analog_gain" and
/// "mic_analog_gain".
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RadioSettings {
    /// Bluetooth transmit power.
    pub power: u8,
    /// Speaker level in phone calls.
    pub speaker: u8,
    /// Microphone level in phone calls.
    pub microphone: u8,
}

/// How `bt_cfg.bin` stores the name.
#[derive(Debug, Clone, Copy)]
struct NameFormat {
    /// Where the checksum of the name is, if it has one.
    crc: Option<usize>,
    /// Where the name is.
    at: usize,
    /// Size of the name field. One byte is kept for the zero that ends the
    /// name.
    size: usize,
}

/// As in BR21 firmware: a crc16 and then the name.
const BR21_NAME: NameFormat = NameFormat { crc: Some(5), at: 7, size: 30 };
/// As in BR17 firmware: only the name.
const BR17_NAME: NameFormat = NameFormat { crc: None, at: 5, size: 32 };

impl NameFormat {
    /// Find out which of the two formats some `bt_cfg.bin` has.
    fn of(config: &[u8]) -> Option<NameFormat> {
        let field = |f: NameFormat| config.get(f.at..f.at + f.size);
        if crc16(field(BR21_NAME)?) == u16le(config, 5) {
            return Some(BR21_NAME);
        }
        // There is no checksum to confirm this one, so be strict: readable
        // text, and then only zeros.
        let name = field(BR17_NAME)?;
        let len = name.iter().position(|&b| b == 0)?;
        let text = std::str::from_utf8(&name[..len]).ok()?;
        let good = !text.is_empty()
            && !text.chars().any(char::is_control)
            && name[len..].iter().all(|&b| b == 0);
        good.then_some(BR17_NAME)
    }
}

/// One file from any of the three lists.
#[derive(Debug, Clone)]
struct File {
    /// Where its 32-byte entry is in the flash.
    entry: usize,
    /// CRC16 of its contents, according to its entry.
    crc: u16,
    /// Where its contents are in the flash.
    data: Range<usize>,
    /// Name with its extension, such as `connect.mp3`.
    name: String,
}

/// Decoded flash contents in the SYDFS format. It only exists if every check
/// passed, so it is safe to change. All positions count from the start of the
/// flash.
#[derive(Debug)]
pub struct SydfsImage {
    /// The whole flash, exactly as it is in the module.
    raw: Vec<u8>,
    /// The same size and offsets as `raw`, with `user.app` decrypted: the
    /// program, the name and the chimes. Everything else is unchanged, so the
    /// first file list is still scrambled.
    decrypted: Vec<u8>,
    /// The chip key, which `user.app` is encrypted with.
    pub key: u16,
    /// JieLi's "BTIF" area, which the module writes by itself. In JLFS it
    /// holds the Bluetooth address, and this code assumes the same here.
    pub btif: Range<usize>,
    /// Where `user.app` is: the program, `bt_cfg.bin`, the chimes and the
    /// third list. This is the encrypted part.
    app: Range<usize>,
    /// Where the index is, which is the second list.
    index: Range<usize>,
    /// Where the two entries for `user.app` are: in the first list and in the
    /// index.
    app_entries: [usize; 2],
    /// Where the entry for the index is, in the first list.
    index_entry: usize,
    /// Number of entries in the first list, which starts at 32.
    first_count: usize,
    /// Where the third list is: a 32-byte header, then one entry per file. It
    /// comes right after the space for the chimes.
    files_at: usize,
    /// The files in the third list, in the same order.
    files: Vec<File>,
    /// `bt_cfg.bin`, which holds the name. Also in `files`.
    config: File,
    /// How the name is stored in it.
    name_format: NameFormat,
    /// Where the module's own copy of `bt_cfg.bin` starts, if it has made one.
    /// It is in the `btif` area and is not encrypted.
    copy_at: Option<usize>,
    /// The checksum of the index is the one of an empty index, so it must not
    /// be updated.
    index_crc_is_fixed: bool,
}

/// Scramble or unscramble (same operation) with the fixed key.
fn fixed(b: &[u8]) -> Vec<u8> {
    let mut v = b.to_vec();
    let mut k = FIXED_KEY;
    for x in &mut v {
        *x ^= k as u8;
        k = if k & 0x8000 != 0 { (k << 1) ^ 0x1021 } else { k << 1 };
    }
    v
}

/// Whether this could be SYDFS firmware: it starts with a valid scrambled
/// header. JLFS firmware has one too, so `Firmware::parse` rules
/// those out first.
pub fn starts_with_header(raw: &[u8]) -> bool {
    raw.get(..32).is_some_and(|h| {
        let h = fixed(h);
        crc16(&h[2..]) == u16le(&h, 0)
    })
}

/// Read one entry of a file list. Positions in it count from `base`.
fn entry(e: &[u8], at: usize, base: usize, limit: usize) -> Result<File> {
    let name = e[16..].split(|&b| b == 0).next().unwrap_or(&[]);
    let name = String::from_utf8_lossy(name).into_owned();
    let start = base
        .checked_add(u32le(e, 4))
        .context("a file's position makes no sense")?;
    let end = start
        .checked_add(u32le(e, 8))
        .filter(|&end| end <= limit && end > start);
    let end =
        end.with_context(|| format!("the position of {name} makes no sense"))?;
    Ok(File { entry: at, crc: u16le(e, 2), data: start..end, name })
}

/// Find a file by name.
fn find<'a>(files: &'a [File], name: &str) -> Result<&'a File> {
    files
        .iter()
        .find(|f| f.name == name)
        .with_context(|| format!("the firmware has no {name}"))
}

/// Work out the chip key by trying all of them. The right one makes sense of
/// `sys.cfg`: its checksum, the size of this flash and the position of
/// `user.app`. The checksum alone is not enough, because about one wrong key
/// in 65536 passes it.
fn find_key(raw: &[u8], app: usize, sys: &File) -> Option<u16> {
    if sys.data.start < app || !(sys.data.start - app).is_multiple_of(32) {
        return None;
    }
    let mut keys = (0..=u16::MAX).filter(|&key| {
        let mut b = raw[sys.data.clone()].to_vec();
        let len = b.len();
        // Same keystream position as in the whole image.
        crypt_at(&mut b, sys.data.start - app, key);
        crc16(&b) == sys.crc
            && len >= 40
            && u32le(&b, 4) == raw.len()
            && u32le(&b, 24) == app
    });
    let key = keys.next()?;
    keys.next().is_none().then_some(key)
}

/// Like `crypt`, for a piece that starts `offset` bytes after the base.
fn crypt_at(piece: &mut [u8], offset: usize, key: u16) {
    for (i, block) in piece.chunks_mut(32).enumerate() {
        crypt(block, 0..block.len(), 0, key ^ ((offset + 32 * i) >> 2) as u16);
    }
}

impl SydfsImage {
    /// Follow the three lists from the outside in, checking every checksum on
    /// the way.
    pub fn parse(raw: &[u8]) -> Result<SydfsImage> {
        let len = raw.len();
        ensure!(starts_with_header(raw), "no valid firmware header found");
        let head = fixed(&raw[..32]);
        let first_count = u32le(&head, 12);
        ensure!(
            (1..=16).contains(&first_count),
            "the first file list makes no sense"
        );
        let list = &raw[32..32 + 32 * first_count];
        ensure!(
            crc16(list) == u16le(&head, 2),
            "the first file list has a wrong checksum"
        );
        let mut first = Vec::new();
        for (i, e) in list.chunks(32).enumerate() {
            first.push(entry(&fixed(e), 32 + 32 * i, 0, len)?);
        }
        find(&first, "uboot.boot")?;
        let index = find(&first, "_____.____2")?.clone();
        let app = find(&first, "user.app")?.clone();
        let index_crc_is_fixed =
            index.crc == crc16(&vec![0xFF; index.data.len()]);
        ensure!(
            index_crc_is_fixed || crc16(&raw[index.data.clone()]) == index.crc,
            "the index has a wrong checksum"
        );

        let mut second = Vec::new();
        for (i, e) in raw[index.data.clone()].as_chunks::<32>().0.iter().enumerate() {
            if e.iter().all(|&b| b == 0xFF) {
                break; // the rest is empty
            }
            second.push(entry(e, index.data.start + 32 * i, 0, len)?);
        }
        let (app2, sys) =
            (find(&second, "user.app")?, find(&second, "sys.cfg")?);
        ensure!(
            app2.data == app.data && app2.crc == app.crc,
            "the two user.app entries differ"
        );
        ensure!(
            sys.data.len() >= 40 && sys.data.end <= app.data.end + 0x1000,
            "sys.cfg makes no sense"
        );
        let key = find_key(raw, app.data.start, sys)
            .context("cannot work out the chip key")?;

        // The keystream covers user.app and sys.cfg, which follows it.
        let mut decrypted = raw.to_vec();
        let base = app.data.start;
        crypt(&mut decrypted, app.data.clone(), base, key);
        ensure!(
            crc16(&decrypted[app.data.clone()]) == app.crc,
            "program checksum is wrong: the image is damaged"
        );
        let mut cfg = raw.to_vec();
        crypt(&mut cfg, sys.data.clone(), base, key);
        let cfg = &cfg[sys.data.clone()];
        let word = |i: usize| u32le(cfg, 4 * i);
        ensure!(
            word(1) == len && word(6) == base,
            "sys.cfg does not match this flash"
        );

        // Third list.
        let files_at =
            base.checked_add(word(3)).filter(|&a| a + 32 <= app.data.end);
        let files_at = files_at.context("the list of files makes no sense")?;
        let head = &decrypted[files_at..files_at + 32];
        ensure!(
            crc16(&head[2..]) == u16le(head, 0),
            "the list of files has a wrong checksum"
        );
        let count = u32le(head, 12);
        ensure!(
            (1..=256).contains(&count)
                && files_at + 32 + 32 * count <= app.data.end,
            "the list of files makes no sense"
        );
        let list = &decrypted[files_at + 32..files_at + 32 + 32 * count];
        ensure!(
            crc16(list) == u16le(head, 2),
            "the list of files has a wrong checksum"
        );
        let mut files = Vec::new();
        for (i, e) in list.chunks(32).enumerate() {
            let f = entry(e, files_at + 32 + 32 * i, base, files_at)?;
            ensure!(
                crc16(&decrypted[f.data.clone()]) == f.crc,
                "{} has a wrong checksum",
                f.name
            );
            files.push(f);
        }

        let config = find(&files, "bt_cfg.bin")?.clone();
        let c = &decrypted[config.data.clone()];
        ensure!(
            c.len() > NAME_COUNT
                && u16le(c, 2) as usize == c.len()
                && crc16(&c[2..]) == u16le(c, 0),
            "bt_cfg.bin is not in the expected format"
        );
        ensure!(
            c[NAME_COUNT] == 1,
            "this firmware has {} Bluetooth names; only one is supported",
            c[NAME_COUNT]
        );
        let name_format = NameFormat::of(c)
            .context("the name record is not in a known format")?;

        // Areas that the module writes by itself: magic name, start, size.
        let zones_at = base
            .checked_add(word(8))
            .filter(|&a| a + word(9) <= len && word(9) >= 32);
        let zones_at = zones_at.context("the data areas make no sense")?;
        let btif = raw[zones_at..zones_at + word(9)]
            .as_chunks::<16>().0.iter()
            .find(|z| &z[..4] == b"BTIF");
        let btif = btif.context("the firmware has no Bluetooth data area")?;
        let (start, size) = (u32le(btif, 4), u32le(btif, 8));
        let end = start
            .checked_add(size)
            .filter(|&e| e <= len && start >= zones_at + word(9));
        let btif = start..end.context("Bluetooth data area makes no sense")?;

        // The copy must be a valid file with the same size and format.
        let copy_at = Some(btif.start + COPY_AT).filter(|&at| {
            let copy = raw.get(at..at + config.data.len());
            copy.is_some_and(|b| {
                at + b.len() <= btif.end
                    && u16le(b, 2) as usize == b.len()
                    && crc16(&b[2..]) == u16le(b, 0)
                    && b[NAME_COUNT] == 1
                    && NameFormat::of(b).is_some_and(|f| f.at == name_format.at)
            })
        });

        Ok(SydfsImage {
            raw: raw.to_vec(),
            decrypted,
            key,
            btif,
            app: app.data.clone(),
            index: index.data.clone(),
            app_entries: [app.entry, app2.entry],
            index_entry: index.entry,
            first_count,
            files_at,
            files,
            config,
            name_format,
            copy_at,
            index_crc_is_fixed,
        })
    }

    /// Read the name from the `bt_cfg.bin` that starts at `config`.
    fn name_at(&self, config: usize) -> String {
        let at = config + self.name_format.at;
        let field = &self.decrypted[at..at + self.name_format.size];
        String::from_utf8_lossy(field.split(|&b| b == 0).next().unwrap_or(&[]))
            .into_owned()
    }

    /// The module's Bluetooth name. If the module has its own copy of the
    /// settings, that is the one it uses.
    pub fn name(&self) -> String {
        self.name_at(self.copy_at.unwrap_or(self.config.data.start))
    }

    /// The settings that the module uses, or `None` if they are not where we
    /// know them. The PIN before them shows that we are in the right place.
    pub fn settings(&self) -> Option<RadioSettings> {
        let start = self.copy_at.unwrap_or(self.config.data.start);
        let config = &self.decrypted[start..start + self.config.data.len()];
        let b = config.get(PIN..PIN + 13)?;
        let found = b[..4].iter().all(u8::is_ascii_digit);
        found.then(|| RadioSettings {
            power: b[10],
            speaker: b[11],
            microphone: b[12],
        })
    }

    /// The parts of the `btif` area that a new name changes. The rest of that
    /// area belongs to this one module.
    pub fn name_in_btif(&self) -> Vec<Range<usize>> {
        let f = self.name_format;
        self.copy_at
            .map(|at| vec![at..at + 2, at + f.at..at + f.at + f.size])
            .unwrap_or_default()
    }

    /// The same image with another name.
    pub fn with_name(&self, name: &str) -> Result<Vec<u8>> {
        let format = self.name_format;
        let limit = format.size - 1;
        ensure!(name.len() <= limit, NameTooLong { bytes: name.len(), limit });
        let mut p = self.decrypted.clone();
        let mut allowed: Vec<Range<usize>> = Vec::new();
        let mut put = |p: &mut Vec<u8>, at: usize, crc: u16| {
            p[at..at + 2].copy_from_slice(&crc.to_le_bytes());
            allowed.push(at..at + 2);
        };
        // From the inside out: each checksum covers the ones before it.
        let cfg = self.config.data.clone();
        let start = cfg.start + format.at;
        let field = start..start + format.size;
        p[field.clone()].fill(0);
        p[field.start..field.start + name.len()]
            .copy_from_slice(name.as_bytes());
        if let Some(at) = format.crc {
            let c = crc16(&p[field.clone()]);
            put(&mut p, cfg.start + at, c);
        }
        let c = crc16(&p[cfg.start + 2..cfg.end]);
        put(&mut p, cfg.start, c);
        let c = crc16(&p[cfg.clone()]);
        put(&mut p, self.config.entry + 2, c);
        // The module's own copy gets the same name.
        if let Some(at) = self.copy_at {
            let copy = at + format.at..at + format.at + format.size;
            p.copy_within(field.clone(), copy.start);
            if let Some(crc) = format.crc {
                let c = crc16(&p[copy.clone()]);
                put(&mut p, at + crc, c);
            }
            let c = crc16(&p[at + 2..at + cfg.len()]);
            put(&mut p, at, c);
            allowed.push(copy);
        }
        let (raw, check) = self.seal(p, allowed, field)?;
        ensure!(
            check.name() == name
                && check.name_at(cfg.start) == name
                && check.copy_at == self.copy_at,
            "internal check of the new name failed"
        );
        Ok(raw)
    }

    /// The last step of every change: update the checksums from the list of
    /// files outwards, encrypt, decode the result as the module would, and
    /// make sure that nothing else changed.
    fn seal(
        &self,
        mut p: Vec<u8>,
        mut allowed: Vec<Range<usize>>,
        changed: Range<usize>,
    ) -> Result<(Vec<u8>, SydfsImage)> {
        allowed.push(changed);
        let mut put = |p: &mut Vec<u8>, at: usize, crc: u16| {
            p[at..at + 2].copy_from_slice(&crc.to_le_bytes());
            allowed.push(at..at + 2);
        };
        let c = crc16(
            &p[self.files_at + 32..self.files_at + 32 + 32 * self.files.len()],
        );
        put(&mut p, self.files_at + 2, c);
        let c = crc16(&p[self.files_at + 2..self.files_at + 32]);
        put(&mut p, self.files_at, c);

        let app = crc16(&p[self.app.clone()]);
        put(&mut p, self.app_entries[1] + 2, app);
        let index = if self.index_crc_is_fixed {
            crc16(&vec![0xFF; self.index.len()])
        } else {
            crc16(&p[self.index.clone()])
        };
        crypt(&mut p, self.app.clone(), self.app.start, self.key);

        // The first list is scrambled entry by entry.
        for (at, crc) in [(self.app_entries[0], app), (self.index_entry, index)]
        {
            let mut e = fixed(&p[at..at + 32]);
            e[2..4].copy_from_slice(&crc.to_le_bytes());
            p[at..at + 32].copy_from_slice(&fixed(&e));
            allowed.push(at + 2..at + 4);
        }
        let mut head = fixed(&p[..32]);
        let c = crc16(&p[32..32 + 32 * self.first_count]);
        head[2..4].copy_from_slice(&c.to_le_bytes());
        let c = crc16(&head[2..]);
        head[..2].copy_from_slice(&c.to_le_bytes());
        p[..32].copy_from_slice(&fixed(&head));
        allowed.push(0..4);

        // Check it as the module would, and that nothing else changed.
        let check = SydfsImage::parse(&p)
            .context("internal check of the new image failed")?;
        ensure!(
            check.key == self.key,
            "internal check of the new image failed"
        );
        for i in (0..p.len()).filter(|&i| p[i] != self.raw[i]) {
            ensure!(
                allowed.iter().any(|r| r.contains(&i)),
                "internal check failed: unexpected change at {i:#x}"
            );
        }
        Ok((p, check))
    }

    // ---- Chimes ----
    //
    // MP3 files, one after another up to the list of files. Each starts on a
    // multiple of 512 bytes, with 0xFF in between. The program finds them by
    // name, so they can move.

    /// The module's chimes, as MP3 files.
    pub fn chimes(&self) -> Vec<Chime> {
        let mp3 = self
            .files
            .iter()
            .filter_map(|f| Some((f.name.strip_suffix(".mp3")?, f)));
        mp3.map(|(name, f)| Chime {
            name: name.into(),
            data: self.decrypted[f.data.clone()].to_vec(),
        })
        .collect()
    }

    /// Whether the module can have stereo chimes. A BR17 module came with one,
    /// so `export` can save one and it must be possible to put it back. We
    /// have not seen any in BR21 firmware.
    fn plays_stereo(&self) -> bool {
        self.name_format.crc.is_none()
    }

    /// The part of the flash that holds the chimes and nothing else.
    fn chime_area(&self) -> Result<Range<usize>> {
        let is_mp3 = |f: &&File| f.name.ends_with(".mp3");
        let start = self
            .files
            .iter()
            .filter(is_mp3)
            .map(|f| f.data.start)
            .min()
            .context("this firmware has no chimes")?;
        ensure!(
            self.files.iter().all(|f| is_mp3(&f) || f.data.end <= start),
            "the chimes are not where they are expected"
        );
        Ok(start..self.files_at)
    }

    /// Bytes available for all chimes together.
    pub fn chime_space(&self) -> Result<usize> {
        self.chime_area().map(|a| a.len())
    }

    /// Write all the chimes into `p`, one after another, and update their
    /// entries in the list. Returns where those entries changed.
    fn place_chimes(
        &self,
        p: &mut [u8],
        chimes: &[Chime],
    ) -> Result<Vec<Range<usize>>> {
        let (area, base) = (self.chime_area()?, self.app.start);
        let needed = chimes
            .iter()
            .fold(area.start, |at, s| align(at, base) + s.data.len());
        if needed > area.end {
            bail!(
                "the chimes are too long by {:.1} seconds. Shorten them, or \
                also replace another chime with a shorter one",
                ((needed - area.end) as f64 / BYTES_PER_SECOND as f64).max(0.1)
            );
        }
        p[area.clone()].fill(0xFF);
        let (mut at, mut entries) = (area.start, Vec::new());
        for s in chimes {
            at = align(at, base);
            let end = at + s.data.len();
            p[at..end].copy_from_slice(&s.data);
            let file = self
                .files
                .iter()
                .find(|f| f.name.strip_suffix(".mp3") == Some(s.name.as_str()));
            let e = file.context("chime not found")?.entry;
            p[e + 2..e + 4].copy_from_slice(&crc16(&s.data).to_le_bytes());
            p[e + 4..e + 8]
                .copy_from_slice(&((at - base) as u32).to_le_bytes());
            p[e + 8..e + 12]
                .copy_from_slice(&(s.data.len() as u32).to_le_bytes());
            entries.push(e + 2..e + 12);
            at = end;
        }
        Ok(entries)
    }

    /// The same image with some chimes replaced. The others may move, but
    /// nothing outside the chime area does.
    pub fn with_chimes(&self, new: &[Chime]) -> Result<Vec<u8>> {
        let mut chimes = self.chimes();
        // Placing the same chimes again must give the same bytes. If it does
        // not, the layout is not the one we know and changing it is not safe.
        let mut p = self.decrypted.clone();
        self.place_chimes(&mut p, &chimes)?;
        ensure!(
            p == self.decrypted,
            "the chimes are not stored in the expected way"
        );

        for (i, s) in new.iter().enumerate() {
            ensure!(
                !new[..i].iter().any(|o| o.name == s.name),
                "{} is given twice",
                s.name
            );
            let mono = crate::mp3::is_mono(&s.data)
                .with_context(|| format!("{} is not a valid chime", s.name))?;
            ensure!(
                mono || self.plays_stereo(),
                "the file for {} is stereo, and this chip needs mono; use a \
                WAV file",
                s.name
            );
            let old = chimes.iter_mut().find(|o| o.name == s.name);
            old.with_context(|| {
                format!("the module has no chime called {}", s.name)
            })?
            .data = s.data.clone();
        }
        let entries = self.place_chimes(&mut p, &chimes)?;
        let (raw, check) = self.seal(p, entries, self.chime_area()?)?;
        ensure!(
            check.chimes() == chimes && check.name() == self.name(),
            "internal check of the new chimes failed"
        );
        Ok(raw)
    }
}

/// The next position where a chime can start: a multiple of 512, counted from
/// the start of `user.app`.
fn align(at: usize, base: usize) -> usize {
    base + (at - base).next_multiple_of(512)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A small made-up image in the real format, so that the tests don't need
    /// a real backup.
    pub fn sample(key: u16, name: &str) -> Vec<u8> {
        sample_of(key, name, false)
    }

    /// The same, in the BR21 or in the BR17 variant.
    fn sample_of(key: u16, name: &str, br17: bool) -> Vec<u8> {
        let mut p = vec![0xFFu8; 0x80000];
        let e =
            |t: u8, crc: u16, off: usize, size: usize, n: u32, name: &str| {
                let mut v = vec![t, 0];
                v.extend(crc.to_le_bytes());
                v.extend((off as u32).to_le_bytes());
                v.extend((size as u32).to_le_bytes());
                v.extend(n.to_le_bytes());
                v.extend(name.as_bytes());
                v.resize(32, 0);
                v
            };
        let head = |list: &[u8], n: u32| {
            let mut v = crc16(list).to_le_bytes().to_vec();
            v.extend([0; 8]);
            v.extend(n.to_le_bytes());
            v.resize(30, 0);
            let mut h = crc16(&v).to_le_bytes().to_vec();
            h.extend(v);
            h
        };
        let base = 0x25C0;
        let mut cfg = vec![0xFF; 704];
        cfg[2..4].copy_from_slice(&704u16.to_le_bytes());
        cfg[4] = 1;
        cfg[5..37].fill(0);
        cfg[PIN..PIN + 4].copy_from_slice(b"0000");
        cfg[PIN + 10..PIN + 13].copy_from_slice(&[7, 20, 21]);
        let at = if br17 { 5 } else { 7 };
        cfg[at..at + name.len()].copy_from_slice(name.as_bytes());
        if !br17 {
            let c = crc16(&cfg[7..37]);
            cfg[5..7].copy_from_slice(&c.to_le_bytes());
        }
        let c = crc16(&cfg[2..]);
        cfg[..2].copy_from_slice(&c.to_le_bytes());
        let mut app = vec![0xFF; 0x2000];
        let code: Vec<u8> = (0..0x900).map(|i| (i * 7) as u8).collect();
        app[..0x900].copy_from_slice(&code);
        app[0x1000..0x1000 + 704].copy_from_slice(&cfg);
        app[0x1400..0x1464].fill(3);
        app[0x1600..0x1664].fill(4);
        let list = [
            e(0, crc16(&code), 0, 0x900, 0, "sdk.app"),
            e(0, crc16(&cfg), 0x1000, 704, 1, "bt_cfg.bin"),
            e(0, crc16(&[3; 100]), 0x1400, 100, 2, "ring.mp3"),
            e(0, crc16(&[4; 100]), 0x1600, 100, 3, "pc.mp3"),
        ]
        .concat();
        let h = head(&list, 4);
        app[0x1800..0x1820].copy_from_slice(&h);
        app[0x1820..0x18A0].copy_from_slice(&list);
        let app_crc = crc16(&app);
        let words =
            [0u32, 0x80000, 0x5000, 0x1800, 0, 0, base as u32, 0, 0x2060, 32];
        let sys: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        p[base..base + 0x2000].copy_from_slice(&app);
        p[base + 0x2000..base + 0x2000 + sys.len()].copy_from_slice(&sys);
        crypt(&mut p, base..base + 0x2000 + sys.len(), base, key);
        for (i, (n, at, size)) in
            [(b"PRCT", 0u32, 0x5000u32), (b"BTIF", 0x6E000, 0x1000)]
                .iter()
                .enumerate()
        {
            let z = base + 0x2060 + 16 * i;
            p[z..z + 4].copy_from_slice(*n);
            p[z + 4..z + 8].copy_from_slice(&at.to_le_bytes());
            p[z + 8..z + 12].copy_from_slice(&size.to_le_bytes());
        }
        let index = [
            e(2, app_crc, base, 0x2000, 0, "user.app"),
            e(6, crc16(&sys), base + 0x2000, sys.len(), 1, "sys.cfg"),
        ]
        .concat();
        p[0x2000..0x2040].copy_from_slice(&index);
        // In BR17, the index has empty space, and the checksum of an empty one.
        let index_size = if br17 { 128 } else { 64 };
        let index_crc = if br17 { crc16(&[0xFF; 128]) } else { crc16(&index) };
        let first: Vec<u8> = [
            e(1, 0, 0x200, 0x100, 0, "uboot.boot"),
            e(3, index_crc, 0x2000, index_size, 1, "_____.____2"),
            e(2, app_crc, base, 0x2000, 2, "user.app"),
        ]
        .iter()
        .flat_map(|x| fixed(x))
        .collect();
        p[..32].copy_from_slice(&fixed(&head(&first, 3)));
        p[32..128].copy_from_slice(&first);
        p
    }

    /// A renamed image must equal one made with that name.
    #[test]
    fn reads_and_renames() {
        let img = SydfsImage::parse(&sample(0x2606, "XY-BT")).unwrap();
        assert_eq!(
            (img.name().as_str(), img.key, img.btif.clone()),
            ("XY-BT", 0x2606, 0x6E000..0x6F000)
        );
        let max = "x".repeat(29);
        for name in ["SABA Freiburg 100", "Ñandú", max.as_str()] {
            assert!(img.with_name(name).unwrap() == sample(0x2606, name));
        }
        assert!(img.with_name(&"x".repeat(30)).is_err());
    }

    /// The settings are read from the module's own copy, if it has one.
    #[test]
    fn reads_settings() {
        for (key, br17) in [(0x2606, false), (0x3496, true)] {
            let mut raw = sample_of(key, "Name", br17);
            let img = SydfsImage::parse(&raw).unwrap();
            let expected =
                RadioSettings { power: 7, speaker: 20, microphone: 21 };
            assert_eq!(img.settings(), Some(expected));
            let mut copy = img.decrypted[img.config.data.clone()].to_vec();
            copy[PIN + 10] = 9;
            let c = crc16(&copy[2..]);
            copy[..2].copy_from_slice(&c.to_le_bytes());
            raw[0x6E020..0x6E020 + copy.len()].copy_from_slice(&copy);
            let img = SydfsImage::parse(&raw).unwrap();
            assert_eq!(img.settings().unwrap().power, 9);
        }
    }

    /// The older BR17 variant works the same, with names up to 31 bytes.
    #[test]
    fn br17_variant() {
        let raw = sample_of(0x3496, "LQSC_BT", true);
        let img = SydfsImage::parse(&raw).unwrap();
        assert_eq!((img.name().as_str(), img.key), ("LQSC_BT", 0x3496));
        let max = "x".repeat(31);
        for name in ["SABA Freiburg 100", "Ñandú", max.as_str()] {
            let new = img.with_name(name).unwrap();
            assert!(new == sample_of(0x3496, name, true));
        }
        assert!(img.with_name(&"x".repeat(32)).is_err());
        let frame = [&[0xFF, 0xF3, 0x38, 0xC4][..], &[7; 104]].concat();
        let chime = Chime { name: "pc".into(), data: frame.repeat(2) };
        let new = img.with_chimes(&[chime.clone()]).unwrap();
        let back = SydfsImage::parse(&new).unwrap();
        assert!(back.chimes().contains(&chime) && back.name() == "LQSC_BT");
        // Stereo chimes are for BR17 only.
        let stereo = [&[0xFF, 0xF3, 0x38, 0x44][..], &[7; 104]].concat();
        let chime = Chime { name: "pc".into(), data: stereo };
        assert!(img.with_chimes(&[chime.clone()]).is_ok());
        let br21 = SydfsImage::parse(&sample(0x2606, "XY-BT")).unwrap();
        assert!(br21.with_chimes(&[chime]).is_err());
        for at in [5, 0x40, 0x2004, 0x35C8, 0x2700, 0x3DD0, 0x3DF0, 0x45D0] {
            let mut bad = raw.clone();
            bad[at] ^= 1;
            assert!(SydfsImage::parse(&bad).is_err(), "{at:#x}");
        }
    }

    /// A module with its own copy of the settings gets the new name in both
    /// places, also when the two were different.
    #[test]
    fn renames_the_copy_too() {
        let mut raw = sample_of(0x3496, "Old", true);
        let img = SydfsImage::parse(&raw).unwrap();
        assert!(img.name_in_btif().is_empty());
        let config = img.decrypted[img.config.data.clone()].to_vec();
        raw[0x6E020..0x6E020 + config.len()].copy_from_slice(&config);
        raw[0x6E000..0x6E00F].fill(0x55); // data of this module only
        let img = SydfsImage::parse(&raw).unwrap();
        let new = img.with_name("New name").unwrap();
        let back = SydfsImage::parse(&new).unwrap();
        assert_eq!(back.name(), "New name");
        assert_eq!(back.name_at(back.config.data.start), "New name");
        assert_eq!(back.with_name("Old").unwrap(), raw);
        // Only the first one changed, as an older version of the program did.
        let mut half = new.clone();
        half[0x6E000..0x6F000].copy_from_slice(&raw[0x6E000..0x6F000]);
        let half = SydfsImage::parse(&half).unwrap();
        assert_eq!(half.name(), "Old");
        assert!(half.with_name("New name").unwrap() == new);
    }

    /// New chimes fit, move the others, and are refused when too long.
    #[test]
    fn replaces_chimes() {
        let img = SydfsImage::parse(&sample(0x2606, "XY-BT")).unwrap();
        // The sample's chime area is 1 KB: 512 bytes for each of two chimes.
        assert_eq!(img.chime_space().unwrap(), 0x400);
        let chime = |name: &str, frames: usize| {
            let frame = [&[0xFF, 0xF3, 0x38, 0xC4][..], &[7; 104]].concat();
            Chime { name: name.into(), data: frame.repeat(frames) }
        };
        for new in [
            vec![chime("ring", 1)],
            vec![chime("ring", 4), chime("pc", 1)],
            vec![chime("pc", 4)],
        ] {
            let after =
                SydfsImage::parse(&img.with_chimes(&new).unwrap()).unwrap();
            assert_eq!(after.name(), "XY-BT");
            assert!(
                after.chimes().len() == 2
                    && new.iter().all(|s| after.chimes().contains(s))
            );
        }
        for bad in [
            vec![chime("ring", 5), chime("pc", 5)],
            vec![chime("nope", 1)],
            vec![chime("pc", 1), chime("pc", 1)],
        ] {
            assert!(img.with_chimes(&bad).is_err());
        }
        let bad = Chime { name: "pc".into(), data: vec![1; 50] };
        assert!(img.with_chimes(&[bad]).is_err());
    }

    /// One wrong bit anywhere that matters must be noticed.
    #[test]
    fn rejects_damage() {
        let good = sample(0x2606, "XY-BT");
        // First list, index, name, program, list of files, sys.cfg.
        for at in [5, 0x40, 0x2004, 0x35C8, 0x2700, 0x3DD0, 0x3DF0, 0x45D0] {
            let mut bad = good.clone();
            bad[at] ^= 1;
            assert!(SydfsImage::parse(&bad).is_err(), "{at:#x}");
        }
        assert!(SydfsImage::parse(&vec![0xFF; 0x80000]).is_err());
    }
}
