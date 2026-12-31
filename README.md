# jl-tweaker

A small USB tool that reads, backs up, renames and changes the chimes and
settings of JieLi Bluetooth modules.

| Chips | Support |
|---|---|
| AC696N family, such as AC6969A (marked `69A2`) and AC6965A (marked `65A4`) | Full |
| AC695N family, such as AC6955F (marked `55F4`) | Read-only: `info`, `backup`, `chimes list`, `chimes export`, `settings show` |
| AC692N family, such as AC6925C (marked `25C4`) | All but changing settings. Its chimes are MP3 |
| AC690N family, such as AC6905C (marked `5C4`) | All but changing settings. Its chimes are MP3 |

```
Computer --USB--> Pico --D+/D- and switched 5V--> USB-A socket or 2 pin headers --> module
```

| Folder | Contents |
|---|---|
| `firmware/` | Pico firmware in C, plus `jl-tweaker-firmware.uf2`, ready to copy |
| `cli/` | The `jl-tweaker` command-line program in Rust |
| `hardware/` | KiCad 7 schematic and circuit board, PDFs, parts list and order files |

**Status:** on a breadboard, reading works with a real AC6969A, AC6965A, AC6925C
and AC6905C. Renaming and changing chimes work with all of them except the
AC6965A, where they are only tested against a simulated module. Changing settings
is still being tested. The circuit board has not been built yet, so its power switch and
protection chip are untested.

## 1. Put the firmware on the Pico

Hold BOOTSEL while plugging in the Pico, then copy `jl-tweaker-firmware.uf2` onto
the `RPI-RP2` drive. The same file works on a Pico and a Pico W.

Later updates: `jl-tweaker update-mode` does the BOOTSEL step for you.

## 2. Install the CLI

```
cargo install --path cli
```

On Debian or Ubuntu, serial ports need this once, then log out and in again:

```
sudo usermod -aG dialout $USER
```

## 3. Breadboard version

You can test the idea before building the board. Disconnect the speaker and any
other power supply.

| Pico | Connect to |
|---|---|
| VBUS (pin 40) | module 5V, **by hand, when asked** |
| GP2 (pin 4) | module D+ |
| GP3 (pin 5) | module D- |
| GP4 (pin 6) | 1k resistor, then module D+ |
| GND (pin 38) | module GND |

Also add a 15k resistor from D+ to GND and another from D- to GND. Do not
connect a separate USB cable to the module: the Pico now does that job.

Run `jl-tweaker info` and plug the 5V wire into VBUS when it says it is waiting.
Unplug it again before every new command, because the module has to start from
power-off.
The full circuit does this by itself.

## 4. Circuit board

74 x 59 mm, two layers. To order it, upload `hardware/jl-tweaker-gerbers.zip` to a
board manufacturer: 2 layers, 1.6 mm thick, everything else standard. Order the
smallest quantity first. The parts are in `hardware/parts-list.csv`.

Before ordering, print `hardware/jl-tweaker-board.pdf` at 100% and hold your parts
against it.

Solder in this order:

1. U2 and U3, the two small surface-mount chips. The triangle on the board marks
   pin 1.
2. Resistors, then C2.
3. The two sockets for the Pico. Plug the Pico into them first, so they stay
   straight.
4. LEDs (short lead in the square pad), C1 and C3 (long lead at the `+`).
5. The headers J1 and J2, then the USB-A socket J3. It snaps into the board and
   its front sticks out about 2.4 mm over the edge.

Before plugging in the Pico, check with a multimeter that J1's 5V pin and pin 40
of the Pico socket are not shorted to GND.

Then plug in the Pico with its USB connector at the board's edge, with nothing on
J1, J2 or J3, and run `jl-tweaker info`. It should wait for a module. Measure
J1 before connecting one: it should show about 5 V, and it may switch off
briefly between tries.

### Chip pins

If the module has no USB socket, connect to the chip's own pins. Count them
counter-clockwise from the dot.

| Marking | Chip | D- | D+ | 5V | GND |
|---|---|---|---|---|---|
| `69A2` | AC6969A | 11 | 12 | 2 | 8 |
| `65A4` | AC6965A | 3 | 4 | 17 | 20 |
| `55F4` | AC6955F | 1 | 2 | 18 | 22 |
| `25C4` | AC6925C | 3 | 4 | 16 | 22 |
| `5C4` | AC6905C | 3 | 4 | 14 | 15 |

The letter before the last digit matters: AC6925A and AC6925B have D- on pin 4,
D+ on pin 5 and VBAT on pin 18.

### Modules that start as a USB disk

