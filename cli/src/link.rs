//! The serial connection to the tool, which is the Pico with our firmware.
//!
//! The program sends a request and waits for its reply. The Pico does what
//! needs exact timing, such as switching the module on and putting it in flash
//! mode, and passes everything else on to the chip. The format of the messages
//! is described in `firmware/src/bridge.c`.

use crate::image::crc16;
use anyhow::{bail, ensure, Context, Result};
use serialport::{SerialPort, SerialPortType};
use std::io::{ErrorKind, Read, Write};
use std::time::{Duration, Instant};

/// How the Pico introduces itself over USB.
const PRODUCT: &str = "jl-tweaker";
/// Version of the protocol. Must match `PROTO_VERSION` in the firmware.
const PROTOCOL: u8 = 1;

// Request numbers. Must match the `CMD_` ones in the firmware.
const HELLO: u8 = 1;
const POWER: u8 = 2;
const ENTER: u8 = 3;
const SCSI: u8 = 4;
const STATUS: u8 = 5;
const BOOTSEL: u8 = 6;
const SWITCH: u8 = 7;
const LOG: u8 = 8;

/// Data that goes with a command to the chip.
pub enum Data<'a> {
    /// Receive this many bytes from the chip.
    In(usize),
    /// Send these bytes to the chip.
    Out(&'a [u8]),
}

/// An open connection to the tool.
pub struct Link {
    port: Box<dyn SerialPort>,
    /// Number of the last request. The reply repeats it, so that a late reply
    /// is not taken for the answer to another request.
    seq: u8,
    /// Version of the firmware on the Pico.
    pub firmware: String,
    /// Name of the serial port.
    pub path: String,
}

/// What the tool says about the module.
#[derive(Debug)]
pub struct Status {
    /// The module is switched on.
    pub power: bool,
    /// The module draws too much current.
    pub fault: bool,
    /// The module is in flash mode.
    pub ready: bool,
}

/// Serial ports that look like the tool. They have not been opened yet, so
/// some may turn out to be something else.
pub fn find() -> Result<Vec<String>> {
    let ports = serialport::available_ports()
        .context("cannot list the serial ports")?;
    Ok(ports
        .into_iter()
        .filter(|p| match &p.port_type {
            SerialPortType::UsbPort(u) => {
                u.product
                    .as_deref()
                    .is_some_and(|s| s.replace('_', " ").contains(PRODUCT))
                    || (u.vid == 0x2E8A && u.pid == 0x000A)
            }
            _ => false,
        })
        // macOS lists each port twice; the cu. one is the right one to open.
        .filter(|p| !p.port_name.starts_with("/dev/tty."))
        .map(|p| p.port_name)
        .collect())
}

impl Link {
    /// Connect to the tool, on the given port or on the only one that has it.
    pub fn open(path: Option<&str>) -> Result<Link> {
        if let Some(p) = path {
            return Self::open_port(p);
        }
        let found = find()?;
        let mut good = Vec::new();
        let mut last = None;
        for p in &found {
            match Self::open_port(p) {
                Ok(l) => good.push(l),
                Err(e) => last = Some(e),
            }
        }
        match (good.len(), last) {
            (1, _) => Ok(good.remove(0)),
            (0, Some(e)) => Err(e),
            (0, None) => bail!(
                "tool not found. Plug it in, or choose its port with --port"
            ),
            _ => {
                bail!("more than one tool is connected; choose one with --port")
            }
        }
    }

    /// Open one port and check that the tool answers on it.
    fn open_port(path: &str) -> Result<Link> {
        let port = serialport::new(path, 115_200)
            .timeout(Duration::from_millis(50))
            .open();
        let mut port = match port {
            Ok(p) => p,
            Err(e)
                if e.kind()
                    == serialport::ErrorKind::Io(
                        ErrorKind::PermissionDenied,
                    ) =>
            {
                bail!(
                    "no permission to use {path}. On Debian or Ubuntu run\n  \
                    sudo usermod -aG dialout $USER\nthen log out and in again"
                )
            }
            Err(e) => {
                return Err(e).with_context(|| format!("cannot open {path}"))
            }
        };
        // The firmware watches this line.
        let _ = port.write_data_terminal_ready(true);
        let mut link =
            Link { port, seq: 0, firmware: String::new(), path: path.into() };
        for _ in 0..4 {
            if let Ok(r) = link.request(HELLO, &[], Duration::from_millis(400))
            {
                ensure!(
                    r.len() == 9 && &r[..6] == b"JLTWKR",
                    "{path} is not a jl-tweaker tool"
                );
                ensure!(
                    r[6] == PROTOCOL,
                    "the Pico firmware and this program don't match; update \
                    both"
                );
                link.firmware = format!("{}.{}", r[7], r[8]);
                return Ok(link);
            }
        }
        bail!(
            "{path} does not answer like a jl-tweaker tool. Is the jl-tweaker \
            firmware on the Pico?"
        )
    }

