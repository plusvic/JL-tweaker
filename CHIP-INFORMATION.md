# What we know about the chips

Findings from working with real JieLi modules, as of 31 December 2026.
Each statement says how sure it is:

- **Measured:** seen on the real module, or decoded from its backup.
- **Documented:** from a datasheet or another project (see Sources).
- **Assumed:** likely, but not checked.

## Summary

| | `69A2` | `65A4` | `25C4` | `5C4` |
|---|---|---|---|---|
| Chip | AC6969A | AC6965A | AC6925C | AC6905C (family confirmed, model from the marking) |
| Family | AC696N (BR25) | AC696N (BR25) | AC692N (BR21) | AC690N (BR17) |
| Flash | 256 KB | 512 KB | 512 KB | 512 KB |
| Chip key | `0x0218` | `0x077a` | `0x2606` | `0x3496` |
| Original name | BT5.3-Audio | HW-BT | XY-BT | LQSC_BT |
| Way into flash mode | direct | through its own firmware | direct | direct |
| Reading | works | works | works | works |
| Renaming | works | only simulated | works | works |
| Replacing chimes | works | only simulated | works | works |
| Chime format | WTG | WTG and MP3 | MP3 | MP3 |
| Volume, switch-off time | can be changed | can be changed | not found | not found |
| Transmit power, call levels | not looked for | not looked for | 8, 20, 20 (read only) | 7, 20, 20 (read only) |

Everything in this table is measured, except these points:

- **"Can be changed"** means that the number can be written, not that the module obeys
  it. See the notes on the `69A2`. On the `65A4` it is only simulated.

The last digit of the marking is the flash size in megabits (documented): 2 is 256 KB
and 4 is 512 KB. This matches the four sizes we read.

## Pins

| Marking | D- | D+ | 5V | GND |
|---|---|---|---|---|
| `69A2` | 11 | 12 | 2 | 8 |
| `65A4` | 3 | 4 | 17 | 20 |
| `25C4` | 3 | 4 | 16 | 22 |
| `5C4` | 3 | 4 | 14 | 15 |

The pins come from the datasheets, and all four modules answered with these
connections. The 5V pin is called VBAT, except on the `5C4`, where it is LDO_IN.

## How a chip enters flash mode

1. The chip gets power.
2. The tool sends the number `0x16EF` again and again: D+ is the clock and D- the
   data.
3. The chip answers by holding D+ and D- low for a moment.
4. The chip pulls D+ up, which makes it appear on USB.
5. For a short time it measures the 1 ms USB frames to set its own clock. Other
   USB traffic in that moment can spoil this.
6. It then behaves as a USB disk called `UBOOT1.00` that takes special commands.

The chip listens for the signal only for a moment after it gets power. If it
misses the signal, it starts the module's own firmware, and the next chance is the
next power-on.

## Behaviour of each chip

### `69A2` (AC6969A)

- **Enters flash mode directly.** Measured in one logged run: the answer came about
  10 ms after power-on, D+ was low for about 2.1 ms, and the chip pulled D+ up
  within a millisecond.
- **Sometimes it stops replying over USB after a correct answer.** In that same run,
  the first try failed like this, and it worked after reconnecting the 5V. We don't
  know the cause.
- If it misses the signal, it does **not** appear as a USB disk, so there is no
  second way in: the 5V has to be reconnected.
- **Renaming and replacing chimes work** on the real module.
- **It seems to ignore its volume settings.** Setting 524 has the maximum volume, the
  start-up volume and the chime volume: 31, 25 and 25. Changing the chime volume from
  25 to 5, or the start-up volume, made no difference that could be heard. The phone's
  volume doesn't change the chimes either. We don't know why: the volumes could be fixed
  in the program, or the module could remember its own.

### `65A4` (AC6965A)

- **It reacts to the signal, but doesn't enter flash mode.** D+ goes low about 10 ms
  after power-on and stays low for 10.4 to 10.7 ms, five times longer than on the
  `69A2`. Then the chip doesn't pull D+ up, and its own firmware starts. This happened
  at every logged power-on with the signal.