Some modules start their own firmware and show up as a USB disk (`UDISK`) before
the tool can stop them. The tool then asks them to restart in flash mode, which
takes a few seconds more. This needs firmware 0.5 or newer; 0.6 also finds these
modules without reconnecting the 5V.

## Commands

```
jl-tweaker info                          show the chip and the current name
jl-tweaker info --verbose                also show each step of entering flash mode
jl-tweaker backup [FILE]                 save the whole flash
jl-tweaker rename "SABA Freiburg 100"    back up, rename, check
jl-tweaker restore FILE                  write a backup back
jl-tweaker inspect FILE                  show the name inside a backup (no tool needed)
jl-tweaker patch FILE "New name" -o OUT  rename a backup file (no tool needed)
jl-tweaker ports                         list connected tools
jl-tweaker update-mode                   restart the Pico as a USB drive
```

`rename` and `restore` ask before writing; `--yes` skips the question. Names can
be up to 31 bytes, or 29 on AC692N (accented letters take 2). Automatic backups go to
`~/jl-tweaker-backups`. They can contain the module's Bluetooth address and
pairing data, so keep them private.

## Chimes

```
jl-tweaker chimes list                        show the chimes and the space left
jl-tweaker chimes export my-chimes            save them as WAV files
jl-tweaker chimes set connect=chime.wav       replace one chime
jl-tweaker chimes set connect=a.wav disconnect=b.wav   replace several at once
jl-tweaker chimes convert a.wav a.wtg --preview p.wav   convert only, and hear the result
jl-tweaker chimes patch BACKUP connect=a.wav -o OUT     change a backup file
```

`list` and `export` also work on a backup with `--file BACKUP`. `convert`,
`patch` and `--file` don't need the tool.

- **Input:** WAV, any sample rate, mono or stereo. For other formats, convert
  first: `ffmpeg -i chime.mp3 -c:a pcm_s16le chime.wav`.
- **Conversion:** to 8 kHz mono, with silence trimmed from both ends, the volume
  evened out, 0.1 s of silence before and 0.05 s after. `--raw` skips all but the
  first step.
- **Quality:** like a phone call. Speech, beeps and chimes work well; music
  sounds muffled.
- **Space:** about 16 seconds for all chimes together. To make one longer,
  replace another with a shorter one in the same `set` command.
- **MP3 chimes on AC696N:** some modules, such as our AC6965A, also have MP3 files
  among their chimes. `list` leaves those out, and they can't be changed yet.
- **Undo:** `restore` with the automatic backup, or `set` with the `.wtg` files
  saved by `export`, which are exact copies.

The module's own format, WTG, is G.729 with another bit order, so ordinary G.729
players garble it. See `cli/src/wtg.rs`.

### Chime names

The names are the same for every module. `chimes list` shows which ones yours has.

| Name | Plays when | JieLi's names |
|---|---|---|
| `connect` | phone connected | `bt_conn`, `connect` |
| `disconnect` | phone disconnected | `bt_dconn`, `disconnect` |
| `power-on` | switched on | `power_on`, `poweron` |
| `power-off` | switched off | `power_off`, `poweroff` |
| `low-battery` | battery low | `low_power` |
| `ring` | incoming call | `ring` |
| `max-volume` | volume at maximum | `vol_max` |
| `bluetooth`, `music`, `sd-card`, `usb-drive`, `computer`, `radio`, `line-in`, `optical`, `record`, `clock` | entering that mode | `bt`, `music`, `sd`, `udisk`, `pc`, `fm` or `radio`, `linein`, `spdif`, `record`, `rtc` |
| `pair-connect`, `pair-disconnect` | second speaker of a pair | `tws_conn`, `tws_dconn` |

"Plays when" comes from JieLi's names and code, and a manufacturer can use a chime
for something else. JieLi's own names are accepted too. Other chimes keep the name
they have in the module.

### AC692N and AC690N chips

The commands are the same, with these differences:

- **Format:** MP3, 16 kHz mono at 24 kbit/s, so the quality is better. `export`
  saves `.mp3` files, and `set` takes them back as exact copies.
- **Space:** for all chimes together, about 10 seconds on our AC6925C, but only
  about 1.5 seconds on our AC6905C.

## Settings

They can be changed on AC696N chips, such as the `69A2` and the `65A4`. On AC692N
and AC690N chips they are other settings, and can only be read (see below).

```
jl-tweaker settings show
jl-tweaker settings set --chime-volume 15
jl-tweaker settings set --auto-off 10
jl-tweaker settings patch BACKUP --auto-off 10 -o OUT     change a backup file
```

