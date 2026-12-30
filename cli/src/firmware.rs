//! The contents of a module, whichever format they are in.
//!
//! JieLi has used two formats for the flash of its chips: SYDFS in older ones
//! and JLFS in newer ones. The format says how to read what is in the flash,
//! while the chip family, in the `chip` module, says how to talk to the chip.
//! Several families share each format.
//!
//! `Firmware` is what the rest of the program works with. It finds out which
//! format some flash contents have and passes each request on to the right
//! decoder. This is also where the common chime names are translated to those
//! that each firmware uses.

use crate::audio::has_extension;
use crate::image::{Chime, Settings};
use crate::jlfs::{self, JlfsImage};
use crate::sydfs::{self, SydfsImage};
use crate::{mp3, wtg};
use anyhow::{bail, ensure, Context, Result};
use std::ops::Range;
use std::path::Path;

/// A chime to put in a module. WTG and MP3 files are used as they are, so they
/// only fit one of the formats.
pub struct NewChime {
    /// The chime it replaces, as the user typed it.
    pub name: String,
    /// The sound for JLFS firmware, unless the user gave an MP3 file.
    pub wtg: Option<Vec<u8>>,
    /// The sound for SYDFS firmware, unless the user gave a WTG file.
    pub mp3: Option<Vec<u8>>,
}

impl NewChime {
    /// Load a chime from a file. A WAV file is converted to every format,
    /// because at this point we don't know which chip it is for.
    pub fn load(name: &str, path: &Path, raw: bool) -> Result<NewChime> {
        let name =
            name.trim_end_matches(".wtg").trim_end_matches(".mp3").to_string();
        let is = |ext| has_extension(path, ext);
        let wtg = if is("mp3") { None } else { Some(wtg::load(path, raw)?) };
        let mp3 = if is("wtg") { None } else { Some(mp3::load(path, raw)?) };
        Ok(NewChime { name, wtg, mp3 })
    }
}

/// Decoded flash contents, with one variant per format. To support another
/// format, add a variant and its own module.
pub enum Firmware {
    /// JieLi's older format, as in BR17 (AC690N) and BR21 (AC692N) chips.
    Sydfs(SydfsImage),
    /// The newer format, as in BR25 (AC696N) and BR23 (AC695N) chips.
    Jlfs(JlfsImage),
}

impl Firmware {
    /// Find out the format and decode. An error means that the contents are
    /// damaged or not supported, so nothing may be written from them.
    pub fn parse(raw: &[u8]) -> Result<Firmware> {
        ensure!(
            matches!(raw.len(), 0x40000 | 0x80000 | 0x100000 | 0x200000),
            "not a full flash backup ({} bytes)",
            raw.len()
        );
        // JLFS firmware also starts with a header like the one of SYDFS, so
        // look for the part that only JLFS has.
        if jlfs::find_key(raw).is_none() && sydfs::starts_with_header(raw) {
            return SydfsImage::parse(raw).map(Firmware::Sydfs);
        }
        JlfsImage::parse(raw).map(Firmware::Jlfs)
    }

    /// The chip key that the firmware is encrypted with. It must match the
    /// chip's own key, or the module will not start.
    pub fn key(&self) -> u16 {
        match self {
            Firmware::Jlfs(i) => i.key,
            Firmware::Sydfs(i) => i.key,
        }
    }

    /// Where the module keeps its Bluetooth address. `restore` uses it to
    /// avoid giving two modules the same one.
    pub fn btif(&self) -> Range<usize> {
        match self {
            Firmware::Jlfs(i) => i.btif.clone(),
            Firmware::Sydfs(i) => i.btif.clone(),
        }
    }

    /// Whether two flash contents with this layout have the same data in the
    /// `btif` area, which means that they are from the same module. The name
    /// doesn't count, because some modules keep a copy of it there.
    pub fn same_btif(&self, a: &[u8], b: &[u8]) -> bool {
        let name = match self {
            Firmware::Jlfs(_) => Vec::new(),
            Firmware::Sydfs(i) => i.name_in_btif(),
        };
        self.btif().all(|i| a[i] == b[i] || name.iter().any(|r| r.contains(&i)))
    }

    /// The module's Bluetooth name.
    pub fn name(&self) -> String {
        match self {
            Firmware::Jlfs(i) => i.name(),
            Firmware::Sydfs(i) => i.name(),
        }
    }

