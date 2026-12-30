// jl-tweaker firmware: USB serial on one side, JieLi module on the other.
//
// Core 0 runs the serial port and the protocol. Core 1 runs the USB host that
// talks to the module, because its 1 ms frame interrupt is timing critical.
#include <string.h>
#include "bridge.h"
#include "pico/stdlib.h"
#include "pico/bootrom.h"
#include "pico/cyw43_arch.h"
#include "pico/multicore.h"
#include "hardware/adc.h"
#include "hardware/clocks.h"
#include "hardware/structs/io_bank0.h"
#include "hardware/sync.h"
#include "pio_usb.h"
#include "pio_usb_ll.h"
#include "tusb.h"
#include "host/hcd.h"

#define PIN_DP 2       // module D+ (key clock)
#define PIN_DM 3       // module D- (key data); must be PIN_DP + 1
#define PIN_PULLUP 4   // 1k -> D+
#define PIN_POWER 5    // power switch enable, active high
#define PIN_FAULT 6    // power switch fault, active low (may be left unconnected)
#define PIN_LED_OK 7   // optional external LEDs; the Pico's own LED is used too
#define PIN_LED_ERR 8
#define PIN_PICO_LED 25   // plain Pico only: on a Pico W the LED hangs off the Wi-Fi chip

#define HOST_PORT 1
#define KEY 0x16EFu
#define POWER_OFF_MS 1000
#define MAX_LOW_US 60000
#define PULL_UP_US 5000    // how soon after its answer the chip pulls D+ up
// Chips answer about 10 ms after they get power. When D+ goes low in that moment,
// it is an answer for sure, and some chips then need more time to pull D+ up.
#define ANSWER_FROM_US 8000
#define ANSWER_TO_US 13000
#define SLOW_PULL_UP_US 300000
#define GONE_MS 200        // a module that is off USB for this long won't come back
#define KEY_MS 500         // how long to send the key to a module that has power
#define DISK_MS 5000       // how long its own firmware may take to appear on USB

// ---- Core 1: USB host ------------------------------------------------------

// How core 0 asks core 1 to do something: it fills in the box, sets the job, and
// waits until core 1 sets it back to JOB_NONE.
typedef enum { JOB_NONE, JOB_ENTER, JOB_RECONNECT, JOB_POWER, JOB_OUT, JOB_IN, JOB_CLEAR_IN, JOB_RECOVER } job_t;
static struct {
    volatile job_t job;
    uint8_t *data;
    int arg;
    uint32_t timeout_ms;
    volatile int result;
} box;

static volatile bool host_started;
static volatile bool frames_on = true;
static volatile bool abort_req;
static volatile bool power_on;
static volatile bool ready;
static volatile uint8_t daddr;
static uint8_t ep_in, ep_out, itf_num;

// Send the USB frame that is due every millisecond. The chip needs this steady
// beat to set its own clock.
static bool __not_in_flash_func(frame_timer)(repeating_timer_t *t) {
    (void)t;
    if (frames_on) pio_usb_host_frame();
    return true;
}

// The USB code calls these when the module appears and disappears.
void tuh_mount_cb(uint8_t a) { daddr = a; }
void tuh_umount_cb(uint8_t a) { (void)a; daddr = 0; ready = false; }

// Wait, while keeping the USB host running.
static void run_host_ms(uint32_t ms) {
    absolute_time_t end = make_timeout_time_ms(ms);
    while (!time_reached(end)) tuh_task();
}

// Take the D+/D- pins away from the PIO, and give them back exactly as they were.
static uint32_t saved_ctrl[2];
static void pins_take(void) {
    frames_on = false;
    busy_wait_us_32(20);
    saved_ctrl[0] = io_bank0_hw->io[PIN_DP].ctrl;
    saved_ctrl[1] = io_bank0_hw->io[PIN_DM].ctrl;
    gpio_set_dir_in_masked(1u << PIN_DP | 1u << PIN_DM);
    gpio_set_function(PIN_DP, GPIO_FUNC_SIO);
    gpio_set_function(PIN_DM, GPIO_FUNC_SIO);
}
static void pins_give_back(void) {
    gpio_set_dir_in_masked(1u << PIN_DP | 1u << PIN_DM);
    io_bank0_hw->io[PIN_DP].ctrl = saved_ctrl[0];
    io_bank0_hw->io[PIN_DM].ctrl = saved_ctrl[1];
    frames_on = true;
}

