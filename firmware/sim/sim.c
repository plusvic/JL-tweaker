// PC stand-in for the tool plus a module: the firmware's own protocol code
// (bridge.c) on a virtual serial port, with a simulated chip behind it.
//
//   cc -Wall -o sim sim.c ../src/bridge.c && ./sim FLASH.bin [fault] [n]
//
// Prints the serial port to use with `jl-tweaker --port`. The simulated flash is
// written back to FLASH.bin, so use a copy. Faults: noack, nopower, nousb, vendor,
// br23 (an AC695N chip), br21 (an AC692N chip), br17 (an AC690N chip), writefail (every write fails after n), flaky (the n-th write fails once),
// udisk (starts as a USB disk, and enters flash mode when asked), udiskstuck (as
// udisk, but never leaves it), stuck (writes are ignored), glitch (every n-th USB transfer fails).
#define _GNU_SOURCE
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <termios.h>
#include <unistd.h>
#include "../src/bridge.h"

static int fd;
static uint8_t flash[0x80000];
static size_t flash_size;
static const char *path, *mode = "";
static int fault_n, writes, erases;
static bool power, ready, loader;
static bool udisk, leaving;     // its own firmware is running; it was asked to stop that
static int ram_bytes;
static uint8_t in_buf[2048], cbw[31];
static int in_len, out_left;
static bool have_csw;
static uint8_t csw[13];
static int bulk_count;

// Whether this USB transfer should fail, in the glitch mode.
static bool glitch(void) { return !strcmp(mode, "glitch") && ++bulk_count % fault_n == 0; }

// The checksum that the real chip checks on what it receives.
static uint16_t crc(const uint8_t *d, int n) {
    uint16_t c = 0;
    while (n--) {
        c ^= (uint16_t)(*d++ << 8);
        for (int i = 0; i < 8; i++) c = (uint16_t)(c & 0x8000 ? c << 1 ^ 0x1021 : c << 1);
    }
    return c;
}

// Read a 32-bit big-endian number, as used in the commands.
static uint32_t be32(const uint8_t *p) { return (uint32_t)p[0] << 24 | p[1] << 16 | p[2] << 8 | p[3]; }

// Whether the simulator was started with this fault.
static bool is(const char *m) { return !strcmp(mode, m); }

// Where the loader must go in the memory of the simulated chip.
static uint32_t ram_start(void) { return is("br21") || is("br17") ? 0x2000 : 0x12000; }

// Write the simulated flash back to its file.
static void save(void) { FILE *f = fopen(path, "wb"); fwrite(flash, 1, flash_size, f); fclose(f); }

// The same functions that main.c has for the real hardware.
void hal_power(bool on) {
    power = on;
    if (!on) { if (ready) fprintf(stderr, "sim: erases %d writes %d\n", erases, writes); ready = loader = false; ram_bytes = 0; save(); }
}
int hal_enter(uint8_t s, bool silent) {
    (void)s; (void)silent;
    hal_power(false); power = true;
    if (is("noack") || is("nopower")) { power = false; return ST_NO_ACK; }
    if (is("nousb")) { power = false; return ST_NO_USB; }
    ready = true; writes = erases = 0;
    udisk = is("udisk") || is("udiskstuck"); leaving = false;
    return ST_OK;
}
int hal_reconnect(void) {
    if (leaving && is("udisk")) udisk = false;
    return ST_OK;
}
void hal_enter_detail(uint8_t out[6]) {
    const uint8_t d[6] = {150, 0, 140, 0, is("nousb") ? 3 : is("nopower") ? 0 : 1, 2};
    memcpy(out, d, 6);
}
int hal_event_log(const log_event_t **events) {
    static const log_event_t e[] = {{1050000, 0, EV_WAITING}, {4200000, 0, EV_POWER}, {4201500, 8200, EV_LOW}, {4212000, 0, EV_MISSED}, {4213000, 0, EV_APPEARED}, {4600000, 0, EV_CONNECTED}};
    *events = e;
    return 6;
}
bool hal_ready(void) { return ready; }
bool hal_fault(void) { return false; }
bool hal_power_is_on(void) { return power; }
void hal_bootsel(void) { exit(0); }
void hal_serial_write(const uint8_t *d, int n) { while (n > 0) { int k = (int)write(fd, d, (size_t)n); if (k <= 0) return; d += k; n -= k; } }

