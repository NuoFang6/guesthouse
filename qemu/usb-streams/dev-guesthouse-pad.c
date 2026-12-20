/* SPDX-License-Identifier: GPL-2.0-or-later
 * Input-only XUSB or generic HID gamepad and optional full-state HID.
 * The host never forwards guest output reports to a physical controller.
 */
#include "qemu/osdep.h"
#include "qemu/module.h"
#include "qapi/error.h"
#include "hw/core/qdev-properties-system.h"
#include "hw/usb/usb.h"
#include "chardev/char-fe.h"
#include "migration/vmstate.h"
#include "desc.h"

#define TYPE_GH_PAD "guesthouse-usb-pad"
#define XUSB_BYTES 20
#define HID_BYTES 352
#define GAMEPAD_BYTES 13
OBJECT_DECLARE_SIMPLE_TYPE(GhPad, GH_PAD)

struct GhPad {
    USBDevice parent_obj;
    CharFrontend ch;
    uint8_t current[HID_BYTES], pending[HID_BYTES];
    size_t fill, size;
    bool dirty, extended, gamepad;
};

static const USBDescStrings pad_strings = {
    [1] = "Guesthouse", [2] = "USB Controller", [3] = "1"};
static const USBDescDevice pad_dev = {
    .bcdUSB = 0x0200,
    .bDeviceClass = 0xff,
    .bDeviceSubClass = 0xff,
    .bDeviceProtocol = 0xff,
    .bMaxPacketSize0 = 8,
    .bNumConfigurations = 1,
    .confs = (USBDescConfig[]){
        {.bConfigurationValue = 1,
         .bNumInterfaces = 1,
         .bmAttributes = 0xa0,
         .bMaxPower = 250,
         .nif = 1,
         .ifs = (USBDescIface[]){
             {.bInterfaceNumber = 0,
              .bInterfaceClass = 0xff,
              .bInterfaceSubClass = 0x5d,
              .bInterfaceProtocol = 1,
              .ndesc = 1,
              .descs = (USBDescOther[]){{.data = (uint8_t[]){0x11, 0x21, 0, 1, 1, 0x25,
                                                             0x81, 0x14, 0, 0, 0, 0, 0x13,
                                                             1, 8, 0, 0}}},
              .bNumEndpoints = 2,
              .eps = (USBDescEndpoint[]){{.bEndpointAddress = 0x81,
                                          .bmAttributes = 3,
                                          .wMaxPacketSize = 32,
                                          .bInterval = 4},
                                         {.bEndpointAddress = 1,
                                          .bmAttributes = 3,
                                          .wMaxPacketSize = 32,
                                          .bInterval = 8}}}}}}};
static const USBDesc pad_desc = {.id = {.idVendor = 0x045e,
                                        .idProduct = 0x028e,
                                        .bcdDevice = 0x0114,
                                        .iManufacturer = 1,
                                        .iProduct = 2,
                                        .iSerialNumber = 3},
                                 .full = &pad_dev,
                                 .str = pad_strings};

/* Non-gamepad usage to avoid duplicate game input. A single HID report
 * contains 768 button bits and 64 signed little-endian axis readings. */
static const uint8_t raw_report[] = {
    0x06,
    0x00,
    0xff,
    0x09,
    0x01,
    0xa1,
    0x01,
    0x15,
    0,
    0x26,
    0xff,
    0,
    0x75,
    8,
    0x96,
    HID_BYTES & 255,
    HID_BYTES >> 8,
    0x09,
    2,
    0x81,
    2,
    0xc0,
};
static const USBDescDevice raw_dev = {
    .bcdUSB = 0x0200,
    .bMaxPacketSize0 = 64,
    .bNumConfigurations = 1,
    .confs = (USBDescConfig[]){
        {.bConfigurationValue = 1,
         .bNumInterfaces = 1,
         .bmAttributes = 0x80,
         .bMaxPower = 50,
         .nif = 1,
         .ifs = (USBDescIface[]){
             {.bInterfaceClass = 3,
              .ndesc = 1,
              .descs = (USBDescOther[]){{.data = (uint8_t[]){9, 0x21, 0x11, 1, 0, 1, 0x22,
                                                             sizeof(raw_report), 0}}},
              .bNumEndpoints = 1,
              .eps = (USBDescEndpoint[]){{.bEndpointAddress = 0x81,
                                          .bmAttributes = 3,
                                          .wMaxPacketSize = HID_BYTES,
                                          .bInterval = 4}}}}}}};