// Whether D+ is high. Reads the pin itself, because the USB code turns the
// signal that gpio_get() sees upside down while it owns the pin.
static bool __not_in_flash_func(dp_high)(void) {
    return io_bank0_hw->io[PIN_DP].status & IO_BANK0_GPIO0_STATUS_INFROMPAD_BITS;
}

// Pull D+ up through the 1k resistor, or let go of it.
static void pullup(bool on) {
    gpio_put(PIN_PULLUP, on);
    gpio_set_dir(PIN_PULLUP, on);
}

// Whether the power switch reports too much current.
static bool fault(void) { return power_on && !gpio_get(PIN_FAULT); }

// Whether the module has power. A chip without power holds D+ low through its
// input protection, even against the 1k pull-up. The pulse is very short, so
// that it does not charge the module's capacitors and wake the chip by itself.
static bool __not_in_flash_func(module_powered)(void) {
    uint32_t irq = save_and_disable_interrupts();
    pullup(true);
    busy_wait_us_32(1);
    bool high = dp_high();
    if (high) {
        busy_wait_us_32(3);
        high = dp_high();
    }
    pullup(false);
    busy_wait_us_32(10);            // let D+ settle, so it doesn't look like a new device
    restore_interrupts(irq);
    return high;
}

// Whether the module has really lost its power, and not just let go of D+.
static bool power_lost(void) {
    for (int i = 0; i < 3; i++) {
        if (module_powered()) return false;
        busy_wait_us_32(200);
    }
    return true;
}

// What happened in the last attempt, for the error message.
static struct { uint16_t wait_10ms, answer_10us; uint8_t flags, false_answers; } attempt_log;
enum { SAW_POWER = 1, SAW_ATTACH = 2, SAW_DEVICE = 4 };

// The same in more detail, for `jl-tweaker --verbose`. bridge.h has the format.
static log_event_t event_log[MAX_EVENTS];
static volatile uint8_t event_count;
static absolute_time_t event_start;
static void log_event(uint8_t what, uint32_t value) {
    if (event_count >= MAX_EVENTS) return;
    event_log[event_count] = (log_event_t){(uint32_t)absolute_time_diff_us(event_start, get_absolute_time()), value, what};
    event_count++;
}

// Send the 16-bit key once. True if the chip answered by pulling D+ low.
// D- is not checked: its 15k pull-down keeps it low anyway.
static bool __not_in_flash_func(send_key)(void) {
    uint32_t irq = save_and_disable_interrupts();
    gpio_put(PIN_DP, 1);
    gpio_put(PIN_DM, 0);
    gpio_set_dir_out_masked(1u << PIN_DP | 1u << PIN_DM);
    for (uint32_t m = 0x8000; m; m >>= 1) {
        gpio_put(PIN_DM, (KEY & m) != 0);
        gpio_put(PIN_DP, 0);
        busy_wait_us_32(10);
        gpio_put(PIN_DP, 1);        // chip samples D- here
        busy_wait_us_32(10);
    }
    gpio_set_dir_in_masked(1u << PIN_DP | 1u << PIN_DM);
    restore_interrupts(irq);
    busy_wait_us_32(100);
    if (dp_high()) return false;
    busy_wait_us_32(50);
    return !dp_high();
}

// Switch the module's 5V on or off.
static void set_power(bool on) {
    if (!on) ready = false;
    gpio_put(PIN_POWER, on);
    power_on = on;
}

static volatile bool ctrl_done, ctrl_ok;

// The USB code calls this when a control request is done.
static void ctrl_cb(tuh_xfer_t *x) {
    ctrl_ok = x->result == XFER_RESULT_SUCCESS;
    ctrl_done = true;
}

