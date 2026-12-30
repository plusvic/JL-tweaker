# Building the jl-tweaker firmware

`jl-tweaker-firmware.uf2` in this folder is ready to use. Build it yourself only
if you change the code. These steps are for Debian or Ubuntu.

## 1. Install the tools (once)

```bash
sudo apt install git cmake build-essential python3 \
  gcc-arm-none-eabi libnewlib-arm-none-eabi libstdc++-arm-none-eabi-newlib
```

## 2. Download the two libraries (once)

```bash
mkdir -p ~/pico && cd ~/pico
git clone https://github.com/raspberrypi/pico-sdk
git -C pico-sdk submodule update --init lib/tinyusb lib/cyw43-driver
git clone https://github.com/sekigon-gonnoc/Pico-PIO-USB
```

Versions known to build:

| Component | Version |
|---|---|
| Pico SDK | 2.3.1 |
| Pico-PIO-USB | commit `619cbf2` |
| Arm GCC | 13.2 |

If a newer Pico-PIO-USB causes errors, go back to the known version:

```bash
git -C ~/pico/Pico-PIO-USB checkout 619cbf2
```

## 3. Build

Run this from the `jl-tweaker` folder, the one above this:

```bash
export PICO_SDK_PATH=~/pico/pico-sdk
export PICO_PIO_USB_PATH=~/pico/Pico-PIO-USB

cmake -B build firmware
cmake --build build -j
```

The result is `build/jl-tweaker-firmware.uf2`. The first build takes longer and
needs internet access, because the SDK also downloads and builds `picotool`.
After changing the code, repeat only the last command. Warnings about BTstack and
lwIP are harmless: they are not used.

The same file works on a Pico and a Pico W, so leave the board setting alone.

## 4. Load it onto the Pico

- First time: hold BOOTSEL while plugging in the Pico.
- Later: run `jl-tweaker update-mode`, which does the same without the button.

Then copy the `.uf2` file onto the `RPI-RP2` drive. The Pico restarts by itself.

## LED signals

| Pico's own LED | GP7 / GP8 (optional) | Meaning |
|---|---|---|
| Three blinks after plugging in | off | The firmware is running |
| Off | off | Idle |
| Fast blinking | both on | Waiting for the module: connect its 5V now |
| Steady | GP7 (green) | The chip is in flash mode |
| Slow blinking | GP8 (red) | The last attempt failed; stays until the next one |

## If it fails

| Problem | Likely cause |
|---|---|
| `pico_sdk_import.cmake` not found | `PICO_SDK_PATH` is not set in this terminal |
| `tinyusb_pico_pio_usb` not found, or `pio_usb.h` missing | `PICO_PIO_USB_PATH` is wrong |
| TinyUSB or CYW43 warnings, or `tusb.h` or `cyw43_arch.h` missing | The submodule step was skipped or is incomplete |

After fixing a path, delete the `build` folder before trying again, because CMake
remembers the old settings.

## Source files

| File | Contents |
|---|---|
| `src/main.c` | Pins, module power, flash-mode key, USB host, LEDs |
| `src/bridge.c` | Serial protocol and USB disk commands (no Pico-specific code) |
| `src/usb_descriptors.c` | How the tool introduces itself to the computer |
| `src/tusb_config.h` | TinyUSB settings |
| `sim/sim.c` | Simulated module for testing on a PC |

The pin numbers are at the top of `src/main.c`. D- must stay on the pin right
after D+.