    /// The flash contents with another Bluetooth name. Like all the `with_`
    /// functions, it returns a new image and leaves this one as it is.
    pub fn with_name(&self, name: &str) -> Result<Vec<u8>> {
        crate::image::check_name(name)?;
        match self {
            Firmware::Jlfs(i) => i.with_name(name),
            Firmware::Sydfs(i) => i.with_name(name),
        }
    }

    /// The JLFS image, for what we can only do in that format so far.
    pub fn jlfs(&self) -> Result<&JlfsImage> {
        match self {
            Firmware::Jlfs(i) => Ok(i),
            Firmware::Sydfs(_) => {
                bail!("this is not supported yet for AC692N and AC690N chips")
            }
        }
    }

    /// The flash contents with other settings.
    pub fn with_settings(&self, new: Settings) -> Result<Vec<u8>> {
        self.jlfs()?.with_settings(new)
    }

    /// The module's chimes, with the names that its own firmware uses.
    pub fn chimes(&self) -> Result<Vec<Chime>> {
        match self {
            Firmware::Jlfs(i) => i.chimes(),
            Firmware::Sydfs(i) => Ok(i.chimes()),
        }
    }

    /// How much the chimes take up together and how much space there is, both
    /// in seconds.
    pub fn chime_space(&self) -> Result<(f64, f64)> {
        let used = |align| {
            self.chimes().map(|s| {
                s.iter()
                    .map(|s| s.data.len().next_multiple_of(align))
                    .sum::<usize>()
            })
        };
        let (used, space, rate) = match self {
            Firmware::Jlfs(i) => (used(16)?, i.chime_space()?, 1000),
            Firmware::Sydfs(i) => {
                (used(512)?, i.chime_space()?, mp3::BYTES_PER_SECOND)
            }
        };
        Ok((used as f64 / rate as f64, space as f64 / rate as f64))
    }

    /// How long a chime plays.
    pub fn seconds(&self, chime: &Chime) -> f64 {
        match self {
            Firmware::Jlfs(_) => wtg::seconds(&chime.data),
            Firmware::Sydfs(_) => mp3::seconds(&chime.data).unwrap_or(0.0),
        }
    }

    /// The flash contents with some chimes replaced. It picks the right format
    /// and finds each chime by its common name.
    pub fn with_chimes(&self, new: &[NewChime]) -> Result<Vec<u8>> {
        let chimes = self.chimes()?;
        let pick =
            |format: fn(&NewChime) -> &Option<Vec<u8>>| -> Result<Vec<Chime>> {
                let one = |s: &NewChime| {
                    let data = format(s).clone().with_context(|| {
                        format!(
                            "the file for {} is for another kind of \
                            chip; use a WAV file",
                            s.name
                        )
                    })?;
                    Ok(Chime {
                        name: find_chime(&s.name, &chimes)?.to_string(),
                        data,
                    })
                };
                let picked: Vec<Chime> =
                    new.iter().map(one).collect::<Result<_>>()?;
                for (i, s) in picked.iter().enumerate() {
                    let twice = picked[..i].iter().any(|o| o.name == s.name);
                    ensure!(
                        !twice,
                        "{} is given twice",
                        chime_name(&s.name, &chimes)
                    );
                }
                Ok(picked)
            };
        match self {
            Firmware::Jlfs(i) => i.with_chimes(&pick(|c| &c.wtg)?),
            Firmware::Sydfs(i) => i.with_chimes(&pick(|c| &c.mp3)?),
        }
    }
}

// ---- Chime names ----

/// One set of chime names for all chips, because JieLi's older firmware says
/// `connect` where newer firmware says `bt_conn`, and so on: the name used by
/// this program, JieLi's names for it, and when it plays.
const CHIME_NAMES: [(&str, &[&str], &str); 19] = [
    ("connect", &["bt_conn", "connect"], "device connected"),
    ("disconnect", &["bt_dconn", "disconnect"], "device disconnected"),
    ("power-on", &["power_on", "poweron"], "switched on"),
    ("power-off", &["power_off", "poweroff"], "switched off"),
    ("low-battery", &["low_power"], "battery low"),
    ("ring", &["ring"], "incoming call"),
    ("max-volume", &["vol_max"], "volume at maximum"),
    ("bluetooth", &["bt"], "Bluetooth mode"),
    ("music", &["music"], "music mode (card or USB drive)"),
    ("sd-card", &["sd"], "memory card mode"),
    ("usb-drive", &["udisk"], "USB drive mode"),
    ("computer", &["pc"], "computer mode (USB sound card)"),
    ("radio", &["fm", "radio"], "radio mode"),
    ("line-in", &["linein"], "line-in mode"),
    ("optical", &["spdif"], "optical input mode"),
    ("record", &["record"], "recording mode"),
    ("clock", &["rtc"], "clock mode"),
    ("pair-connect", &["tws_conn"], "second speaker connected"),
    ("pair-disconnect", &["tws_dconn"], "second speaker disconnected"),
];