// Control request with a time limit (TinyUSB's own blocking one has none).
static bool control(uint8_t type, uint8_t request, uint16_t value, uint16_t index, void *buf, uint16_t len) {
    static tusb_control_request_t setup;
    setup = (tusb_control_request_t){.bmRequestType = type, .bRequest = request, .wValue = value, .wIndex = index, .wLength = len};
    tuh_xfer_t x = {.daddr = daddr, .ep_addr = 0, .setup = &setup, .buffer = buf, .complete_cb = ctrl_cb};
    ctrl_done = ctrl_ok = false;
    if (!daddr || !tuh_control_xfer(&x)) return false;
    absolute_time_t end = make_timeout_time_ms(1000);
    while (!ctrl_done) {
        tuh_task();
        if (!daddr) return false;
        if (time_reached(end)) {
            tuh_edpt_abort_xfer(daddr, 0);
            return false;
        }
    }
    return ctrl_ok;
}

// The chip's boot code measures the 1 ms USB frames to set its USB clock,
// and other traffic in that moment can spoil the result. So send nothing but
// frames first, and enumerate afterwards. The module may leave USB and come back
// while it does this.
static bool frames_only(uint32_t timeout_ms) {
    root_port_t *root = PIO_USB_ROOT_PORT(0);
    absolute_time_t end = make_timeout_time_ms(timeout_ms), quiet = end;
    bool there = false;
    while (!time_reached(end) && !(there && time_reached(quiet)) && !abort_req) {
        if (root->connected && root->suspended) {
            root->suspended = false;        // start the frames without a bus reset
            log_event(EV_APPEARED, 0);
            quiet = make_timeout_time_ms(300);
            end = make_timeout_time_ms(1500);
            there = true;
        } else if (there && !root->connected) {
            log_event(EV_LEFT, 0);
            there = false;
            if (power_lost()) break;
        }
    }
    return there;
}

// Find the bulk endpoints of the mounted device and open them.
static bool open_endpoints(void) {
    static uint8_t buf[256] __attribute__((aligned(4)));
    uint8_t a = daddr;
    ep_in = ep_out = 0;
    if (!a || !control(0x80, TUSB_REQ_GET_DESCRIPTOR, TUSB_DESC_CONFIGURATION << 8, 0, buf, sizeof buf)) return false;
    int total = buf[2] | buf[3] << 8;
    if (total > (int)sizeof buf) total = sizeof buf;
    bool msc = false;
    for (int i = 0; i + 2 <= total && buf[i] >= 2 && i + buf[i] <= total; i += buf[i]) {
        if (buf[i + 1] == TUSB_DESC_INTERFACE && buf[i] >= 9) {
            msc = buf[i + 5] == TUSB_CLASS_MSC;
            if (msc) itf_num = buf[i + 2];
        } else if (msc && buf[i + 1] == TUSB_DESC_ENDPOINT && buf[i] >= 7 && (buf[i + 3] & 3) == TUSB_XFER_BULK) {
            uint8_t ep = buf[i + 2];
            uint8_t *slot = (ep & 0x80) ? &ep_in : &ep_out;
            if (*slot) continue;
            if (!tuh_edpt_open(a, (const tusb_desc_endpoint_t *)&buf[i])) return false;
            *slot = ep;
        }
    }
    if (!ep_in || !ep_out) return false;
    // Do what a PC does before the first command. A stall here is fine.
    run_host_ms(200);
    static uint8_t max_lun __attribute__((aligned(4)));
    control(0xA1, 0xFE, 0, itf_num, &max_lun, 1);
    return daddr != 0;
}

// Clear a halted endpoint; both sides then start again with DATA0.
static bool clear_halt(uint8_t ep) {
    bool ok = control(0x02, TUSB_REQ_CLEAR_FEATURE, 0, ep, NULL, 0);
    for (int i = 0; i < PIO_USB_EP_POOL_CNT; i++) {
        endpoint_t *e = PIO_USB_ENDPOINT(i);
        if (e->size && e->dev_addr == daddr && e->ep_num == ep) e->data_id = 0;
    }
    return ok;
}

// Mass-storage reset recovery, so that one lost packet doesn't end the session.
static void recover(void) {
    if (!daddr) return;
    control(0x21, 0xFF, 0, itf_num, NULL, 0);
    bool in = clear_halt(ep_in), out = clear_halt(ep_out);
    if (!in || !out) ready = false;
}

