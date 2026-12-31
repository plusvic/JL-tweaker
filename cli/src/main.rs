//! The `jl-tweaker` command-line program.
//!
//! This file defines the commands and says what each one does, step by step.
//! The work itself is in the other modules:
//!
//! - `link` talks to the Pico over USB serial.
//! - `chip` reads and writes the flash of the module behind it.
//! - `firmware` understands what is in that flash, with one module for each of
//!   JieLi's two formats: `sydfs` for older chips and `jlfs` for newer ones.
//!   What they share is in `image`.
//! - `wtg` and `mp3` convert chimes, with help from `audio`.

mod audio;
mod chip;
mod firmware;
mod image;
mod jlfs;
mod link;
mod mp3;
mod sydfs;
mod wtg;

use anyhow::{bail, ensure, Context, Result};
use chip::Chip;
use clap::{Args, Parser, Subcommand};
use firmware::{chime_name, chime_use, Firmware, NewChime};
use image::{changed_sectors, Settings};
use indicatif::{ProgressBar, ProgressStyle};
use link::Link;
use std::fs;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use sydfs::SydfsImage;

/// Read, back up, rename and change the chimes and settings of JieLi Bluetooth
/// modules (AC696N, AC692N and AC690N; AC695N read-only).
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Serial port of the tool (found automatically if left out)
    #[arg(long, global = true)]
    port: Option<String>,
    /// Seconds to wait for the module to answer
    #[arg(
        long,
        global = true,
        default_value_t = 60,
        value_parser = clap::value_parser!(u8).range(1..=250)
    )]
    wait: u8,
    #[command(subcommand)]
    command: Command,
}