- **It is a real reaction.** Without the signal (`info --verbose --no-signal`), D+
  never went low, in two power-ons.
- Waiting silently for 0.3 s after the low, or sending the signal again, made no
  difference. We don't know why the chip stops there.
- **There is a second way in.** Its own firmware appears as a USB disk called
  `UDISK`. Command `FC 0A` makes it restart in flash mode as `UBOOT1.00`. After that,
  everything works as usual.

What its own firmware does on USB (measured):

| Step | Time |
|---|---|
| First appears on USB | about 0.38 s after power-on, or 1.4 s after D+ and D- become quiet |
| Leaves USB again | when the tool tries to connect to it for the first time |
| Comes back | after D+ and D- are held low for 1 s, and then up to about 4 s more |
| After `FC 0A` | on USB for 7 ms, off for 65 ms, then on again in flash mode |

### `25C4` (AC6925C)

- **Enters flash mode directly**, with the same signal. Its timing has not been
  measured.
- With early versions of our firmware it often answered but didn't appear on USB.
  Detecting the module's power before sending the signal helped.
- **Renaming and replacing chimes work** on the real module.

### `5C4` (AC6905C)

- **Enters flash mode directly.** Measured in one logged run: D+ went low about 21 ms
  after power-on, twice as late as on the others, for only about 0.5 ms. The chip then
  pulled D+ up at once.
- **On USB it appeared for 8.5 ms, left for 50 ms and came back in flash mode**, much
  like the `65A4` after `FC 0A`.
- Reading is reliable: two backups made one after the other were identical.
- **It keeps a second copy of its name.** At its first start, it copied `bt_cfg.bin` to its
  BTIF area, at `0x6f020`, without encryption. Our first rename wrote only the original,
  and the module kept its old name, so it uses the copy. Version 0.15.2 changes both.
  None of the other three modules has such a copy.
- **Renaming and replacing chimes work.** With both copies changed, a phone shows the
  new name, and new chimes work on the real module.

### AC695N family (BR23), not tested

- We have no module of this family. The program includes the flash program for it, and
  assumes that its contents are organised like the AC696N ones.
- Writing stays blocked until a real backup has been checked.

## How the flash is organised

JieLi has used two formats:

- **SYDFS**, the older one: BR17, BR20 and BR21 chips. The name comes from kagaimiq's
  notes, which also call it SDFILE. In our code it is `cli/src/sydfs.rs`.
- **JLFS**, the newer one: BR22, BR23, BR25 and most later chips. This is the name that
  JieLi's own SDK uses. In our code it is `cli/src/jlfs.rs`.

The family says how to talk to a chip, and the format says how to read what is in its
flash. In both formats, every file and list has a CRC16, and most of the firmware is
XORed with a keystream made from the chip key.

| | `69A2` | `65A4` | `25C4` | `5C4` |
|---|---|---|---|---|
| Format | JLFS | JLFS | SYDFS | SYDFS |
| First header | `0x1000` | `0x1000` | `0`, scrambled with a fixed key | the same as `25C4` |
| Settings file | `cfg_tool.bin`, **after** the program and the chimes | `cfg_tool.bin`, **inside** the program area | `bt_cfg.bin`, inside `user.app` | the same as `25C4` |
| Longest name | 31 bytes | 31 bytes | 29 bytes | 31 bytes |
| Checksums to update for a new name | 3 | 5 | 10 | 8, or 9 with the copy of the name |

- **`5C4` and `25C4` are almost the same,** because both are SYDFS. There are two differences. On the `5C4` the
  name has no checksum of its own. And the checksum of its second file list is the one
  that the list had while it was still empty, so it must not be updated.
- **Program header on the `65A4`:** a rename also changes the header at `0x1000`. If
  that write is interrupted, the module's firmware may not start. The second way in
  needs that firmware. A chip that can't start should go into flash mode by itself
  (documented), but we haven't seen this module do it.