// Connect to a module that is about to appear on USB. Switches it off if that
// doesn't work. Returns one of the ST_ codes, or POWER_LOST.
#define POWER_LOST (-2)
static int attach(uint32_t timeout_ms) {
    if (!frames_only(timeout_ms)) {
        if (!abort_req && power_lost()) return POWER_LOST;
        set_power(false);
        return abort_req ? ST_ABORTED : ST_NO_USB;
    }
    attempt_log.flags |= SAW_ATTACH;

    // If the first enumeration fails, start it again. Give up soon after the
    // module leaves USB, so that the next power-on is not missed.
    for (int attempt = 0; attempt < 2; attempt++) {
        if (attempt) log_event(EV_RETRY, 0);
        absolute_time_t gone = make_timeout_time_ms(GONE_MS);
        absolute_time_t t = make_timeout_time_ms(2500);
        while (!time_reached(t)) {
            tuh_task();
            if (hcd_port_connect_status(HOST_PORT)) gone = make_timeout_time_ms(GONE_MS);
            else if (power_lost()) return POWER_LOST;
            if (time_reached(gone)) {
                log_event(EV_LEFT, 0);
                set_power(false);
                return ST_NO_USB;
            }
            if (abort_req) { set_power(false); return ST_ABORTED; }
            if (fault()) { set_power(false); return ST_OVERCURRENT; }
            if (daddr) {
                attempt_log.flags |= SAW_DEVICE;
                log_event(EV_CONNECTED, 0);
                if (open_endpoints()) { ready = true; return ST_OK; }
                break;
            }
        }
        if (hcd_port_connect_status(HOST_PORT)) {
            hcd_event_device_remove(HOST_PORT, false);
            hcd_event_device_attach(HOST_PORT, false);
        }
    }
    set_power(false);
    return ST_NO_USB;
}

// Follow a module that restarts in flash mode: wait until it leaves USB, and
// connect to it when it comes back. Runs on core 1.
static int reconnect(void) {
    log_event(EV_SWITCHING, 0);
    root_port_t *root = PIO_USB_ROOT_PORT(0);
    absolute_time_t end = make_timeout_time_ms(3000);
    while (root->connected && daddr) {
        if (time_reached(end)) return ready ? ST_OK : ST_NO_USB;    // it stayed
        tuh_task();
    }
    // Let the host forget the old connection before the new one starts.
    end = make_timeout_time_ms(100);
    while (daddr && !time_reached(end)) tuh_task();
    ready = false;
    int st = attach(5000);
    return st == POWER_LOST ? ST_NO_USB : st;
}

// Take the D+ and D- pins, ready for sending the key, and forget any device
// that was connected.
static void start_over(void) {
    pullup(false);
    root_port_t *root = PIO_USB_ROOT_PORT(0);
    pins_take();
    if (root->connected || daddr) {
        root->connected = false;
        root->suspended = true;
        hcd_event_device_remove(HOST_PORT, false);
        run_host_ms(20);
    }
}

// Switch the module off and on again. Returns false if that had no effect,
// because there is no power switch and its 5V is connected by hand. Leaves the
// D+ and D- pins ready for sending the key.
static bool restart_module(void) {
    set_power(false);
    start_over();
    // A module that is already off needs no long wait. That matters when the 5V
    // is connected by hand: whoever does that may be quick.
    bool was_on = module_powered();
    // D+/D- are held low so they cannot feed the module.
    gpio_clr_mask(1u << PIN_DP | 1u << PIN_DM);
    gpio_set_dir_out_masked(1u << PIN_DP | 1u << PIN_DM);
    run_host_ms(was_on ? POWER_OFF_MS : 100);
    gpio_set_dir_in_masked(1u << PIN_DP | 1u << PIN_DM);
    busy_wait_us_32(50);
    bool still_on = was_on && module_powered();
    set_power(true);
    return !still_on;
}

// Get ready for another attempt. If switching the module off has no effect, a
// restart is only a second in which the tool misses what happens.
static bool try_again(bool has_switch) {
    if (has_switch) return restart_module();
    start_over();
    set_power(true);
    return false;
}