// The main commands. The comments on each one are also its help text.
#[derive(Subcommand)]
enum Command {
    /// Show the tool, the chip and the module's Bluetooth name
    Info {
        /// Also show each step of entering flash mode, to see why it fails
        #[arg(long, short)]
        verbose: bool,
        /// Don't send the flash-mode signal, to compare what the module does
        /// by itself (a test; use it with --verbose)
        #[arg(long)]
        no_signal: bool,
    },
    /// Save the module's whole flash memory to a file
    Backup {
        /// Where to save it (default: ~/jl-tweaker-backups)
        file: Option<PathBuf>,
    },
    /// Change the Bluetooth name (always saves a backup first)
    Rename {
        name: String,
        /// Don't ask for confirmation
        #[arg(short, long)]
        yes: bool,
    },
    /// Write a backup back to the module
    Restore {
        file: PathBuf,
        /// Don't ask for confirmation
        #[arg(short, long)]
        yes: bool,
        /// Allow a backup that came from a different module
        #[arg(long)]
        force: bool,
    },
    /// List, save or replace the module's chimes
    #[command(subcommand)]
    Chimes(ChimesCmd),
    /// Show or change the settings, such as the chime volume
    #[command(subcommand)]
    Settings(SettingsCmd),
    /// Show what a backup file contains (no tool needed)
    Inspect { file: PathBuf },
    /// Make a renamed copy of a backup file (no tool needed)
    Patch {
        file: PathBuf,
        name: String,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// List connected tools
    Ports,
    /// Restart the Pico as a USB drive, to update its firmware
    UpdateMode,
}

// The new values given to `settings set` and `settings patch`.
#[derive(Args)]
#[group(required = true, multiple = true)]
struct NewSettings {
    /// Volume of the module's chimes, from 1 to the module's maximum (usually
    /// 31)
    #[arg(long, value_name = "LEVEL")]
    chime_volume: Option<u8>,
    /// Minutes without a connection before switching off, from 1 to 255
    #[arg(long, value_name = "MINUTES")]
    auto_off: Option<u8>,
}

impl From<NewSettings> for Settings {
    /// Turn the command-line options into what `firmware` works with.
    fn from(n: NewSettings) -> Settings {
        Settings { chime_volume: n.chime_volume, auto_off: n.auto_off }
    }
}

// The commands under `settings`.
#[derive(Subcommand)]
enum SettingsCmd {
    /// Show the current values
    Show {
        /// Look in a backup file instead of the module
        #[arg(short, long)]
        file: Option<PathBuf>,
    },
    /// Change them in the module (always saves a backup first)
    Set {
        #[command(flatten)]
        new: NewSettings,
        /// Don't ask for confirmation
        #[arg(short, long)]
        yes: bool,
    },
    /// Make a copy of a backup file with other values (no tool needed)
    Patch {
        file: PathBuf,
        #[command(flatten)]
        new: NewSettings,
        #[arg(short, long)]
        output: PathBuf,
    },
}

// The commands under `chimes`.
#[derive(Subcommand)]
enum ChimesCmd {
    /// List the chimes and the space left
    List {
        /// Look in a backup file instead of the module
        #[arg(short, long)]
        file: Option<PathBuf>,
    },
    /// Save the chimes as WAV files, to listen to them
    Export {
        folder: PathBuf,
        /// Take them from a backup file instead of the module
        #[arg(short, long)]
        file: Option<PathBuf>,
    },
    /// Replace one or more chimes in the module (always saves a backup first)
    Set {
        /// Chime and WAV file, such as connect=chime.wav (see `chimes list`)
        #[arg(required = true, value_name = "CHIME=FILE")]
        chimes: Vec<String>,
        /// Use the audio as it is: don't trim silence or change the volume
        #[arg(long)]
        raw: bool,
        /// Don't ask for confirmation
        #[arg(short, long)]
        yes: bool,
    },
    /// Convert a WAV file to the module's format (no tool needed)
    Convert {
        input: PathBuf,
        /// File to create: .wtg, or .mp3 for AC692N chips
        output: PathBuf,
        /// Also save how it will sound, as a WAV file
        #[arg(short, long)]
        preview: Option<PathBuf>,
        /// Use the audio as it is: don't trim silence or change the volume
        #[arg(long)]
        raw: bool,
    },
    /// Make a copy of a backup file with other chimes (no tool needed)
    Patch {
        file: PathBuf,
        /// Chime and WAV file, such as connect=chime.wav (see `chimes list`)
        #[arg(required = true, value_name = "CHIME=FILE")]
        chimes: Vec<String>,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        raw: bool,
    },
}

/// Run the command and print any error in one place.
fn main() {
    if let Err(e) = run(Cli::parse()) {
        eprintln!("Error: {e:#}");
        std::process::exit(1);
    }
}

/// Carry out one command. The short ones are written out here, and the longer
/// ones have their own function.
fn run(cli: Cli) -> Result<()> {
    let port = cli.port.as_deref();
    match cli.command {
        Command::Info { verbose, no_signal } => {
            with_module_log(port, cli.wait, verbose, no_signal, |chip| {
                let flash = read_all(chip)?;
                let access = if chip.family.can_write {
                    ""
                } else {
                    ", read-only for now"
                };
                println!(
                    "Chip:       {} ({}), key {:#06x}{access}",
                    chip.family.id, chip.family.series, chip.key
                );
                println!(
                    "Flash:      {} KB, ID {:#08x}",
                    chip.flash_size / 1024,
                    chip.flash_id
                );
                match Firmware::parse(&flash) {
                    Ok(img) => println!("Name:       {}", img.name()),
                    Err(e) => println!("Name:       unknown ({e:#})"),
                }
                Ok(())
            })
        }
        Command::Backup { file } => with_module(port, cli.wait, |chip| {
            let flash = read_all(chip)?;
            let path = match file {
                Some(p) => {
                    save_new(&p, &flash)?;
                    p
                }
                None => save_backup(&flash)?,
            };
            println!("Backup:     {}", path.display());
            match Firmware::parse(&flash) {
                Ok(i) => println!("Name:       {}", i.name()),
                Err(e) => println!(
                    "Note: the backup is saved, but this firmware can't be \
                    renamed: {e:#}"
                ),
            }
            Ok(())
        }),
        Command::Rename { name, yes } => {
            image::check_name(&name)?;
            with_module(port, cli.wait, |chip| rename(chip, &name, yes))
        }
        Command::Restore { file, yes, force } => {
            let target = fs::read(&file)
                .with_context(|| format!("cannot read {}", file.display()))?;
            let img = Firmware::parse(&target)
                .with_context(|| format!("{} can't be used", file.display()))?;
            with_module(port, cli.wait, |chip| {
                restore(chip, &target, &img, yes, force)
            })
        }
        Command::Chimes(command) => chimes(port, cli.wait, command),
        Command::Settings(command) => settings(port, cli.wait, command),
        Command::Inspect { file } => {
            let img = read_image(&file)?;
            println!("Name:       {}", img.name());
            println!("Chip key:   {:#06x}", img.key());
            println!("Checksums:  OK");
            Ok(())
        }
        Command::Patch { file, name, output } => {
            let img = read_image(&file)?;
            save_new(&output, &img.with_name(&name)?)?;
            println!(
                "\"{}\" -> \"{name}\", saved as {}",
                img.name(),
                output.display()
            );
            Ok(())
        }
        Command::Ports => {
            let ports = link::find()?;
            if ports.is_empty() {
                println!("No tool found.");
            }
            for p in ports {
                match Link::open(Some(&p)) {
                    Ok(mut l) => {
                        let s = l.status()?;
                        let fault = if s.fault { ", overcurrent" } else { "" };
                        println!(
                            "{p}: firmware {}, module power {}{}{fault}",
                            l.firmware,
                            if s.power { "on" } else { "off" },
                            if s.ready { ", flash mode" } else { "" }
                        );
                    }
                    Err(e) => println!("{p}: {e:#}"),
                }
            }
            Ok(())
        }
        Command::UpdateMode => {
            Link::open(port)?.bootsel()?;
            println!(
                "The Pico is now a USB drive (RPI-RP2). Copy the new .uf2 \
                file onto it."
            );
            Ok(())
        }
    }
}

/// Put the module in flash mode, run `f`, and always switch the module off
/// afterwards. Every command that needs a module goes through here.
fn with_module(
    port: Option<&str>,
    wait: u8,
    f: impl FnOnce(&mut Chip<Link>) -> Result<()>,
) -> Result<()> {
    with_module_log(port, wait, false, false, f)
}

/// The same as `with_module`. With `log`, also show what happened while the
/// module was entering flash mode. `silent` is for `Link::enter`.
fn with_module_log(
    port: Option<&str>,
    wait: u8,
    log: bool,
    silent: bool,
    f: impl FnOnce(&mut Chip<Link>) -> Result<()>,
) -> Result<()> {
    let mut link = Link::open(port)?;
    println!("Tool:       {} (firmware {})", link.path, link.firmware);
    println!(
        "Waiting for the module... (no power switch? connect its 5V wire now)"
    );
    let result = link.enter(wait, silent).and_then(|()| {
        Chip::connect(&mut link).and_then(|mut chip| f(&mut chip))
    });
    if log {
        match link.event_log() {
            Ok(events) => print!("Steps:\n{events}"),
            Err(e) => eprintln!("No steps to show: {e:#}"),
        }
    }
    let off = link.power(false);
    result.and(off)
}

/// Read the module's whole flash, showing a progress bar.
fn read_all(chip: &mut Chip<Link>) -> Result<Vec<u8>> {
    let size = chip.flash_size;
    let bar = bar(size as u64, "Reading");
    let data = chip.read(0, size, |n| bar.set_position(n as u64))?;
    bar.finish_and_clear();
    Ok(data)
}

/// Open a backup file and check that it is one we understand.
fn read_image(file: &Path) -> Result<Firmware> {
    let raw = fs::read(file)
        .with_context(|| format!("cannot read {}", file.display()))?;
    Firmware::parse(&raw)
        .with_context(|| format!("{} can't be used", file.display()))
}

/// The first half of every command that changes the module: read it, save a
/// backup, and check that its firmware can be changed safely. `write` is the
/// second half.
fn read_for_change(
    chip: &mut Chip<Link>,
) -> Result<(Vec<u8>, PathBuf, Firmware)> {
    chip.check_can_write()?;
    let current = read_all(chip)?;
    let backup = save_backup(&current)?;
    println!("Backup:     {}", backup.display());
    let img = Firmware::parse(&current)
        .context("this firmware can't be changed; nothing was written")?;
    ensure!(
        img.key() == chip.key,
        "the firmware does not match the chip's key; nothing was written"
    );
    Ok((current, backup, img))
}

/// Run `f` on a backup file if one was given, and otherwise on the module. For
/// commands that only look.
fn with_image(
    port: Option<&str>,
    wait: u8,
    file: Option<PathBuf>,
    f: impl FnOnce(&Firmware) -> Result<()>,
) -> Result<()> {
    match file {
        Some(file) => f(&read_image(&file)?),
        None => with_module(port, wait, |chip| {
            f(&Firmware::parse(&read_all(chip)?)?)
        }),
    }
}

/// Carry out the `settings` commands.
fn settings(
    port: Option<&str>,
    wait: u8,
    command: SettingsCmd,
) -> Result<()> {
    match command {
        SettingsCmd::Show { file } => with_image(port, wait, file, |img| {
            let img = match img {
                Firmware::Jlfs(i) => i,
                Firmware::Sydfs(i) => return show_radio_settings(i),
            };
            let s = img.settings();
            match (s.chime_volume, img.max_volume()) {
                (Some(0), _) => println!("Chime volume:     full (0)"),
                (Some(v), Some(max)) => {
                    println!("Chime volume:     {v} of {max}")
                }
                _ => println!("Chime volume:     not in this firmware"),
            }
            match s.auto_off {
                Some(m) => println!(
                    "Switch-off time:  {} without a connection",
                    minutes(m)
                ),
                None => println!("Switch-off time:  not in this firmware"),
            }
            Ok(())
        }),
        SettingsCmd::Patch { file, new, output } => {
            save_new(&output, &read_image(&file)?.with_settings(new.into())?)?;
            println!("Saved {}", output.display());
            Ok(())
        }
        SettingsCmd::Set { new, yes } => with_module(port, wait, |chip| {
            let new: Settings = new.into();
            let (current, backup, firmware) = read_for_change(chip)?;
            let img = firmware.jlfs()?;
            let target =
                img.with_settings(new).context("nothing was written")?;
            if target == current {
                println!("The module already has these settings.");
                return Ok(());
            }
            let old = img.settings();
            if let (Some(a), Some(b)) = (old.chime_volume, new.chime_volume) {
                println!("Chime volume:     {a} -> {b}");
            }
            if let (Some(a), Some(b)) = (old.auto_off, new.auto_off) {
                println!("Switch-off time:  {} -> {}", minutes(a), minutes(b));
            }
            confirm(
                &format!("Write these settings to \"{}\"?", img.name()),
                yes,
            )?;
            write(chip, &current, &target, &backup)?;
            println!("Done. The new settings are in the module.");
            Ok(())
        }),
    }
}

/// Show the settings of AC692N and AC690N chips. They are not the same as the
/// ones of newer chips.
fn show_radio_settings(img: &SydfsImage) -> Result<()> {
    let s = img
        .settings()
        .context("the settings are not in this firmware's usual place")?;
    println!("Transmit power:   {}", s.power);
    println!("Call speaker:     {}", s.speaker);
    println!("Call microphone:  {}", s.microphone);
    Ok(())
}

/// "1 minute", "2 minutes" and so on.
fn minutes(m: u8) -> String {
    format!("{m} minute{}", if m == 1 { "" } else { "s" })
}

/// Carry out the `chimes` commands.
fn chimes(port: Option<&str>, wait: u8, command: ChimesCmd) -> Result<()> {
    match command {
        ChimesCmd::List { file } => with_image(port, wait, file, list_chimes),
        ChimesCmd::Export { folder, file } => {
            with_image(port, wait, file, |img| {
                fs::create_dir_all(&folder).with_context(|| {
                    format!("cannot create {}", folder.display())
                })?;
                let chimes = img.chimes()?;
                for s in &chimes {
                    let name = chime_name(&s.name, &chimes);
                    ensure!(
                        !name.contains(['/', '\\']),
                        "unexpected chime name {name:?}"
                    );
                    let file = |ext| folder.join(format!("{name}.{ext}"));
                    if let Firmware::Sydfs(_) = img {
                        save_new(&file("mp3"), &s.data)?;
                    } else {
                        save_new(&file("wtg"), &s.data)?;
                        save_new(&file("wav"), &wtg::to_wav(&s.data)?)?;
                    }
                    println!("{name:15} {:5.2} s", img.seconds(s));
                }
                println!("Saved in {}", folder.display());
                Ok(())
            })
        }
        ChimesCmd::Convert { input, output, preview, raw } => {
            if audio::has_extension(&output, "mp3") {
                ensure!(
                    preview.is_none(),
                    "no preview needed: you can play the MP3 itself"
                );
                let data = mp3::load(&input, raw)?;
                save_new(&output, &data)?;
                println!(
                    "Saved {} ({:.2} s)",
                    output.display(),
                    mp3::seconds(&data)?
                );
                return Ok(());
            }
            ensure!(
                audio::has_extension(&output, "wtg"),
                "the output file must end in .wtg, or .mp3 for AC692N chips"
            );
            let data = wtg::load(&input, raw)?;
            save_new(&output, &data)?;
            println!(
                "Saved {} ({:.2} s)",
                output.display(),
                wtg::seconds(&data)
            );
            if let Some(p) = preview {
                save_new(&p, &wtg::to_wav(&data)?)?;
                println!("Saved {}: this is how it will sound", p.display());
            }
            Ok(())
        }
        ChimesCmd::Patch { file, chimes, output, raw } => {
            let new = load_chimes(&chimes, raw)?;
            let target = read_image(&file)?.with_chimes(&new)?;
            save_new(&output, &target)?;
            println!("Saved {}", output.display());
            Ok(())
        }
        ChimesCmd::Set { chimes, raw, yes } => {
            let new = load_chimes(&chimes, raw)?; // before touching the module
            with_module(port, wait, |chip| {
                let (current, backup, img) = read_for_change(chip)?;
                let target =
                    img.with_chimes(&new).context("nothing was written")?;
                let after = Firmware::parse(&target)?.chimes()?;
                for (old, new) in img
                    .chimes()?
                    .iter()
                    .zip(&after)
                    .filter(|(old, new)| old != new)
                {
                    println!(
                        "{:15} {:5.2} s -> {:.2} s",
                        chime_name(&old.name, &after),
                        img.seconds(old),
                        img.seconds(new)
                    );
                }
                if target == current {
                    println!("The module already has these chimes.");
                    return Ok(());
                }
                let blocks = changed_sectors(&current, &target).len();
                confirm(
                    &format!(
                        "Write these chimes to \"{}\" ({blocks} blocks of 4 \
                        KB)?",
                        img.name()
                    ),
                    yes,
                )?;
                write(chip, &current, &target, &backup)?;
                println!("Done. The new chimes are in the module.");
                Ok(())
            })
        }
    }
}

/// Load the files given as `CHIME=FILE`. Done before touching the module, so
/// that a bad file is found early.
fn load_chimes(args: &[String], raw: bool) -> Result<Vec<NewChime>> {
    args.iter()
        .map(|arg| {
            let (name, file) = arg.split_once('=').with_context(|| {
                format!(
                    "\"{arg}\" should be a chime, an equals sign and a file, \
                    such as connect=chime.wav"
                )
            })?;
            NewChime::load(name, Path::new(file), raw)
        })
        .collect()
}

/// Print a table of the chimes and the space left.
fn list_chimes(img: &Firmware) -> Result<()> {
    let chimes = img.chimes()?;
    for s in &chimes {
        println!(
            "{:15} {:5.2} s  {}",
            chime_name(&s.name, &chimes),
            img.seconds(s),
            chime_use(&s.name)
        );
    }
    let (used, space) = img.chime_space()?;
    println!(
        "Space for about {space:.1} s in total, {:.1} s free",
        (space - used).max(0.0)
    );
    Ok(())
}

/// Carry out the `rename` command.
fn rename(chip: &mut Chip<Link>, name: &str, yes: bool) -> Result<()> {
    let (current, backup, img) = read_for_change(chip)?;
    if img.name() == name {
        println!("The module is already called \"{name}\".");
        return Ok(());
    }
    let target = img.with_name(name)?;
    confirm(&format!("Rename \"{}\" to \"{name}\"?", img.name()), yes)?;
    write(chip, &current, &target, &backup)?;
    println!(
        "Done. The module is now called \"{name}\". Forget the old name on \
        your phone and pair again."
    );
    Ok(())
}

/// Carry out the `restore` command. It takes care that two modules never end
/// up with the same Bluetooth address.
fn restore(
    chip: &mut Chip<Link>,
    target: &[u8],
    img: &Firmware,
    yes: bool,
    force: bool,
) -> Result<()> {
    chip.check_can_write()?;
    ensure!(
        target.len() == chip.flash_size,
        "the backup and the module's flash have different sizes; nothing was \
        written"
    );
    ensure!(
        img.key() == chip.key,
        "the backup is for a chip with another key; nothing was written"
    );
    let current = read_all(chip)?;
    if current == target {
        println!("The module already matches this backup.");
        return Ok(());
    }
    // The stored Bluetooth address identifies the module. A backup made before
    // the module's first start has none: then keep the address the module has
    // now.
    let area = img.btif();
    let mut target = target.to_vec();
    if !img.same_btif(&current, &target) {
        if target[area.clone()].iter().all(|&b| b == 0xFF) {
            target[area.clone()].copy_from_slice(&current[area]);
            // Some modules keep a copy of their name there too.
            let kept = Firmware::parse(&target)?;
            if kept.name() != img.name() {
                target = kept.with_name(&img.name())?;
            }
            println!(
                "The backup has no Bluetooth address, so the module keeps its \
                current one."
            );
        } else if !force {
            bail!(
                "this backup has a different Bluetooth address, so it may be \
                from another module; nothing was written.\nUse --force only \
                if you're sure: two modules must not share an address"
            );
        }
    }
    let target = target.as_slice();
    if current == target {
        println!("The module already matches this backup.");
        return Ok(());
    }
    let backup = save_backup(&current)?;
    println!("Backup of the current contents: {}", backup.display());
    confirm(&format!("Restore the backup named \"{}\"?", img.name()), yes)?;
    write(chip, &current, target, &backup)?;
    println!("Done. The backup is restored.");
    Ok(())
}

/// The second half of every command that changes the module: write the new
/// contents, and explain how to recover if that fails.
fn write(
    chip: &mut Chip<Link>,
    current: &[u8],
    target: &[u8],
    backup: &Path,
) -> Result<()> {
    println!("Writing. Don't unplug anything.");
    let bar = bar(1, "Writing");
    let r = chip.update(current, target, |n, total| {
        bar.set_length(total as u64);
        bar.set_position(n as u64);
    });
    bar.finish_and_clear();
    r.with_context(|| {
        format!(
            "WRITING FAILED. The module may not start, but it can be \
            recovered with\n  jl-tweaker restore \"{}\"\nCause",
            backup.display()
        )
    })?;
    println!("Checked:    the whole flash reads back correctly");
    Ok(())
}

/// Ask before writing, unless `--yes` was given.
fn confirm(question: &str, yes: bool) -> Result<()> {
    if yes {
        return Ok(());
    }
    ensure!(
        std::io::stdin().is_terminal(),
        "add --yes to run without confirmation; nothing was written"
    );
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut s = String::new();
    std::io::stdin().read_line(&mut s)?;
    ensure!(
        matches!(s.trim().to_lowercase().as_str(), "y" | "yes"),
        "cancelled; nothing was written"
    );
    Ok(())
}

/// A progress bar in the style that all commands share.
fn bar(len: u64, label: &str) -> ProgressBar {
    let style = ProgressStyle::with_template("{msg:11} [{bar:30}] {percent}%")
        .unwrap()
        .progress_chars("=> ");
    ProgressBar::new(len).with_style(style).with_message(label.to_string())
}

/// Save a file, but never over an existing one.
fn save_new(path: &Path, data: &[u8]) -> Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("cannot create {}", path.display()))?;
    f.write_all(data)
        .and_then(|_| f.sync_all())
        .with_context(|| format!("cannot write {}", path.display()))
}