    /// Send one request and wait for its reply. If the tool reports a problem,
    /// this turns it into an error message for the user.
    fn request(
        &mut self,
        cmd: u8,
        payload: &[u8],
        timeout: Duration,
    ) -> Result<Vec<u8>> {
        self.seq = self.seq.wrapping_add(1);
        let mut f = vec![b'J', b'P', self.seq, cmd];
        f.extend((payload.len() as u16).to_le_bytes());
        f.extend(payload);
        let crc = crc16(&f[2..]);
        f.extend(crc.to_le_bytes());
        self.port.write_all(&f).context("lost the connection to the tool")?;

        let end = Instant::now() + timeout;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 2048];
        loop {
            // Drop anything before a reply to this very request.
            while buf.len() >= 6 {
                let len = u16::from_le_bytes([buf[4], buf[5]]) as usize;
                if &buf[..2] != b"PJ" || len > 4096 {
                    buf.remove(0);
                    continue;
                }
                if buf.len() < len + 8 {
                    break;
                }
                let crc = u16::from_le_bytes([buf[6 + len], buf[7 + len]]);
                if crc16(&buf[2..6 + len]) != crc {
                    buf.remove(0);
                    continue;
                }
                let frame: Vec<u8> = buf.drain(..len + 8).collect();
                if frame[2] != self.seq {
                    continue;
                }
                return match frame[3] {
                    0 => Ok(frame[6..6 + len].to_vec()),
                    4 if len == 8 => bail!(
                        "{}\n({})",
                        status_text(4),
                        usb_detail(&frame[6..14])
                    ),
                    2 if len == 6 && frame[10] & 1 == 0 => bail!(
                        "the module never got power.\nCheck its 5V and GND \
                        wires, and that D+ is not shorted to GND"
                    ),
                    st @ (2 | 3) if len == 6 => bail!(
                        "{}\n({})",
                        status_text(st),
                        enter_detail(st, &frame[6..12])
                    ),
                    st => bail!("{}", status_text(st)),
                };
            }
            ensure!(Instant::now() < end, "the tool stopped answering");
            match self.port.read(&mut chunk) {
                Ok(0) => bail!("lost the connection to the tool"),
                Ok(n) => buf.extend(&chunk[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) => {}
                Err(e) => {
                    return Err(e).context("lost the connection to the tool")
                }
            }
        }
    }

    /// Switch the module's power on or off.
    pub fn power(&mut self, on: bool) -> Result<()> {
        self.request(POWER, &[on as u8], Duration::from_secs(3)).map(drop)
    }

    /// Restart the module in flash mode, waiting up to `wait_s` seconds for
    /// it. After this, `Chip::connect` can talk to the chip.
    ///
    /// With `silent`, the tool doesn't send the signal for flash mode, to see
    /// what the module does by itself.
    pub fn enter(&mut self, wait_s: u8, silent: bool) -> Result<()> {
        let args = [wait_s, 1];
        let args = if silent { &args[..] } else { &args[..1] };
        self.request(ENTER, args, Duration::from_secs(wait_s as u64 + 25))
            .map(drop)
    }