// Wait until the module has power, and send the key until the chip answers.
// Sending it earlier would feed the chip through D+ and D-. The chip listens
// only for a moment after it gets power, so if there is no answer soon, it has
// started its own firmware: that is KEY_MISSED. Otherwise returns an ST_ code.
// With silent, it only watches D+ and never sends the key. That shows what a
// module does by itself.
#define KEY_MISSED (-1)
static int send_keys(absolute_time_t start, absolute_time_t end, bool silent) {
    bool powered = false;
    uint32_t power_on_us = 0;
    absolute_time_t settle = make_timeout_time_ms(100), give_up = end;
    while (!time_reached(end)) {
        if (!powered) {
            // If D+ is high without our help, the module is on USB already.
            if (dp_high()) {
                busy_wait_us_32(20);
                if (dp_high()) return ST_OK;
            }
            powered = module_powered();
            if (powered) {
                attempt_log.flags |= SAW_POWER;
                log_event(EV_POWER, 0);
                power_on_us = time_us_32();
                pullup(true);
                give_up = make_timeout_time_ms(KEY_MS);
            } else {
                busy_wait_us_32(400);
            }
        } else if (silent ? !dp_high() : send_key()) {
            // The chip answers by holding D+ low for about 2 ms, and then
            // pulls it up by itself. If it doesn't, that was not an answer: the
            // module lost its power for a moment, because a wire bounced.
            uint32_t t0 = time_us_32(), low = 0, since_on = t0 - power_on_us;
            bool on_time = since_on >= ANSWER_FROM_US && since_on <= ANSWER_TO_US;
            while (!dp_high() && low < MAX_LOW_US) low = time_us_32() - t0;
            log_event(EV_LOW, low);
            if (silent && low < MAX_LOW_US) continue;
            pullup(false);
            busy_wait_us_32(20);
            t0 = time_us_32();
            while (low < MAX_LOW_US && time_us_32() - t0 < (on_time ? SLOW_PULL_UP_US : PULL_UP_US)) {
                if (!dp_high()) continue;
                busy_wait_us_32(10);
                if (!dp_high()) continue;
                log_event(EV_PULLED_UP, time_us_32() - t0);
                attempt_log.answer_10us = (uint16_t)((low + 150) / 10);
                attempt_log.wait_10ms = (uint16_t)(absolute_time_diff_us(start, get_absolute_time()) / 10000);
                return ST_OK;
            }
            // Sending the key again would only disturb a chip that has answered.
            if (on_time && low < MAX_LOW_US && !power_lost()) {
                log_event(EV_MISSED, 0);
                return KEY_MISSED;
            }
            powered = false;
            if (attempt_log.false_answers < 255) attempt_log.false_answers++;
        } else if (time_reached(give_up)) {
            log_event(EV_MISSED, 0);
            return KEY_MISSED;
        }
        if (abort_req) return ST_ABORTED;
        if (time_reached(settle) && fault()) return ST_OVERCURRENT;
    }
    return ST_NO_ACK;
}

// Wait for the module to appear on USB. Ends early when it loses its power,
// because the next power-on is a new chance to send the key. For the first
// quiet_ms it doesn't check the power, which would disturb the chip's boot code.
typedef enum { USB_FOUND, USB_NONE, USB_POWER_LOST } usb_wait_t;
static usb_wait_t wait_for_usb(absolute_time_t end, uint32_t quiet_ms) {
    root_port_t *root = PIO_USB_ROOT_PORT(0);
    absolute_time_t quiet = make_timeout_time_ms(quiet_ms);
    while (!time_reached(end) && !abort_req) {
        busy_wait_us_32(1000);
        if (root->connected) return USB_FOUND;
        if (time_reached(quiet) && power_lost()) {
            log_event(EV_POWER_LOST, 0);
            return USB_POWER_LOST;
        }
    }
    return USB_NONE;
}