/// Save an automatic backup in `~/jl-tweaker-backups`, with a name made from
/// the time and the module's name.
fn save_backup(data: &[u8]) -> Result<PathBuf> {
    let home =
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let dir =
        PathBuf::from(home.context(
            "cannot find your home folder; use jl-tweaker backup FILE",
        )?)
        .join("jl-tweaker-backups");
    fs::create_dir_all(&dir)
        .with_context(|| format!("cannot create {}", dir.display()))?;
    let name = Firmware::parse(data)
        .map(|i| i.name())
        .unwrap_or_else(|_| "unknown".into());
    let name: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() || ".-_".contains(c) { c } else { '-' })
        .collect();
    let stamp = timestamp();
    for i in 0..100 {
        let extra = if i == 0 { String::new() } else { format!("_{i}") };
        let path = dir.join(format!("{stamp}_{name}{extra}.bin"));
        if !path.exists() {
            save_new(&path, data)?;
            return Ok(path);
        }
    }
    bail!("too many backups with the same time in {}", dir.display())
}

/// The current UTC time, for the names of backups.
fn timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_time(secs)
}

/// Seconds since 1970 as `YYYYMMDD-HHMMSS`.
fn format_time(secs: u64) -> String {
    // Days to civil date (Howard Hinnant's algorithm).
    let (days, s) = (secs / 86400 + 719_468, secs % 86400);
    let (era, doe) = (days / 146_097, days % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) =
        (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + (m <= 2) as u64;
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", s / 3600, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod tests {
    /// Checked against known dates, one of them in a leap year.
    #[test]
    fn time() {
        assert_eq!(super::format_time(1_798_561_332), "20261229-162212");
        assert_eq!(super::format_time(951_782_400), "20000229-000000");
    }
}
