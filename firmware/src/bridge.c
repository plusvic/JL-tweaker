// The part of the firmware that does not depend on the Pico: the serial
// protocol with the computer, and the USB disk commands for the chip. It
// reaches the hardware only through the hal_ functions in bridge.h, so the
// simulator uses this same file.
#include "bridge.h"
#include <string.h>

// Frame: magic0 magic1 | seq cmd/status len_lo len_hi | payload | crc_lo crc_hi
// The CRC (CCITT, init 0) covers everything between the magic and the CRC.
// Requests start with "JP", replies with "PJ".

// Checksum of the serial messages.
static uint16_t crc16(uint16_t c, const uint8_t *d, int n) {
    while (n--) {
        c ^= (uint16_t)(*d++ << 8);
        for (int i = 0; i < 8; i++) c = (uint16_t)((c & 0x8000) ? (c << 1) ^ 0x1021 : c << 1);
    }
    return c;
}

// ---- USB mass storage, bulk-only transport ---------------------------------

// Write a 32-bit little-endian number.
static void le32(uint8_t *p, uint32_t v) {
    p[0] = (uint8_t)v; p[1] = (uint8_t)(v >> 8); p[2] = (uint8_t)(v >> 16); p[3] = (uint8_t)(v >> 24);
}

uint8_t bot_stage;

// Send one command to the chip, the way that computers talk to a USB disk
// (bulk-only transport): the command, its data, and then a status. dir is 0
// for no data, 1 to receive and 2 to send.
int bot_command(const uint8_t *cdb, int cdb_len, int dir, uint8_t *data, int len, int *actual) {
    static uint32_t tag;
    static uint8_t cbw[32] __attribute__((aligned(4)));
    static uint8_t csw[64] __attribute__((aligned(4)));

    *actual = 0;
    memset(cbw, 0, sizeof cbw);
    memcpy(cbw, "USBC", 4);
    le32(cbw + 4, ++tag);
    le32(cbw + 8, (uint32_t)len);
    cbw[12] = dir == 1 ? 0x80 : 0;
    cbw[14] = (uint8_t)cdb_len;
    memcpy(cbw + 15, cdb, (size_t)cdb_len);
    bot_stage = 1;
    if (hal_bulk_out(cbw, 31, 2000) != 31) return ST_USB_ERROR;

    bot_stage = 2;
    if (dir == 1 && len) {
        int n = hal_bulk_in(data, len, 5000);
        // A stall here means "no data"; the status that follows says why.
        if (n == BULK_STALLED) hal_clear_halt_in();
        else if (n < 0) return ST_USB_ERROR;
        else *actual = n;
    } else if (dir == 2 && len) {
        if (hal_bulk_out(data, len, 5000) != len) return ST_USB_ERROR;
        *actual = len;
    }

    bot_stage = 3;
    int n = hal_bulk_in(csw, 64, 5000);
    if (n == BULK_STALLED) {
        hal_clear_halt_in();
        n = hal_bulk_in(csw, 64, 5000);
    }
    if (n < 0) return ST_USB_ERROR;
    bot_stage = 4;
    if (n != 13 || memcmp(csw, "USBS", 4) || memcmp(csw + 4, cbw + 4, 4)) return ST_USB_ERROR;
    return csw[12] == 0 ? ST_OK : ST_CMD_FAILED;
}

// ---- Serial protocol -------------------------------------------------------

static uint8_t rx[6 + MAX_PAYLOAD + 2] __attribute__((aligned(4)));
static uint8_t tx[6 + MAX_PAYLOAD + 2];
static uint8_t data[MAX_DATA] __attribute__((aligned(4)));
static int rx_len;

// Send a reply to the computer.
static void reply(uint8_t seq, uint8_t status, const uint8_t *p, int n) {
    tx[0] = 'P'; tx[1] = 'J'; tx[2] = seq; tx[3] = status;
    tx[4] = (uint8_t)n; tx[5] = (uint8_t)(n >> 8);
    if (n) memcpy(tx + 6, p, (size_t)n);
    uint16_t c = crc16(0, tx + 2, 4 + n);
    tx[6 + n] = (uint8_t)c; tx[7 + n] = (uint8_t)(c >> 8);
    hal_serial_write(tx, 8 + n);
}