// The heart of the tool: restart the module, send it the flash-mode key and
// connect to it over USB. If the chip misses the key, its own firmware may
// still appear as a USB disk, which can be switched to flash mode later. Runs
// on core 1 and returns one of the ST_ codes.
static int enter(int timeout_s, bool silent) {
    memset(&attempt_log, 0, sizeof attempt_log);
    absolute_time_t start = get_absolute_time();
    event_start = start;
    event_count = 0;
    absolute_time_t end = make_timeout_time_ms((uint32_t)timeout_s * 1000);
    int result = ST_NO_ACK;
    bool has_switch = restart_module();
    bool disk_left = false;         // a USB disk appeared, and went away again
    while (!time_reached(end)) {
        int st = KEY_MISSED;
        if (!disk_left) {
            log_event(EV_WAITING, 0);
            st = send_keys(start, end, silent);
        }
        disk_left = false;
        pullup(false);
        pins_give_back();
        absolute_time_t until;
        bool answered = st == ST_OK;
        if (answered) {
            result = ST_NO_USB;
            until = make_timeout_time_ms(100);
        } else if (st == KEY_MISSED) {
            // Without a power switch, only the user can start the module again.
            until = has_switch ? make_timeout_time_ms(DISK_MS) : end;
        } else {
            set_power(false);
            return st == ST_NO_ACK ? result : st;
        }
        usb_wait_t found = wait_for_usb(until, answered ? 50 : 0);
        if (abort_req) { set_power(false); return ST_ABORTED; }
        if (found == USB_POWER_LOST) { start_over(); continue; }
        if (found == USB_NONE) { has_switch = try_again(has_switch); continue; }
        st = attach(100);
        if (st == POWER_LOST) {
            log_event(EV_POWER_LOST, 0);
            start_over();
            continue;
        }
        if (st != ST_NO_USB) return st;
        // The module's own firmware can leave USB while it starts. It comes back
        // after D+ and D- have been low for a while, as if the cable had been
        // unplugged, which restart_module does.
        if (!answered) {
            has_switch = restart_module();
            disk_left = !has_switch;
            continue;
        }
        has_switch = try_again(has_switch);
    }
    set_power(false);
    return result;
}

static volatile bool xfer_done;
static volatile uint32_t xfer_len;
static volatile xfer_result_t xfer_result;
static uint8_t detail[7];

// The USB code calls this when a bulk transfer is done.
static void xfer_cb(tuh_xfer_t *x) {
    xfer_len = x->actual_len;
    xfer_result = x->result;
    xfer_done = true;
}

// Bulk transfer. The USB code gives up after three missed replies in a row;
// here it carries on where it stopped until the time is up. The packet's
// DATA0/DATA1 number is kept, so the chip can recognise a repeated packet.
static int bulk(uint8_t ep, uint8_t *data, int len, uint32_t timeout_ms) {
    absolute_time_t end = make_timeout_time_ms(timeout_ms);
    int moved = 0, missed = 0, result = 0;
    while (true) {
        if (!ready) { result = 4; break; }
        tuh_xfer_t x = {.daddr = daddr, .ep_addr = ep, .buflen = (uint32_t)(len - moved), .buffer = data + moved, .complete_cb = xfer_cb};
        xfer_done = false;
        if (!tuh_edpt_xfer(&x)) { result = 4; break; }
        while (!xfer_done && ready && !time_reached(end)) tuh_task();
        if (!xfer_done) {
            result = ready ? 3 : 4;
            if (ready) tuh_edpt_abort_xfer(daddr, ep);
            break;
        }
        moved += (int)xfer_len;
        if (xfer_result == XFER_RESULT_SUCCESS) break;
        if (xfer_result == XFER_RESULT_STALLED) { result = 2; break; }
        missed += 3;
        if (moved >= len) break;
        if (time_reached(end)) { result = 1; break; }
    }
    uint8_t mps = 0;
    for (int i = 0; i < PIO_USB_EP_POOL_CNT; i++) {
        endpoint_t *e = PIO_USB_ENDPOINT(i);
        if (e->size && e->dev_addr == daddr && e->ep_num == ep) mps = (uint8_t)e->size;
    }
    const uint8_t d[7] = {(uint8_t)result, ep, mps, (uint8_t)missed, (uint8_t)(missed >> 8), (uint8_t)moved, (uint8_t)(moved >> 8)};
    memcpy(detail, d, sizeof d);
    return result == 0 ? moved : result == 2 ? BULK_STALLED : BULK_FAILED;
}