// Do what the chip would do with one command. False means that it refuses.
static bool command(const uint8_t *c, const uint8_t *out, int len) {
    int cmd = c[0] << 8 | c[1];
    uint32_t addr = be32(c + 2);
    int n = c[6] << 8 | c[7];
    memset(in_buf, 0, sizeof in_buf);
    in_len = len;
    in_buf[0] = c[0]; in_buf[1] = c[1];
    if (c[0] == 0x12) {
        memset(in_buf, 0, 8);
        memcpy(in_buf + 8, is("br21") ? "BR21    UBOOT1.00       1.00" : is("br17") ? "BR17    UBOOT1.00       1.00" : is("br23") ? "BR23    UBOOT1.00       1.00" : is("vendor") ? "BR99    UBOOT1.00       1.00" : "BR25    UBOOT1.00       1.00", 28);
        if (udisk) memcpy(in_buf + 16, "UDISK           ", 16);
        return true;
    }
    if (udisk) { leaving = cmd == 0xFC0A; return leaving; }
    switch (cmd) {
    case 0xFB06:
        if (loader || n != len || crc(out, len) != (c[9] | c[10] << 8) || addr != ram_start() + (uint32_t)ram_bytes) return false;
        ram_bytes += len;
        return true;
    case 0xFB08: if (ram_bytes != (is("br21") ? 5460 : is("br17") ? 7400 : 11264) || addr != ram_start() || c[7] != (is("br17") ? 0x11 : 1)) return false; loader = true; return true;
    }
    if (!loader) return false;
    switch (cmd) {
    case 0xFC0A: in_buf[2] = 3; in_buf[4] = flash_size > 0x40000 ? 0x13 : 0x12; in_buf[5] = 0x45; in_buf[6] = 0x85; return true;
    case 0xFC09: { // key 0x0218 (br21: 0x2606, br17: 0x3496), scrambled so that zero bytes would read as 0xA42F
        uint16_t k = (is("br21") ? 0x2606 : is("br17") ? 0x3496 : 0x0218) ^ 0xA42F; in_buf[6] = (uint8_t)(k >> 8); in_buf[7] = (uint8_t)k; return true; }
    case 0xFD05: if (n != len || addr + (uint32_t)n > flash_size) return false; memcpy(in_buf, flash + addr, (size_t)n); return true;
    case 0xFB01: if (addr & 0xFFF || addr >= flash_size) return false; erases++; memset(flash + addr, 0xFF, 0x1000); return true;
    case 0xFB04:
        if (n != len || n > 256 || (addr & 0xFF) + (uint32_t)n > 256 || crc(out, len) != (c[9] | c[10] << 8)) return false;
        writes++;
        if (is("writefail") && writes > fault_n) return false;
        if (is("flaky") && writes == fault_n) return false;
        if (!is("stuck")) for (int i = 0; i < n; i++) flash[addr + (uint32_t)i] &= out[i];
        return true;
    }
    fprintf(stderr, "sim: unexpected command %04x\n", cmd);
    return false;
}

// Prepare the status that follows every command.
static void finish(bool ok) { memcpy(csw, "USBS", 4); memcpy(csw + 4, cbw + 4, 4); memset(csw + 8, 0, 4); csw[12] = !ok; have_csw = true; }

void hal_clear_halt_in(void) {}
void hal_recover(void) { in_len = out_left = 0; have_csw = false; }
void hal_bulk_detail(uint8_t out[7]) { const uint8_t d[7] = {1, 0x01, 64, 9, 0, 0, 0}; memcpy(out, d, 7); }

// The USB side of the chip: take commands and data, and give back answers.
int hal_bulk_out(const uint8_t *d, int n, uint32_t t) {
    (void)t;
    if (glitch()) return BULK_FAILED;
    if (out_left) { bool ok = n == out_left && command(cbw + 15, d, n); in_len = 0; out_left = 0; finish(ok); return n; }
    if (n != 31 || memcmp(d, "USBC", 4)) { fprintf(stderr, "sim: bad CBW\n"); return -1; }
    memcpy(cbw, d, 31);
    int len = d[8] | d[9] << 8;
    if (len && !(d[12] & 0x80)) out_left = len;
    else finish(command(cbw + 15, NULL, len));
    return n;
}
int hal_bulk_in(uint8_t *d, int n, uint32_t t) {
    (void)t;
    if (glitch()) return BULK_FAILED;
    if (in_len) { int k = in_len < n ? in_len : n; memcpy(d, in_buf, (size_t)k); in_len = 0; return k; }
    if (have_csw && n >= 13) { memcpy(d, csw, 13); have_csw = false; return 13; }
    return -1;
}

// Open a virtual serial port and pass everything that arrives to bridge.c.
int main(int argc, char **argv) {
    if (argc < 2) return 1;
    path = argv[1];
    if (argc > 2) mode = argv[2];
    if (argc > 3) fault_n = atoi(argv[3]);
    FILE *f = fopen(path, "rb");
    if (!f) return 1;
    flash_size = fread(flash, 1, sizeof flash, f);
    if (flash_size != 0x40000 && flash_size != 0x80000) return 1;
    fclose(f);
    fd = posix_openpt(O_RDWR | O_NOCTTY); grantpt(fd); unlockpt(fd);
    int keep = open(ptsname(fd), O_RDWR | O_NOCTTY); // keeps the port alive between runs
    struct termios tio; tcgetattr(keep, &tio); cfmakeraw(&tio); tcsetattr(keep, TCSANOW, &tio);
    printf("%s\n", ptsname(fd)); fflush(stdout);
    uint8_t b[4096];
    for (;;) { int n = (int)read(fd, b, sizeof b); if (n <= 0) return 0; for (int i = 0; i < n; i++) bridge_rx(b[i]); }
}