- **Chime volume:** how loud the module's own chimes are, from 1 to its maximum
  (usually 31). It made no difference on our AC6969A. To make a chime quieter
  there, lower the volume of the WAV file and use `--raw`.
- **Switch-off time:** minutes without a connection before the module switches
  itself off, from 1 to 255.

0 is refused because JieLi's code does not treat it as "off": the chimes would
play at full volume, and the module could switch off at once. These are standard
JieLi settings, but a manufacturer can build firmware that ignores them.

### AC692N and AC690N chips

`settings show` works on these chips too, but shows other values:

- **Transmit power:** of Bluetooth. A higher value should reach further.
- **Call speaker and call microphone:** their levels in phone calls.

The names come from JieLi's configuration tool. We have not changed the values to
see what they do. In JieLi's code for AC690N chips, the chime volume and the
switch-off time are part of the program, so the tool can't show or change them.

## What it checks before writing

- The chip belongs to a family that has been tested, and its key matches the
  firmware.
- Every checksum in the firmware is right and the name record has the expected
  format. Otherwise it refuses to rename.
- The new image differs from the old one only in what you asked to change and
  its checksums.
- `restore` refuses a backup with another Bluetooth address unless you use
  `--force`. If the backup has no address (made before the module first started),
  the module keeps its current one.

Only the 4 KB blocks that change are written. Each one is read back, with up to
three tries, and at the end the whole flash is compared. The command that burns
the chip key is permanent, so it is not included.

## Connecting the module

There are two ways. Use only one at a time.

- **J3, a USB-A socket**, for modules whose USB connector is wired to the chip.
  Connect a normal USB cable from J3 to the module. It carries everything: 5V,
  GND, D+ and D-.
- **J1 and J2, two pin headers**, for modules without a USB connector, or whose
  connector is only for charging.

### USB socket

- Use a data cable, no longer than 1 m. A charge-only cable has no D+ and D-.
- If the module doesn't answer, its USB connector may not be wired to the chip.
  With everything unplugged, measure from the connector's D+ and D- to the chip's
  pins ([Chip pins](#chip-pins)), or use the headers.
- Remove the module's battery, if it has one. The tool restarts the chip by
  switching its 5V off, and a battery keeps it running.
- J3 is only for modules. Never connect it to a computer or a charger: both sides
  would supply 5V.
- J1, J2 and J3 share the same wires, so never connect two modules at once.

### Pin headers

| Header | Pin 1 (square) | Pin 2 |
|---|---|---|
| J1, power | 5V (switched, limited to about 250 mA in total with J3) | GND |
| J2, data | D+ | D- |

J2 has no GND, so with the headers the module always needs both.

Both headers have two pins, so check the labels before you connect a module:

- **J1 backwards** reverses the module's power and can destroy it.
- **The data cable on J1** puts 5V on a data line and can also destroy it.
- **J2 backwards** only swaps D+ and D-. The module won't answer, but nothing
  breaks.

Mark the 5V wire, for example by using red only for that one.

## LEDs

The Pico's own LED blinks three times when the firmware starts. Then:

| Pico LED | Board LEDs (GP7 / GP8) | Meaning |
|---|---|---|
| Fast blinking | both on | waiting for the module |
| Steady | green | connected, in flash mode |
| Slow blinking | red | the last attempt failed |
| Off | off | idle |

## Building the firmware

See [firmware/README.md](firmware/README.md).

## Testing without hardware

`firmware/sim/sim.c` runs the firmware's protocol code with a simulated chip on
a virtual serial port (Linux). It changes the file you give it, so use a copy:

```
cc -o sim firmware/sim/sim.c firmware/src/bridge.c
./sim copy-of-backup.bin             # prints a port such as /dev/pts/3
jl-tweaker --port /dev/pts/3 info
```

## Credits

The chip protocol and flash-mode key come from kagaimiq's
[jl-uboot-tool](https://github.com/kagaimiq/jl-uboot-tool) (MIT). The firmware
image format comes from kaustuv90's
[JieLi-AC696N-Custom-Firmware](https://github.com/kaustuv90/JieLi-AC696N-Custom-Firmware).
The files in `cli/loader` are JieLi's own loaders, taken from jl-uboot-tool.
G.729 encoding and decoding use the [g729-sys](https://crates.io/crates/g729-sys)
crate (MIT), and MP3 encoding uses LAME (LGPL) through
[mp3lame-encoder](https://crates.io/crates/mp3lame-encoder). The AC692N firmware
format comes from kagaimiq's [jl-misctools](https://github.com/kagaimiq/jl-misctools).
