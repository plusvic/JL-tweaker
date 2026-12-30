// Portable part of the bridge: serial protocol and USB mass-storage framing.
// Used unchanged by the Pico firmware and by the PC simulator (sim/).
#pragma once
#include <stdbool.h>
#include <stdint.h>

#define PROTO_VERSION 1
#define FW_MAJOR 0
#define FW_MINOR 11

#define MAX_DATA 1024      // largest SCSI data stage
#define MAX_PAYLOAD (MAX_DATA + 32)

// What the computer can ask for. Must match the numbers in cli/src/link.rs.
enum { CMD_HELLO = 1, CMD_POWER, CMD_ENTER, CMD_SCSI, CMD_STATUS, CMD_BOOTSEL, CMD_SWITCH, CMD_LOG };

// How a request went. cli/src/link.rs turns these into messages for the user.
enum {
    ST_OK = 0,
    ST_BAD_REQUEST,
    ST_NO_ACK,       // chip never answered the flash-mode key
    ST_NO_USB,       // chip answered, but did not appear on USB
    ST_USB_ERROR,    // transfer failed or timed out
    ST_CMD_FAILED,   // chip rejected the command
    ST_OVERCURRENT,
    ST_ABORTED,
    ST_NOT_READY,    // not in flash mode
};

// What happened while the module was entering flash mode. CMD_LOG sends the
// events one after another, each as: what (8 bit), time in us (32 bit), value
// (32 bit). Must match the numbers in cli/src/link.rs.
typedef struct { uint32_t time_us, value; uint8_t what; } log_event_t;
#define MAX_EVENTS 48
enum {
    EV_WAITING = 1,  // waiting for the module to get power
    EV_POWER,        // it has power; sending the key
    EV_LOW,          // D+ went low, for this many us
    EV_PULLED_UP,    // then the chip pulled D+ up by itself, after this many us
    EV_MISSED = 6,   // no answer to the key; waiting for a USB disk
    EV_APPEARED,     // the module appeared on USB
    EV_CONNECTED,    // and has a USB address
    EV_SWITCHING,    // asked it to go from USB disk to flash mode
    EV_POWER_LOST,   // the module lost its power
    EV_LEFT,         // it left USB
    EV_RETRY,        // it doesn't reply over USB; trying again
};

// ---- Hardware functions ----
//
// What bridge.c needs from the hardware. main.c has them for the Pico, and
// sim.c for the simulator.

// Switch the module's power on or off.
void hal_power(bool on);
// Restart the module in flash mode, waiting up to timeout_s seconds for it.
// With silent, it doesn't send the key, to see what the module does by itself.
// Returns one of the ST_ codes.
int hal_enter(uint8_t timeout_s, bool silent);
// Six bytes about the last hal_enter: time until the chip answered (16 bit, 10 ms),
// length of the answer (16 bit, 10 us), flags (1 module had power, 2 it attached
// to USB, 4 it got a USB address), false answers.
void hal_enter_detail(uint8_t out[6]);
// The events of the last hal_enter and hal_reconnect. Returns how many.
int hal_event_log(const log_event_t **events);
// Follow the module while it leaves USB and comes back in flash mode. Returns
// one of the ST_ codes. If the module never leaves, the connection stays as it is.
int hal_reconnect(void);
// The state of the module: in flash mode, drawing too much current, switched on.
bool hal_ready(void);
bool hal_fault(void);
bool hal_power_is_on(void);

// Move data to or from the chip over USB. Returns the number of bytes moved, BULK_FAILED or BULK_STALLED.
#define BULK_FAILED (-1)
#define BULK_STALLED (-2)
int hal_bulk_out(const uint8_t *data, int len, uint32_t timeout_ms);
int hal_bulk_in(uint8_t *data, int len, uint32_t timeout_ms);
// Make the chip send again after it refused to.
void hal_clear_halt_in(void);
// Reset the USB disk connection after an error, so that the next command works.
void hal_recover(void);
// Seven bytes about the last bulk transfer: result (1 no reply, 2 stalled,
// 3 timeout, 4 disconnected), endpoint, packet size, missed replies (16 bit),
// bytes moved (16 bit).
void hal_bulk_detail(uint8_t out[7]);
// Send bytes to the computer.
void hal_serial_write(const uint8_t *data, int len);
// Restart the Pico as a USB drive, to update its firmware.
void hal_bootsel(void);

// ---- Protocol, in bridge.c ----

// Forget a half-received request, for example after the port was closed.
void bridge_reset(void);
// Give it every byte that arrives from the computer. It does all the rest.
void bridge_rx(uint8_t byte);

// Send one command to the chip. bridge.c describes the arguments.
int bot_command(const uint8_t *cdb, int cdb_len, int dir, uint8_t *data, int len, int *actual);
// Which step of the last command failed: 1 command, 2 data, 3 status, 4 bad status.
extern uint8_t bot_stage;