- **Bluetooth address:** AC696N modules keep it in an area called BTIF. Backups can
  contain it, together with pairing data, so keep them private.

### Settings on the `25C4` and `5C4`

`bt_cfg.bin` has three values after the names, the PIN and the Bluetooth address:

| | `25C4` | `5C4` | Name in JieLi's configuration tool |
|---|---|---|---|
| Transmit power | 8 | 7 | `RF POWER` |
| Speaker level in calls | 20 | 20 | `dac_analog_gain` |
| Microphone level in calls | 20 | 20 | `mic_analog_gain` |

- The values are measured. Their meaning is assumed: the tool lists these names in the
  same order, and the example files that come with it have the same two 20s. Changing
  them has not been tried.
- **There is no chime volume or switch-off time.** In JieLi's AC690N code they are
  constants in the program, `NOTICE_VOL_VALUE` and `AUTO_SHUT_DOWN_TIME`. Changing them
  would mean editing the program of each module (documented). For the `25C4` this is
  assumed.

### Chimes

| | `69A2` | `65A4` | `25C4` | `5C4` |
|---|---|---|---|---|
| Can be changed | connect, disconnect, low-battery, power-on, ring | connect, disconnect, low-battery, power-off, computer | music, computer, connect, disconnect, ring | connect, disconnect |
| Format | WTG | WTG | MP3 | MP3 |
| Space for those | 16.0 s | 11.1 s | 10.8 s | 1.5 s |
| Can't be changed yet | | bluetooth, music, line-in (MP3) | | |

WTG is G.729, a telephone codec at 8 kHz, with another bit order. That is why these
chimes sound like a phone call.

## Lessons for the tool

- **D+ high doesn't prove that there is power.** It also stays high when its wire is
  loose.
- **Connecting the 5V by hand is the weakest point.** The contact can bounce for
  several milliseconds, and one drop of about 3 ms came 178 ms after connecting. A
  short drop looks like an answer. The difference is that a chip that enters flash
  mode then pulls D+ up by itself.
- **After the signal is missed, stop sending it.** It keeps the module's own firmware
  from appearing on USB.
- **While the Pico's USB code owns the D+ and D- pins, they read inverted.** Read the
  pin directly instead.
- **The tool must be ready before it asks for the 5V.** An early version spent the first
  second on a power-off that does nothing on a breadboard, and missed the signal.

## Open questions

1. Why does the `65A4` stop after reacting to the signal?
2. Why does the `69A2` sometimes stop replying after a correct answer?
3. Does a real `65A4` start normally after a rename?
4. Does the `65A4` enter flash mode by itself when its firmware can't start?
5. Is the flash of an AC695N chip organised like the AC696N one? We have none to check.
6. Do replaced chimes play correctly on the `65A4`?
7. Does the circuit board, which switches the 5V by itself, remove the problems with
   the 5V contact? It has not been built yet.

## Sources

- Our own measurements with `jl-tweaker info --verbose` and firmware 0.8 to 0.11.
- The backups of the `69A2`, `65A4`, `25C4` and `5C4` modules.
- [JieLi AC6965A datasheet](https://unagidojyou.com/document/2023/03/AC6965A.pdf), for
  the `65A4` pins.
- [JieLi's AC690N development kit](https://github.com/christian-kramer/JieLi-AC690X-Familiarization),
  for the settings of the `25C4` and `5C4`.
- [kagaimiq's chip notes](https://github.com/kagaimiq/jielie), for the markings and the
  `5C4` pins.
- [kagaimiq's notes on the flash-mode signal](https://kagaimiq.github.io/jielie/isp/usb/usb-key.html)
  and [jl-uboot-tool](https://github.com/kagaimiq/jl-uboot-tool), for the protocol and
  the flash programs.
- [hlyflash](https://github.com/osteotek/hlyflash), for command `FC 0A`.