/// The row of `CHIME_NAMES` for one of JieLi's names.
fn known_chime(
    internal: &str,
) -> Option<&'static (&'static str, &'static [&'static str], &'static str)> {
    CHIME_NAMES.iter().find(|(_, names, _)| names.contains(&internal))
}

/// The common name for one of a module's chimes, for showing it to the user. A
/// chime that is not in the table, or that would get the same name as another
/// one, keeps JieLi's name.
pub fn chime_name<'a>(internal: &'a str, all: &[Chime]) -> &'a str {
    let Some((name, _, _)) = known_chime(internal) else {
        return internal;
    };
    let same = all
        .iter()
        .filter(|s| known_chime(&s.name).is_some_and(|r| r.0 == *name))
        .count();
    if same > 1 {
        internal
    } else {
        name
    }
}

/// When a chime plays, for showing it to the user.
pub fn chime_use(internal: &str) -> &'static str {
    match known_chime(internal) {
        Some((_, _, when)) => when,
        None if internal.len() == 1
            && internal.as_bytes()[0].is_ascii_digit() =>
        {
            "digit, for reading numbers aloud"
        }
        None => "",
    }
}

/// The opposite of `chime_name`: the module's own name for the chime the user
/// means. JieLi's names work too, from either kind of firmware.
fn find_chime<'a>(given: &str, all: &'a [Chime]) -> Result<&'a str> {
    let given = given.to_lowercase();
    if let Some(s) = all.iter().find(|s| s.name == given) {
        return Ok(&s.name);
    }
    let dashed = given.replace('_', "-");
    let wanted = CHIME_NAMES
        .iter()
        .find(|r| r.0 == dashed || r.1.contains(&given.as_str()))
        .map(|r| r.0);
    let matches: Vec<_> = all
        .iter()
        .filter(|s| {
            wanted.is_some() && known_chime(&s.name).map(|r| r.0) == wanted
        })
        .collect();
    match matches[..] {
        [one] => Ok(&one.name),
        _ => {
            let names: Vec<_> =
                all.iter().map(|s| chime_name(&s.name, all)).collect();
            bail!(
                "the module has no chime called {given}. It has: {}",
                names.join(", ")
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The chimes of a made-up module.
    fn module(names: &[&str]) -> Vec<Chime> {
        names
            .iter()
            .map(|n| Chime { name: n.to_string(), data: vec![] })
            .collect()
    }

    /// The same names must work on both kinds of firmware.
    #[test]
    fn same_names_for_all_formats() {
        let jlfs = module(&[
            "bt_conn",
            "bt_dconn",
            "low_power",
            "power_on",
            "ring",
            "7",
        ]);
        let sydfs = module(&[
            "connect",
            "disconnect",
            "low_power",
            "poweron",
            "ring",
            "7",
        ]);
        for all in [&jlfs, &sydfs] {
            let shown: Vec<_> =
                all.iter().map(|s| chime_name(&s.name, all)).collect();
            assert_eq!(
                shown,
                [
                    "connect",
                    "disconnect",
                    "low-battery",
                    "power-on",
                    "ring",
                    "7"
                ]
            );
            for (given, at) in [
                ("connect", 0),
                ("bt_conn", 0),
                ("Disconnect", 1),
                ("low_battery", 2),
                ("poweron", 3),
                ("power_on", 3),
                ("7", 5),
            ] {
                assert_eq!(
                    find_chime(given, all).unwrap(),
                    all[at].name,
                    "{given}"
                );
            }
            assert!(
                find_chime("computer", all).is_err()
                    && find_chime("nope", all).is_err()
            );
        }
    }

    /// No two chimes may share a name, in a module or in the table.
    #[test]
    fn names_stay_unique() {
        let all = module(&["fm", "radio", "extra"]);
        for s in &all {
            assert_eq!(chime_name(&s.name, &all), s.name);
            assert_eq!(find_chime(&s.name, &all).unwrap(), s.name);
        }
        for (i, a) in CHIME_NAMES.iter().enumerate() {
            for b in &CHIME_NAMES[..i] {
                assert!(
                    a.0 != b.0
                        && !a.1.iter().any(|n| b.1.contains(n) || b.0 == *n)
                        && !b.1.contains(&a.0)
                );
            }
        }
    }
}
