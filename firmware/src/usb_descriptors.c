// How the tool introduces itself to the computer: as a USB serial port.
// TinyUSB calls the functions here when the computer asks.
#include "tusb.h"
#include "pico/unique_id.h"
#include <string.h>

// 2E8A:000A is Raspberry Pi's ID pair for a Pico SDK serial port. The CLI
// recognises the tool by its product name and its HELLO reply.
static const tusb_desc_device_t dev = {
    .bLength = sizeof(tusb_desc_device_t), .bDescriptorType = TUSB_DESC_DEVICE, .bcdUSB = 0x0200,
    .bDeviceClass = TUSB_CLASS_MISC, .bDeviceSubClass = MISC_SUBCLASS_COMMON, .bDeviceProtocol = MISC_PROTOCOL_IAD,
    .bMaxPacketSize0 = CFG_TUD_ENDPOINT0_SIZE, .idVendor = 0x2E8A, .idProduct = 0x000A, .bcdDevice = 0x0100,
    .iManufacturer = 1, .iProduct = 2, .iSerialNumber = 3, .bNumConfigurations = 1};

#define LEN (TUD_CONFIG_DESC_LEN + TUD_CDC_DESC_LEN)
static const uint8_t cfg[] = {
    TUD_CONFIG_DESCRIPTOR(1, 2, 0, LEN, 0, 500),
    TUD_CDC_DESCRIPTOR(0, 4, 0x81, 8, 0x02, 0x82, 64)};

// The description of the device, and of its serial port.
const uint8_t *tud_descriptor_device_cb(void) { return (const uint8_t *)&dev; }
const uint8_t *tud_descriptor_configuration_cb(uint8_t i) { (void)i; return cfg; }

// The names that the computer shows, and the Pico's serial number.
const uint16_t *tud_descriptor_string_cb(uint8_t i, uint16_t lang) {
    (void)lang;
    static uint16_t out[33];
    char serial[2 * PICO_UNIQUE_BOARD_ID_SIZE_BYTES + 1];
    const char *s;
    if (i == 0) { out[0] = (TUSB_DESC_STRING << 8) | 4; out[1] = 0x0409; return out; }
    switch (i) {
    case 1: s = "jl-tweaker"; break;
    case 2: s = "jl-tweaker module programmer"; break;
    case 3: pico_get_unique_board_id_string(serial, sizeof serial); s = serial; break;
    case 4: s = "jl-tweaker serial"; break;
    default: return NULL;
    }
    size_t n = strlen(s);
    if (n > 32) n = 32;
    for (size_t k = 0; k < n; k++) out[k + 1] = (uint8_t)s[k];
    out[0] = (uint16_t)((TUSB_DESC_STRING << 8) | (2 * n + 2));
    return out;
}