// Carry out one request from the computer.
static void handle(uint8_t seq, uint8_t cmd, const uint8_t *p, int n) {
    switch (cmd) {
    case CMD_HELLO: {
        const uint8_t r[] = {'J', 'L', 'T', 'W', 'K', 'R', PROTO_VERSION, FW_MAJOR, FW_MINOR};
        reply(seq, ST_OK, r, sizeof r);
        return;
    }
    case CMD_POWER:
        if (n != 1 || p[0] > 1) break;
        hal_power(p[0]);
        reply(seq, ST_OK, NULL, 0);
        return;
    case CMD_ENTER:
        // How many seconds to wait, and optionally 1 to stay silent.
        if (n < 1 || n > 2 || !p[0]) break;
        {
            int st = hal_enter(p[0], n == 2 && p[1]);
            uint8_t detail[6];
            hal_enter_detail(detail);
            reply(seq, (uint8_t)st, detail, st == ST_NO_ACK || st == ST_NO_USB ? (int)sizeof detail : 0);
        }
        return;
    case CMD_STATUS: {
        const uint8_t r[] = {hal_power_is_on(), hal_fault(), hal_ready()};
        reply(seq, ST_OK, r, sizeof r);
        return;
    }
    case CMD_SCSI: {
        // dir(0 none,1 in,2 out) cdb_len len16 cdb[16] [data out]
        if (n < 20) break;
        int dir = p[0], cdb_len = p[1], len = p[2] | p[3] << 8, got;
        if (dir > 2 || cdb_len < 1 || cdb_len > 16 || len > MAX_DATA) break;
        if ((dir == 0 && len) || n != 20 + (dir == 2 ? len : 0)) break;
        if (hal_fault()) { reply(seq, ST_OVERCURRENT, NULL, 0); return; }
        if (!hal_ready()) { reply(seq, ST_NOT_READY, NULL, 0); return; }
        if (dir == 2) memcpy(data, p + 20, (size_t)len);
        int st = bot_command(p + 4, cdb_len, dir, data, len, &got);
        if (st == ST_USB_ERROR) {
            uint8_t detail[8] = {bot_stage};
            hal_bulk_detail(detail + 1);
            hal_recover();
            reply(seq, ST_USB_ERROR, detail, sizeof detail);
            return;
        }
        reply(seq, (uint8_t)st, data, st == ST_OK && dir == 1 ? got : 0);
        return;
    }
    case CMD_SWITCH: {
        // The module's own firmware is running, and shows up as a USB disk. This
        // command makes it restart in flash mode. The module may disconnect
        // before it has answered, so the answer doesn't matter.
        static const uint8_t to_flash_mode[16] = {0xFC, 0x0A, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
            0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF};
        if (n) break;
        if (!hal_ready()) { reply(seq, ST_NOT_READY, NULL, 0); return; }
        int got;
        bot_command(to_flash_mode, sizeof to_flash_mode, 1, data, 16, &got);
        reply(seq, (uint8_t)hal_reconnect(), NULL, 0);
        return;
    }
    case CMD_LOG: {
        const log_event_t *e;
        int count = hal_event_log(&e);
        for (int i = 0; i < count; i++) {
            data[i * 9] = e[i].what;
            le32(data + i * 9 + 1, e[i].time_us);
            le32(data + i * 9 + 5, e[i].value);
        }
        reply(seq, ST_OK, data, count * 9);
        return;
    }
    case CMD_BOOTSEL:
        reply(seq, ST_OK, NULL, 0);
        hal_bootsel();
        return;
    }
    reply(seq, ST_BAD_REQUEST, NULL, 0);
}

// Forget a half-received request, for example after the computer closed the
// port.
void bridge_reset(void) { rx_len = 0; }

// Take one byte from the computer. When it completes a valid request, carry
// that out.
void bridge_rx(uint8_t b) {
    if (rx_len == 0 && b != 'J') return;
    if (rx_len == 1 && b != 'P') { rx_len = b == 'J'; return; }
    rx[rx_len++] = b;
    if (rx_len < 6) return;
    int n = rx[4] | rx[5] << 8;
    if (n > MAX_PAYLOAD) { rx_len = 0; return; }
    if (rx_len < n + 8) return;
    rx_len = 0;
    if (crc16(0, rx + 2, 4 + n) == (rx[6 + n] | rx[7 + n] << 8)) handle(rx[2], rx[3], rx + 6, n);
}
