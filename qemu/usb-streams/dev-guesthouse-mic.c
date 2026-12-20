/*
 * Guesthouse USB Audio Class 1 microphone.
 * SPDX-License-Identifier: GPL-2.0-or-later
 */
#include "qemu/osdep.h"
#include "qemu/module.h"
#include "qemu/fifo8.h"
#include "qapi/error.h"
#include "hw/core/qdev-properties-system.h"
#include "hw/usb/usb.h"
#include "chardev/char-fe.h"
#include "migration/vmstate.h"
#include "desc.h"
#include "guesthouse-capture.h"

#define TYPE_GUESTHOUSE_MIC "guesthouse-usb-mic"
OBJECT_DECLARE_SIMPLE_TYPE(GuesthouseMic, GUESTHOUSE_MIC)

/* Full-speed synchronous endpoint: 48 little-endian 16-bit samples per ms. */
#define PACKET_BYTES 96
#define FIFO_BYTES (64 * PACKET_BYTES)

struct GuesthouseMic {
    USBDevice parent_obj;
    GuesthouseCapture capture;
    bool discard;
    Fifo8 pcm;
};

static const USBDescStrings mic_strings = {
    [1] = "Guesthouse",
    [2] = "Guesthouse Microphone",
    [3] = "1",
};

static const USBDescIface mic_ifaces[] = {
    {
        .bInterfaceNumber = 0,
        .bInterfaceClass = USB_CLASS_AUDIO,
        .bInterfaceSubClass = USB_SUBCLASS_AUDIO_CONTROL,
        .ndesc = 3,
        .descs = (USBDescOther[]) {
            /* UAC 1.0 header, 30 class bytes, streaming on interface 1. */
            { .data = (uint8_t[]){9, USB_DT_CS_INTERFACE, 1, 0, 1, 30, 0, 1, 1} },
            /* Input terminal 1: generic microphone (0x0201), one channel. */
            { .data = (uint8_t[]){12, USB_DT_CS_INTERFACE, 2, 1, 1, 2, 0, 1, 0, 0, 0, 0} },
            /* Output terminal 2: USB streaming (0x0101), sourced from 1. */
            { .data = (uint8_t[]){9, USB_DT_CS_INTERFACE, 3, 2, 1, 1, 0, 1, 0} },
        },
    }, {
        .bInterfaceNumber = 1,
        .bInterfaceClass = USB_CLASS_AUDIO,
        .bInterfaceSubClass = USB_SUBCLASS_AUDIO_STREAMING,
    }, {
        .bInterfaceNumber = 1,
        .bAlternateSetting = 1,
        .bInterfaceClass = USB_CLASS_AUDIO,
        .bInterfaceSubClass = USB_SUBCLASS_AUDIO_STREAMING,
        .ndesc = 2,
        .descs = (USBDescOther[]) {
            /* Terminal link 2, format PCM. */
            { .data = (uint8_t[]){7, USB_DT_CS_INTERFACE, 1, 2, 0, 1, 0} },
            /* Type I: mono, two-byte subframes, 16 bits, one rate (48000). */
            { .data = (uint8_t[]){11, USB_DT_CS_INTERFACE, 2, 1, 1, 2, 16, 1,
                                   0x80, 0xbb, 0} },
        },
        .bNumEndpoints = 1,
        .eps = (USBDescEndpoint[]) {{
            .bEndpointAddress = USB_DIR_IN | 1,
            .bmAttributes = 0x0d,  /* isochronous, synchronous, data */
            .wMaxPacketSize = PACKET_BYTES,
            .bInterval = 1,
            .is_audio = 1,
            .extra = (uint8_t[]){7, USB_DT_CS_ENDPOINT, 1, 0, 0, 0, 0},
        }},
    },
};

static const USBDescDevice mic_device = {
    .bcdUSB = 0x0100,
    .bMaxPacketSize0 = 64,
    .bNumConfigurations = 1,
    .confs = (USBDescConfig[]) {{
        .bConfigurationValue = 1,
        .bNumInterfaces = 2,
        .bmAttributes = USB_CFG_ATT_ONE,
        .bMaxPower = 50,
        .nif = ARRAY_SIZE(mic_ifaces),
        .ifs = mic_ifaces,
    }},
};

static const USBDesc mic_desc = {
    .id = {
        .idVendor = 0x46f4, /* QEMU virtual USB devices */
        .idProduct = 0x474d,
        .bcdDevice = 0x0100,
        .iManufacturer = 1,
        .iProduct = 2,
        .iSerialNumber = 3,
    },
    .full = &mic_device,
    .str = mic_strings,
};

static int mic_can_read(void *opaque)
{
    /* Always drain the viewer. Keeping up to 64 ms bounds capture latency. */
    return FIFO_BYTES - 2;
}