static const USBDesc raw_desc = {.id = {.idVendor = 0x46f4,
                                        .idProduct = 0x4750,
                                        .bcdDevice = 0x0100,
                                        .iManufacturer = 1,
                                        .iProduct = 2,
                                        .iSerialNumber = 3},
                                 .high = &raw_dev,
                                 .str = pad_strings};

/* Generic Desktop / Game Pad. Two button bytes, a hat with null state,
 * two pairs of signed sticks and two unsigned analog triggers. */
static const uint8_t gamepad_report[] = {
    0x05, 0x01, 0x09, 0x05, 0xa1, 0x01,
    0x05, 0x09, 0x19, 0x01, 0x29, 0x10, 0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x10, 0x81, 0x02,
    0x05, 0x01, 0x09, 0x39, 0x15, 0x00, 0x25, 0x07, 0x35, 0x00,
    0x46, 0x3b, 0x01, 0x65, 0x14, 0x75, 0x04, 0x95, 0x01, 0x81, 0x42,
    0x65, 0x00, 0x45, 0x00, 0x81, 0x03,
    0x09, 0x30, 0x09, 0x31, 0x09, 0x33, 0x09, 0x34,
    0x16, 0x00, 0x80, 0x26, 0xff, 0x7f, 0x75, 0x10, 0x95, 0x04, 0x81, 0x02,
    0x09, 0x32, 0x09, 0x35, 0x15, 0x00, 0x26, 0xff, 0x00,
    0x75, 0x08, 0x95, 0x02, 0x81, 0x02, 0xc0,
};
static const USBDescDevice gamepad_dev = {
    .bcdUSB = 0x0200,
    .bMaxPacketSize0 = 64,
    .bNumConfigurations = 1,
    .confs = (USBDescConfig[]){
        {.bConfigurationValue = 1,
         .bNumInterfaces = 1,
         .bmAttributes = 0x80,
         .bMaxPower = 50,
         .nif = 1,
         .ifs = (USBDescIface[]){
             {.bInterfaceClass = 3,
              .ndesc = 1,
              .descs = (USBDescOther[]){{.data = (uint8_t[]){9, 0x21, 0x11, 1, 0, 1, 0x22,
                                                             sizeof(gamepad_report), 0}}},
              .bNumEndpoints = 1,
              .eps = (USBDescEndpoint[]){{.bEndpointAddress = 0x81,
                                          .bmAttributes = 3,
                                          .wMaxPacketSize = 16,
                                          .bInterval = 4}}}}}}};
static const USBDesc gamepad_desc = {.id = {.idVendor = 0x46f4,
                                        .idProduct = 0x4751,
                                        .bcdDevice = 0x0100,
                                        .iManufacturer = 1,
                                        .iProduct = 2,
                                        .iSerialNumber = 3},
                                 .full = &gamepad_dev,
                                 .str = pad_strings};