    /// Take a module that runs its own firmware as a USB disk to flash mode.
    /// It leaves USB for a moment, and the tool connects to it again.
    pub fn switch_to_flash_mode(&mut self) -> Result<()> {
        let mut parts =
            self.firmware.split('.').map(|n| n.parse().unwrap_or(0));
        let version: (u32, u32) =
            (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
        ensure!(
            version >= (0, 5),
            "this module needs a newer firmware on the Pico (0.5, and yours is \
            {}). Run `jl-tweaker update-mode` and copy the new .uf2 file onto \
            the drive that appears",
            self.firmware
        );
        println!(
            "The module started its own firmware. Switching it to flash \
            mode..."
        );
        self.request(SWITCH, &[], Duration::from_secs(45)).map(drop)
    }

    /// What happened while the module was entering flash mode, as text with
    /// one event per line. For finding out why a module is unreliable.
    pub fn event_log(&mut self) -> Result<String> {
        let r = self
            .request(LOG, &[], Duration::from_secs(3))
            .context("the event log needs firmware 0.7 on the Pico")?;
        let mut out = String::new();
        let mut last = 0.0;
        for e in r.as_chunks::<9>().0 {
            let ms = |i: usize| {
                u32::from_le_bytes([e[i], e[i + 1], e[i + 2], e[i + 3]]) as f64
                    / 1000.0
            };
            let (time, value) = (ms(1), ms(5));
            let what = match e[0] {
                1 => "waiting for power".into(),
                2 => "power is on, sending the signal".into(),
                3 => format!("D+ was low for {value:.2} ms"),
                4 => format!("the chip answered: D+ up after {value:.2} ms"),
                6 => "no answer, waiting for a USB disk".into(),
                7 => "the module appeared on USB".into(),
                8 => "connected over USB".into(),
                9 => "switching from USB disk to flash mode".into(),
                10 => "the module lost its power".into(),
                11 => "the module left USB".into(),
                12 => "no reply over USB, trying again".into(),
                n => format!("unknown event {n}"),
            };
            out += &format!("{time:>10.2} ms  +{:<9.2} {what}\n", time - last);
            last = time;
        }
        Ok(out)
    }

    /// Ask the tool about the module.
    pub fn status(&mut self) -> Result<Status> {
        let r = self.request(STATUS, &[], Duration::from_secs(3))?;
        ensure!(r.len() == 3, "unexpected reply from the tool");
        Ok(Status { power: r[0] != 0, fault: r[1] != 0, ready: r[2] != 0 })
    }

    /// Restart the Pico as a USB drive, to update its firmware.
    pub fn bootsel(&mut self) -> Result<()> {
        self.request(BOOTSEL, &[], Duration::from_secs(3)).map(drop)
    }

    /// Pass one command on to the chip. `chip` builds these.
    pub fn scsi(&mut self, cdb: &[u8], data: Data) -> Result<Vec<u8>> {
        let (dir, len, out): (u8, usize, &[u8]) = match data {
            Data::In(n) => (1, n, &[]),
            Data::Out(d) => (2, d.len(), d),
        };
        let mut p = vec![dir, cdb.len() as u8];
        p.extend((len as u16).to_le_bytes());
        p.extend(cdb);
        p.resize(20, 0);
        p.extend(out);
        self.request(SCSI, &p, Duration::from_secs(25))
    }
}

/// Explain which step of a USB command failed.
fn usb_detail(d: &[u8]) -> String {
    let step = match d[0] {
        1 => "sending the command",
        2 => "transferring the data",
        3 => "reading the status",
        4 => "checking the status",
        _ => "unknown step",
    };
    let result = match d[1] {
        0 => "unexpected content",
        1 => "no reply",
        2 => "refused",
        3 => "timeout",
        4 => "disconnected",
        _ => "unknown result",
    };
    let word = |i: usize| u16::from_le_bytes([d[i], d[i + 1]]);
    format!(
        "{step}: {result}; endpoint {:#04x}, packet size {}, {} missed \
        replies, {} bytes moved",
        d[2],
        d[3],
        word(4),
        word(6)
    )
}

/// Explain what the tool saw when the module didn't get into flash mode.
fn enter_detail(st: u8, d: &[u8]) -> String {
    let num = |i: usize| u16::from_le_bytes([d[i], d[i + 1]]) as f32 / 100.0;
    let mut s = if st == 3 {
        let usb = match d[4] {
            f if f & 4 != 0 => "it appeared on USB but could not be opened",
            f if f & 2 != 0 => "it connected to USB but did not reply",
            _ => "it never connected to USB",
        };
        format!(
            "it answered after {:.1} s, for {:.2} ms; {usb}",
            num(0),
            num(2)
        )
    } else {
        "it never answered. D+ was high, so the module has power or the D+ \
        wire is loose"
            .to_string()
    };
    if d[5] > 0 {
        s += &format!(
            "; power dropped {} time{}",
            d[5],
            if d[5] == 1 { "" } else { "s" }
        );
    }
    s
}

/// The error message for each status that the tool can report.
fn status_text(st: u8) -> &'static str {
    match st {
        1 => "the tool rejected the request (firmware too old?)",
        2 => {
            "the module did not answer.\nCheck GND, 5V, D+ and D-, and that \
            the module is a JieLi chip. If you connect 5V by hand, disconnect \
            it first and connect it when asked"
        }
        3 => {
            "the chip entered flash mode but did not appear on USB. Shorten \
            the D+ and D- wires and try again"
        }
        4 => {
            "USB error while talking to the module. Check the wires and try \
            again"
        }
        5 => "the chip rejected a command",
        6 => {
            "too much current: the module's 5V is shorted or something else \
            is drawing power (is the speaker connected?)"
        }
        7 => "cancelled",
        8 => "the module is not in flash mode any more",
        _ => "unknown error from the tool",
    }
}