// Core 1: run the USB host and carry out the jobs that core 0 asks for.
static void core1_main(void) {
    static repeating_timer_t timer;
    pio_usb_configuration_t cfg = PIO_USB_DEFAULT_CONFIG;
    cfg.pin_dp = PIN_DP;
    cfg.skip_alarm_pool = true;     // frames come from frame_timer, so they can be paused
    tuh_configure(HOST_PORT, TUH_CFGID_RPI_PIO_USB_CONFIGURATION, &cfg);
    tuh_init(HOST_PORT);
    alarm_pool_t *pool = alarm_pool_create_with_unused_hardware_alarm(1);
    alarm_pool_add_repeating_timer_us(pool, -1000, frame_timer, NULL, &timer);
    host_started = true;

    while (true) {
        tuh_task();
        job_t j = box.job;
        if (j == JOB_NONE) continue;
        __dmb();
        switch (j) {
        case JOB_ENTER: box.result = enter(box.arg & 0xFF, box.arg >> 8); break;
        case JOB_RECONNECT: box.result = reconnect(); break;
        case JOB_POWER: set_power(box.arg); box.result = 0; break;
        case JOB_OUT: box.result = bulk(ep_out, box.data, box.arg, box.timeout_ms); break;
        case JOB_IN: box.result = bulk(ep_in, box.data, box.arg, box.timeout_ms); break;
        case JOB_CLEAR_IN: clear_halt(ep_in); box.result = 0; break;
        case JOB_RECOVER: recover(); box.result = 0; break;
        default: break;
        }
        __dmb();
        box.job = JOB_NONE;
    }
}

// ---- Core 0: serial port, protocol, LEDs -----------------------------------

// What the LEDs can show.
typedef enum { LED_START, LED_IDLE, LED_WAIT, LED_READY, LED_ERROR } led_state_t;
static enum { LED_NONE, LED_PICO, LED_PICO_W } led_type;
static led_state_t led_state;
static uint32_t led_since;

// A Pico W uses GP29 for its Wi-Fi chip, so it reads about 0 V there. On a
// plain Pico, GP29 always measures a third of the supply voltage.
static bool is_pico_w(void) {
    gpio_init(PIN_PICO_LED);
    gpio_pull_down(PIN_PICO_LED);
    adc_init();
    adc_gpio_init(29);
    adc_select_input(3);
    sleep_ms(1);
    uint32_t sum = 0;
    for (int i = 0; i < 16; i++) sum += adc_read();
    gpio_init(29);
    return sum / 16 < 500;          // 0.4 V
}

// Call after the USB host has started: it needs fixed PIO and DMA resources,
// while the Wi-Fi driver takes whatever is free.
static void led_init(void) {
    if (!is_pico_w()) {
        gpio_disable_pulls(PIN_PICO_LED);
        gpio_set_dir(PIN_PICO_LED, GPIO_OUT);
        led_type = LED_PICO;
    } else if (cyw43_arch_init() == 0) {
        led_type = LED_PICO_W;
    }
    led_since = to_ms_since_boot(get_absolute_time());
}

// Show another state on the LEDs.
static void led_set(led_state_t s) {
    if (s == led_state) return;
    led_state = s;
    led_since = to_ms_since_boot(get_absolute_time());
    gpio_put(PIN_LED_OK, s == LED_WAIT || s == LED_READY);
    gpio_put(PIN_LED_ERR, s == LED_WAIT || s == LED_ERROR);
}

// Keep the Pico's own LED blinking. Called all the time from core 0.
static void led_task(void) {
    static bool lit;
    uint32_t t = to_ms_since_boot(get_absolute_time()) - led_since;
    bool on = false;
    switch (led_state) {
    case LED_START:                 // three blinks: the firmware is running
        on = t % 500 < 250;
        if (t >= 1500) { led_set(LED_IDLE); on = false; }
        break;
    case LED_IDLE: break;
    case LED_WAIT: on = t % 200 < 100; break;       // fast: waiting for the module
    case LED_READY: on = true; break;
    case LED_ERROR: on = t % 1000 < 500; break;     // slow: something failed
    }
    if (on == lit) return;
    lit = on;
    if (led_type == LED_PICO) gpio_put(PIN_PICO_LED, on);
    else if (led_type == LED_PICO_W) cyw43_arch_gpio_put(CYW43_WL_GPIO_LED_PIN, on);
}

// Hand a job to core 1 and wait for it, while keeping the serial port and the
// LEDs going.
static int run_job(job_t j, uint8_t *data, int arg, uint32_t timeout_ms, bool abortable) {
    abort_req = false;
    box.data = data;
    box.arg = arg;
    box.timeout_ms = timeout_ms;
    __dmb();
    box.job = j;
    while (box.job != JOB_NONE) {
        tud_task();
        led_task();
        // Anything sent while waiting for the module, or closing the port, cancels.
        if (abortable && (tud_cdc_available() || !tud_cdc_connected())) abort_req = true;
    }
    __dmb();
    return box.result;
}