static void pad_ready(GhPad *s)
{
    s->dirty = true;
    if (s->parent_obj.configuration) {
        usb_wakeup(usb_ep_get(&s->parent_obj, USB_TOKEN_IN, 1), 0);
    }
}
static void pad_neutral(GhPad *s)
{
    memset(s->current, 0, sizeof(s->current));
    if (s->gamepad) {
        s->current[2] = 8; /* D-pad released */
    } else if (!s->extended) {
        s->current[1] = XUSB_BYTES;
    }
    pad_ready(s);
}
static int pad_room(void *opaque)
{
    GhPad *s = opaque;
    return s->size - s->fill;
}
static void pad_read(void *opaque, const uint8_t *buf, int n)
{
    GhPad *s = opaque;
    if (n <= 0 || (size_t)n > s->size - s->fill) {
        return;
    }
    memcpy(s->pending + s->fill, buf, n);
    s->fill += n;
    if (s->fill < s->size) {
        return;
    }
    s->fill = 0;
    if (!s->gamepad && !s->extended && (s->pending[0] != 0 || s->pending[1] != XUSB_BYTES)) {
        pad_neutral(s);
        return;
    }
    memcpy(s->current, s->pending, s->size);
    pad_ready(s);
}
static void pad_event(void *opaque, QEMUChrEvent ev)
{
    GhPad *s = opaque;
    if (ev == CHR_EVENT_CLOSED || ev == CHR_EVENT_OPENED) {
        s->fill = 0;
        pad_neutral(s);
    }
}
static void pad_reset(USBDevice *dev)
{
    usb_desc_attach(dev);
    pad_neutral(GH_PAD(dev));
}
static void pad_control(USBDevice *dev, USBPacket *p, int request, int value, int index,
                        int len, uint8_t *data)
{
    GhPad *s = GH_PAD(dev);
    static const uint8_t caps[XUSB_BYTES] = {0,   20,  255, 247, 255, 255, 255,
                                             255, 255, 255, 255, 255, 255, 255};
    static const uint8_t motors[8] = {0, 8};
    static const uint8_t number[4] = {1, 0, 0, 0};
    const uint8_t *reply = NULL;
    int size = 0;
    if (usb_desc_handle_control(dev, p, request, value, index, len, data) >= 0) {
        return;
    }
    if (s->extended || s->gamepad) {
        if (request == 0x8106 && value == 0x2200) {
            reply = s->gamepad ? gamepad_report : raw_report;
            size = s->gamepad ? sizeof(gamepad_report) : sizeof(raw_report);
        } else if (request == 0xa101 && value == 0x100) {
            reply = s->current;
            size = s->size;
        } else if (request == 0x210a) {
            return;
        }
    } else if (request == 0xc101 && value == 0x100) {
        reply = caps;
        size = sizeof(caps);
    } else if (request == 0xc101 && !value) {
        reply = motors;
        size = sizeof(motors);
    } else if (request == 0xc001 && !value) {
        reply = number;
        size = sizeof(number);
    }
    if (!reply) {
        p->status = USB_RET_STALL;
        return;
    }
    p->actual_length = MIN(len, size);
    memcpy(data, reply, p->actual_length);
}
static void pad_data(USBDevice *dev, USBPacket *p)
{
    GhPad *s = GH_PAD(dev);
    if (p->ep->nr == 1 && p->pid == USB_TOKEN_IN) {
        if (!s->dirty) {
            p->status = USB_RET_NAK;
            return;
        }
        usb_packet_copy(p, s->current, MIN(p->iov.size, s->size));
        s->dirty = false;
        return;
    }
    if (!s->gamepad && !s->extended && p->ep->nr == 1 && p->pid == USB_TOKEN_OUT && p->iov.size <= 32) {
        uint8_t discard[32];
        usb_packet_copy(p, discard, p->iov.size);
        return;
    }
    p->status = USB_RET_STALL;
}
static void pad_realize(USBDevice *dev, Error **errp)
{
    GhPad *s = GH_PAD(dev);
    if (!qemu_chr_fe_backend_connected(&s->ch)) {
        error_setg(errp, "A controller requires a chardev");
        return;
    }
    if (s->gamepad && s->extended) {
        error_setg(errp, "Extended reports require a separate controller");
        return;
    }
    if (s->gamepad) {
        s->size = GAMEPAD_BYTES;
        dev->usb_desc = &gamepad_desc;
    } else {
        s->size = s->extended ? HID_BYTES : XUSB_BYTES;
        dev->usb_desc = s->extended ? &raw_desc : &pad_desc;
    }
    usb_desc_create_serial(dev);
    usb_desc_init(dev);
    pad_neutral(s);
    qemu_chr_fe_set_handlers(&s->ch, pad_room, pad_read, pad_event, NULL, s, NULL, true);
}
static void pad_unrealize(USBDevice *dev)
{
    GhPad *s = GH_PAD(dev);
    qemu_chr_fe_set_handlers(&s->ch, NULL, NULL, NULL, NULL, NULL, NULL, false);
}
static const VMStateDescription pad_vmstate = {.name = TYPE_GH_PAD, .unmigratable = true};
static const Property pad_props[] = {
    DEFINE_PROP_CHR("chardev", GhPad, ch),
    DEFINE_PROP_BOOL("extended", GhPad, extended, false)};
static void pad_class(ObjectClass *oc, const void *data)
{
    DeviceClass *dc = DEVICE_CLASS(oc);
    USBDeviceClass *uc = USB_DEVICE_CLASS(oc);
    dc->vmsd = &pad_vmstate;
    device_class_set_props(dc, pad_props);
    uc->product_desc = "USB Controller";
    uc->usb_desc = &pad_desc;
    uc->realize = pad_realize;
    uc->unrealize = pad_unrealize;
    uc->handle_reset = pad_reset;
    uc->handle_attach = pad_reset;
    uc->handle_control = pad_control;
    uc->handle_data = pad_data;
}
static const TypeInfo pad_type = {.name = TYPE_GH_PAD,
                                  .parent = TYPE_USB_DEVICE,
                                  .instance_size = sizeof(GhPad),
                                  .class_init = pad_class};
static void gamepad_init(Object *obj)
{
    GH_PAD(obj)->gamepad = true;
}

static const TypeInfo gamepad_type = {
    .name = "guesthouse-usb-hid-pad",
    .parent = TYPE_GH_PAD,
    .instance_init = gamepad_init,
};

static void pad_register(void)
{
    type_register_static(&pad_type);
    type_register_static(&gamepad_type);
}
type_init(pad_register)