static void mic_read(void *opaque, const uint8_t *buf, int size)
{
    GuesthouseMic *s = opaque;
    uint32_t free = fifo8_num_free(&s->pcm);

    /* Keep the byte phase of a split S16LE sample across stop/start. */
    if (!s->capture.active) {
        s->discard ^= size & 1;
        return;
    }
    if (s->discard && size) {
        s->discard = false;
        buf++;
        size--;
    }
    if (size > free) {
        fifo8_drop(&s->pcm, ROUND_UP(size - free, 2));
    }
    fifo8_push_all(&s->pcm, buf, size);
}

static void mic_flush(GuesthouseMic *s)
{
    s->discard ^= fifo8_num_used(&s->pcm) & 1;
    fifo8_reset(&s->pcm);
}

static void mic_event(void *opaque, QEMUChrEvent event)
{
    GuesthouseMic *s = opaque;
    if (event == CHR_EVENT_CLOSED || event == CHR_EVENT_OPENED) {
        fifo8_reset(&s->pcm);
        s->discard = false;
        if (event == CHR_EVENT_OPENED) {
            capture_notify(&s->capture);
        }
    }
}

static void mic_reset(USBDevice *dev)
{
    GuesthouseMic *s = GUESTHOUSE_MIC(dev);

    usb_desc_attach(dev);
    mic_flush(s);
    capture_set_active(&s->capture, false);
}

static void mic_control(USBDevice *dev, USBPacket *p, int request, int value,
                        int index, int length, uint8_t *data)
{
    GuesthouseMic *s = GUESTHOUSE_MIC(dev);

    if (capture_product(&s->capture, p, request, value, length, data)) {
        return;
    }
    if (usb_desc_handle_control(dev, p, request, value, index, length, data) >= 0) {
        /* SET_CONFIGURATION(0) clears the altsetting without a callback. */
        if (request == (DeviceOutRequest | USB_REQ_SET_CONFIGURATION) && !value) {
            mic_flush(s);
            capture_set_active(&s->capture, false);
        }
        return;
    }
    p->status = USB_RET_STALL;
}

static void mic_set_interface(USBDevice *dev, int iface, int old, int alt)
{
    GuesthouseMic *s = GUESTHOUSE_MIC(dev);
    if (iface == 1) {
        mic_flush(s);
        capture_set_active(&s->capture, alt == 1);
    }
}

static void mic_data(USBDevice *dev, USBPacket *p)
{
    GuesthouseMic *s = GUESTHOUSE_MIC(dev);
    uint8_t packet[PACKET_BYTES] = {0};
    uint32_t length = MIN(sizeof(packet), p->iov.size) & ~1u;

    if (p->pid != USB_TOKEN_IN || p->ep->nr != 1 || dev->altsetting[1] != 1) {
        p->status = USB_RET_STALL;
        return;
    }
    fifo8_pop_buf(&s->pcm, packet, MIN(length, fifo8_num_used(&s->pcm) & ~1u));
    usb_packet_copy(p, packet, length);
}

static void mic_realize(USBDevice *dev, Error **errp)
{
    GuesthouseMic *s = GUESTHOUSE_MIC(dev);
    if (!capture_init(&s->capture, errp)) {
        return;
    }
    usb_desc_create_serial(dev);
    usb_desc_init(dev);
    fifo8_create(&s->pcm, FIFO_BYTES);
    qemu_chr_fe_set_handlers(&s->capture.input, mic_can_read, mic_read,
                             mic_event, NULL, s, NULL, true);
}

static void mic_unrealize(USBDevice *dev)
{
    GuesthouseMic *s = GUESTHOUSE_MIC(dev);
    capture_set_active(&s->capture, false);
    qemu_chr_fe_set_handlers(&s->capture.input, NULL, NULL, NULL,
                             NULL, NULL, NULL, false);
    fifo8_destroy(&s->pcm);
}

static const VMStateDescription mic_vmstate = {
    .name = TYPE_GUESTHOUSE_MIC,
    .unmigratable = true,
};

static const Property mic_properties[] = {
    DEFINE_PROP_CHR("chardev", GuesthouseMic, capture.input),
    DEFINE_PROP_STRING("product-name", GuesthouseMic, capture.product_name),
};

static void mic_class_init(ObjectClass *oc, const void *data)
{
    DeviceClass *dc = DEVICE_CLASS(oc);
    USBDeviceClass *uc = USB_DEVICE_CLASS(oc);

    dc->vmsd = &mic_vmstate;
    device_class_set_props(dc, mic_properties);
    set_bit(DEVICE_CATEGORY_SOUND, dc->categories);
    uc->product_desc = "Guesthouse Microphone";
    uc->usb_desc = &mic_desc;
    uc->realize = mic_realize;
    uc->unrealize = mic_unrealize;
    uc->handle_attach = mic_reset;
    uc->handle_reset = mic_reset;
    uc->handle_control = mic_control;
    uc->handle_data = mic_data;
    uc->set_interface = mic_set_interface;
}

static const TypeInfo mic_type = {
    .name = TYPE_GUESTHOUSE_MIC,
    .parent = TYPE_USB_DEVICE,
    .instance_size = sizeof(GuesthouseMic),
    .class_init = mic_class_init,
};

static void mic_register(void)
{
    type_register_static(&mic_type);
}
type_init(mic_register)
