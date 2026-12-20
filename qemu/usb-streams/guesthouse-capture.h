/*
 * Guesthouse capture devices on Linux.
 * SPDX-License-Identifier: GPL-2.0-or-later
 */
#ifndef HW_USB_GUESTHOUSE_CAPTURE_H
#define HW_USB_GUESTHOUSE_CAPTURE_H

#include "qemu/bswap.h"
#include "qapi/error.h"
#include "chardev/char-fe.h"
#include "hw/usb/usb.h"

typedef struct GuesthouseCapture {
    CharFrontend input;
    char *product_name;
    uint8_t product[254]; /* USB string length includes the two-byte header. */
    bool active;
} GuesthouseCapture;

/*
 * The generic USB string helper widens one byte at a time. Encode the host
 * label once per device so non-ASCII names reach the guest as UTF-16LE.
 */
static inline bool capture_init(GuesthouseCapture *c, Error **errp)
{
    if (!qemu_chr_fe_backend_connected(&c->input)) {
        error_setg(errp, "A capture device requires a chardev");
        return false;
    }
    if (c->product_name) {
        glong len;
        g_autofree gunichar2 *name = g_utf8_to_utf16(c->product_name, -1,
                                                     NULL, &len, NULL);

        if (!name || !len || len > 126) {
            error_setg(errp, "product-name requires 1 to 126 UTF-16 code units");
            return false;
        }
        c->product[0] = 2 + len * 2;
        c->product[1] = USB_DT_STRING;
        for (int i = 0; i < len; i++) {
            stw_le_p(c->product + 2 + i * 2, name[i]);
        }
    }
    return true;
}

static inline bool capture_product(GuesthouseCapture *c, USBPacket *p,
                                   int request, int value, int length,
                                   uint8_t *data)
{
    if (c->product[0] && request == (DeviceRequest | USB_REQ_GET_DESCRIPTOR) &&
        value == ((USB_DT_STRING << 8) | 2)) {
        p->actual_length = MIN(length, c->product[0]);
        memcpy(data, c->product, p->actual_length);
        return true;
    }
    return false;
}

/*
 * One byte in the reverse direction, also on each new connection. Never
 * block the QEMU main loop. A peer that cannot take a stop notification
 * must see a disconnect instead.
 */
static inline void capture_notify(GuesthouseCapture *c)
{
    uint8_t state = c->active ? '1' : '0';

    if (qemu_chr_fe_backend_open(&c->input) &&
        qemu_chr_fe_write(&c->input, &state, 1) != 1) {
        qemu_chr_fe_disconnect(&c->input);
    }
}

static inline void capture_set_active(GuesthouseCapture *c, bool active)
{
    if (c->active != active) {
        c->active = active;
        capture_notify(c);
    }
}

#endif