// The functions that bridge.c needs. bridge.h describes them. Most just hand a
// job to core 1.
void hal_power(bool on) {
    run_job(JOB_POWER, NULL, on, 0, false);
    // An error stays visible after the PC program ends, until the next attempt.
    if (led_state == LED_READY) led_set(LED_IDLE);
}
int hal_enter(uint8_t s, bool silent) {
    led_set(LED_WAIT);
    int st = run_job(JOB_ENTER, NULL, s | silent << 8, 0, true);
    led_set(st == ST_OK ? LED_READY : st == ST_ABORTED ? LED_IDLE : LED_ERROR);
    return st;
}
int hal_reconnect(void) {
    led_set(LED_WAIT);
    int st = run_job(JOB_RECONNECT, NULL, 0, 0, false);
    led_set(st == ST_OK ? LED_READY : LED_ERROR);
    return st;
}
void hal_enter_detail(uint8_t out[6]) {
    const uint8_t d[6] = {(uint8_t)attempt_log.wait_10ms, (uint8_t)(attempt_log.wait_10ms >> 8),
        (uint8_t)attempt_log.answer_10us, (uint8_t)(attempt_log.answer_10us >> 8), attempt_log.flags, attempt_log.false_answers};
    memcpy(out, d, sizeof d);
}
int hal_event_log(const log_event_t **events) {
    *events = event_log;
    return event_count;
}
bool hal_ready(void) { return ready; }
bool hal_fault(void) { return fault(); }
bool hal_power_is_on(void) { return power_on; }
int hal_bulk_out(const uint8_t *d, int n, uint32_t t) {
    return run_job(JOB_OUT, (uint8_t *)(uintptr_t)d, n, t, false);
}
int hal_bulk_in(uint8_t *d, int n, uint32_t t) {
    return run_job(JOB_IN, d, n, t, false);
}
void hal_clear_halt_in(void) { run_job(JOB_CLEAR_IN, NULL, 0, 0, false); }
void hal_recover(void) {
    led_set(LED_ERROR);
    run_job(JOB_RECOVER, NULL, 0, 0, false);
}
void hal_bulk_detail(uint8_t out[7]) { memcpy(out, detail, sizeof detail); }

void hal_serial_write(const uint8_t *d, int n) {
    while (n > 0 && tud_cdc_connected()) {
        uint32_t k = tud_cdc_write(d, (uint32_t)n);
        tud_cdc_write_flush();
        d += k;
        n -= (int)k;
        tud_task();
    }
}

void hal_bootsel(void) {
    absolute_time_t t = make_timeout_time_ms(100);
    while (!time_reached(t)) tud_task();
    gpio_put(PIN_POWER, 0);
    reset_usb_boot(0, 0);
}

// Core 0: set up the pins, start core 1, and feed the bytes from the computer
// to the protocol.
int main(void) {
    gpio_init(PIN_POWER);
    gpio_put(PIN_POWER, 0);
    gpio_set_dir(PIN_POWER, GPIO_OUT);
    set_sys_clock_khz(120000, true);    // PIO USB needs a multiple of 12 MHz

    gpio_init(PIN_PULLUP);
    gpio_disable_pulls(PIN_PULLUP);
    gpio_init(PIN_FAULT);
    gpio_pull_up(PIN_FAULT);
    gpio_init(PIN_LED_OK);
    gpio_init(PIN_LED_ERR);
    gpio_set_dir(PIN_LED_OK, GPIO_OUT);
    gpio_set_dir(PIN_LED_ERR, GPIO_OUT);

    multicore_launch_core1(core1_main);
    while (!host_started) tight_loop_contents();
    led_init();
    tud_init(0);

    bool was_open = false;
    while (true) {
        tud_task();
        led_task();
        bool open = tud_cdc_connected();
        if (was_open && !open) hal_power(false);    // PC program gone: module off
        if (open != was_open) bridge_reset();
        was_open = open;
        uint8_t b;
        if (tud_cdc_available() && tud_cdc_read(&b, 1) == 1) bridge_rx(b);
    }
}
