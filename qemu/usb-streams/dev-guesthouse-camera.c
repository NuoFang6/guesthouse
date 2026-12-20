/*
 * High-speed UVC camera. The local relay supplies complete,
 * tightly packed 1280x720 MJPEG frames over its private socket.
 * SPDX-License-Identifier: GPL-2.0-or-later
 */
#include "qemu/osdep.h"
#include "qemu/module.h"
#include "qemu/bswap.h"
#include "qemu/timer.h"
#include "qapi/error.h"
#include "hw/core/qdev-properties-system.h"
#include "hw/usb/usb.h"
#include "chardev/char-fe.h"
#include "migration/vmstate.h"
#include "desc.h"
#include "guesthouse-capture.h"

#define TYPE_GUESTHOUSE_CAMERA "guesthouse-usb-camera"
OBJECT_DECLARE_SIMPLE_TYPE(GuesthouseCamera, GUESTHOUSE_CAMERA)

#define WIDTH 1280
#define HEIGHT 720
#define FRAME_BYTES (600 * 1024)
#define FRAME_INTERVAL 333333   /* UVC units */
#define FRAME_BIT_RATE (FRAME_BYTES * 8 * 30)
/* One high-speed payload, including the two-byte UVC header. The USB
 * descriptor encodes two *additional* 1024-byte transactions. */
#define HS_PACKET_SIZE (1024 | (2 << 11))
#define PACKET_BYTES (3 * 1024)
#define PROBE_LEN 26            /* UVC 1.0; one compressed format */

#define UVC_SET_CUR 0x01
#define UVC_GET_CUR 0x81
#define UVC_GET_MIN 0x82
#define UVC_GET_MAX 0x83
#define UVC_GET_RES 0x84
#define UVC_GET_LEN 0x85
#define UVC_GET_INFO 0x86
#define UVC_GET_DEF 0x87
#define UVC_VS_PROBE 0x0100
#define UVC_VS_COMMIT 0x0200
#define UVC_VC_REQUEST_ERROR 0x0200

#define LE16_BYTES(x) ((x) & 255), (((x) >> 8) & 255)
#define LE32_BYTES(x) LE16_BYTES(x), LE16_BYTES((x) >> 16)

struct GuesthouseCamera {
    USBDevice parent_obj;
    GuesthouseCapture capture;
    bool discard;
    uint8_t *receiving, *latest, *sending;
    size_t received, sent, send_bytes, latest_bytes, incoming;
    bool ready, streaming;
    uint8_t fid, request_error;
};

static const USBDescStrings camera_strings = {
    [1] = "Guesthouse",
    [2] = "Guesthouse Camera",
    [3] = "1",
};

static const USBDescIface camera_ifaces[] = {
    {
        .bInterfaceNumber = 0,
        .bInterfaceClass = 0x0e,
        .bInterfaceSubClass = 1, /* video control */
        .ndesc = 3,
        .descs = (USBDescOther[]) {
            /* UVC 1.0, 40 class bytes, 48 MHz clock, streaming interface 1. */
            { .data = (uint8_t[]){13, USB_DT_CS_INTERFACE, 1, 0, 1, 40, 0,
                                   LE32_BYTES(48000000), 1, 1} },
            /* Camera terminal 1, no programmable controls. */
            { .data = (uint8_t[]){18, USB_DT_CS_INTERFACE, 2, 1, 1, 2, 0, 0,
                                   0, 0, 0, 0, 0, 0, 3, 0, 0, 0} },
            /* Output terminal 2 (streaming), connected to camera terminal 1. */
            { .data = (uint8_t[]){9, USB_DT_CS_INTERFACE, 3, 2, 1, 1, 0, 1, 0} },
        },
    }, {
        .bInterfaceNumber = 1,
        .bInterfaceClass = 0x0e,
        .bInterfaceSubClass = 2,
        .ndesc = 4,
        .descs = (USBDescOther[]) {
            /* One format, 61 class bytes, isochronous IN 1, terminal 2. */
            { .data = (uint8_t[]){14, USB_DT_CS_INTERFACE, 1, 1, 61, 0, 0x81,
                                   0, 2, 0, 0, 0, 1, 0} },
            { .data = (uint8_t[]){11, USB_DT_CS_INTERFACE, 6, 1, 1, 0, 1, 0, 0, 0, 0} },
            { .data = (uint8_t[]){30, USB_DT_CS_INTERFACE, 7, 1, 1,
                                   LE16_BYTES(WIDTH), LE16_BYTES(HEIGHT),
                                   LE32_BYTES(FRAME_BIT_RATE), LE32_BYTES(FRAME_BIT_RATE),
                                   LE32_BYTES(FRAME_BYTES), LE32_BYTES(FRAME_INTERVAL),
                                   1, LE32_BYTES(FRAME_INTERVAL)} },
            { .data = (uint8_t[]){6, USB_DT_CS_INTERFACE, 13, 1, 1, 4} },
        },
    }, {
        .bInterfaceNumber = 1,
        .bAlternateSetting = 1,
        .bInterfaceClass = 0x0e,
        .bInterfaceSubClass = 2,
        .bNumEndpoints = 1,
        .eps = (USBDescEndpoint[]) {{
            .bEndpointAddress = USB_DIR_IN | 1,
            .bmAttributes = USB_ENDPOINT_XFER_ISOC | (1 << 2), /* asynchronous */
            .wMaxPacketSize = HS_PACKET_SIZE,
            .bInterval = 1,
        }},
    },
};

static const USBDescDevice camera_device = {
    .bcdUSB = 0x0200,
    .bDeviceClass = 0xef, .bDeviceSubClass = 2, .bDeviceProtocol = 1, /* IAD */
    .bMaxPacketSize0 = 64,
    .bNumConfigurations = 1,
    .confs = (USBDescConfig[]) {{
        .bConfigurationValue = 1,
        .bNumInterfaces = 2,
        .bmAttributes = USB_CFG_ATT_ONE,
        .bMaxPower = 50,
        .nif_groups = 1,
        .if_groups = (USBDescIfaceAssoc[]) {{
            .bFirstInterface = 0, .bInterfaceCount = 2,
            .bFunctionClass = 0x0e, .bFunctionSubClass = 3,
            .iFunction = 2,
            .nif = ARRAY_SIZE(camera_ifaces),
            .ifs = camera_ifaces,
        }},
    }},
};

static const USBDesc camera_desc = {
    .id = {
        .idVendor = 0x46f4,
        .idProduct = 0x4756,
        .bcdDevice = 0x0100,
        .iManufacturer = 1, .iProduct = 2, .iSerialNumber = 3,
    },

    .high = &camera_device,
    .str = camera_strings,
};

/* Never block capture on the guest. The newest complete frame waits for the
 * next frame boundary; neither a short socket read nor a slow guest can tear
 * the image currently being delivered. */
static int camera_can_read(void *opaque)
{
    return 65536;
}

static void camera_read(void *opaque, const uint8_t *buf, int size)
{
    GuesthouseCamera *s = opaque;
    /* Four byte little-endian frame size, then original MJPEG payload. */
    while (size > 0) {
        size_t goal = s->incoming ? s->incoming : 4;
        size_t n = MIN((size_t)size, goal - s->received);
        memcpy(s->receiving + s->received, buf, n);
        if (!s->capture.active) {
            s->discard = true;
        }
        s->received += n;
        buf += n;
        size -= n;
        if (s->received != goal) {
            continue;
        }
        s->received = 0;
        if (!s->incoming) {
            uint32_t len = ldl_le_p(s->receiving);
            if (len < 4 || len > FRAME_BYTES) {
                qemu_chr_fe_disconnect(&s->capture.input);
                return;
            }
            s->incoming = len;
            continue;
        }
        s->incoming = 0;
        if (!s->discard && s->receiving[0] == 0xff && s->receiving[1] == 0xd8 &&
            s->receiving[goal - 2] == 0xff && s->receiving[goal - 1] == 0xd9) {
            uint8_t *spare = s->latest;
            s->latest = s->receiving;
            s->receiving = spare;
            s->latest_bytes = goal;
            s->ready = true;
        }
        s->discard = false;
    }
}

static void camera_stream_reset(GuesthouseCamera *s)
{
    /* Discard a partial frame but keep framing on the same stream. */
    s->discard = s->received != 0 || s->incoming != 0;
    s->ready = s->streaming = false;
    s->sent = 0;
}

static void camera_event(void *opaque, QEMUChrEvent event)
{
    GuesthouseCamera *s = opaque;
    if (event == CHR_EVENT_CLOSED || event == CHR_EVENT_OPENED) {
        s->received = s->incoming = 0;
        camera_stream_reset(s);
        if (event == CHR_EVENT_OPENED) {
            capture_notify(&s->capture);
        }
    }
}

static void camera_reply(USBPacket *p, uint8_t *data, int length,
                         const uint8_t *value, unsigned size)
{
    p->actual_length = MIN((unsigned)length, size);
    memcpy(data, value, p->actual_length);
}

static void camera_reset(USBDevice *dev)
{
    GuesthouseCamera *s = GUESTHOUSE_CAMERA(dev);

    usb_desc_attach(dev);
    camera_stream_reset(s);
    capture_set_active(&s->capture, false);
}

static void camera_control(USBDevice *dev, USBPacket *p, int request, int value,
                           int index, int length, uint8_t *data)
{
    GuesthouseCamera *s = GUESTHOUSE_CAMERA(dev);
    uint8_t reply[PROBE_LEN] = {0};

    if (capture_product(&s->capture, p, request, value, length, data)) {
        return;
    }
    if (usb_desc_handle_control(dev, p, request, value, index, length, data) >= 0) {
        /* SET_CONFIGURATION(0) clears the altsetting without a callback. */
        if (request == (DeviceOutRequest | USB_REQ_SET_CONFIGURATION) && !value) {
            camera_stream_reset(s);
            capture_set_active(&s->capture, false);
        }
        return;
    }
    if (index == 0 && value == UVC_VC_REQUEST_ERROR) {
        if (request == (ClassInterfaceRequest | UVC_GET_CUR)) {
            reply[0] = s->request_error;
            s->request_error = 0;
            camera_reply(p, data, length, reply, 1);
            return;
        }
        if (request == (ClassInterfaceRequest | UVC_GET_INFO)) {
            reply[0] = 1;
            camera_reply(p, data, length, reply, 1);
            return;
        }
    }
    if (index == 1 && (value == UVC_VS_PROBE || value == UVC_VS_COMMIT)) {
        switch (request) {
        case ClassInterfaceOutRequest | UVC_SET_CUR:
            /* The only negotiable profile is the fixed descriptor profile.
             * PROBE answers with it even when the host asks for another rate. */
            if (length >= PROBE_LEN &&
                (value == UVC_VS_PROBE || (data[2] == 1 && data[3] == 1))) {
                return;
            }
            break;
        case ClassInterfaceRequest | UVC_GET_LEN:
            stw_le_p(reply, PROBE_LEN);
            camera_reply(p, data, length, reply, 2);
            return;
        case ClassInterfaceRequest | UVC_GET_INFO:
            reply[0] = 3;
            camera_reply(p, data, length, reply, 1);
            return;
        case ClassInterfaceRequest | UVC_GET_RES:
            camera_reply(p, data, length, reply, sizeof(reply));
            return;
        case ClassInterfaceRequest | UVC_GET_MIN:
        case ClassInterfaceRequest | UVC_GET_MAX:
        case ClassInterfaceRequest | UVC_GET_DEF:
        case ClassInterfaceRequest | UVC_GET_CUR:
            stw_le_p(reply, 1); /* frame interval fixed */
            reply[2] = reply[3] = 1;
            stl_le_p(reply + 4, FRAME_INTERVAL);
            stl_le_p(reply + 18, FRAME_BYTES);
            stl_le_p(reply + 22, PACKET_BYTES);
            camera_reply(p, data, length, reply, sizeof(reply));
            return;
        }
    }
    s->request_error = 0x07; /* invalid request */
    p->status = USB_RET_STALL;
}

static void camera_set_interface(USBDevice *dev, int iface, int old, int alt)
{
    GuesthouseCamera *s = GUESTHOUSE_CAMERA(dev);

    if (iface == 1) {
        camera_stream_reset(s);
        capture_set_active(&s->capture, alt == 1);
    }
}

static void camera_data(USBDevice *dev, USBPacket *p)
{
    GuesthouseCamera *s = GUESTHOUSE_CAMERA(dev);
    if (p->pid != USB_TOKEN_IN || p->ep->nr != 1 || dev->altsetting[1] != 1) {
        p->status = USB_RET_STALL;
        return;
    }

    size_t capacity = MIN((size_t)PACKET_BYTES, p->iov.size);
    if (capacity <= 2) {
        return;
    }
    if (!s->streaming) {
        /* The negotiated camera rate already gates production.
         * Only a newly completed frame can be sent. */
        if (!s->ready) {
            return;
        }
        uint8_t *spare = s->sending;
        s->sending = s->latest;
        s->send_bytes = s->latest_bytes;
        s->latest = spare;
        s->ready = false;
        s->streaming = true;
        s->fid ^= 1;
        s->sent = 0;
    }

    size_t bytes = s->send_bytes;
    size_t n = MIN(capacity - 2, bytes - s->sent);
    uint8_t header[2] = {2, 0x80 | s->fid}; /* EOH, frame identifier */
    if (s->sent + n == bytes) {
        header[1] |= 2; /* EOF */
        s->streaming = false;
    }
    usb_packet_copy(p, header, sizeof(header));
    usb_packet_copy(p, s->sending + s->sent, n);
    s->sent += n;
}

static void camera_realize(USBDevice *dev, Error **errp)
{
    GuesthouseCamera *s = GUESTHOUSE_CAMERA(dev);
    if (!capture_init(&s->capture, errp)) {
        return;
    }
    usb_desc_create_serial(dev);
    usb_desc_init(dev);
    s->receiving = g_malloc(FRAME_BYTES);
    s->latest = g_malloc(FRAME_BYTES);
    s->sending = g_malloc(FRAME_BYTES);
    qemu_chr_fe_set_handlers(&s->capture.input, camera_can_read, camera_read,
                             camera_event, NULL, s, NULL, true);
}

static void camera_unrealize(USBDevice *dev)
{
    GuesthouseCamera *s = GUESTHOUSE_CAMERA(dev);
    capture_set_active(&s->capture, false);
    qemu_chr_fe_set_handlers(&s->capture.input, NULL, NULL, NULL,
                             NULL, NULL, NULL, false);
    g_free(s->receiving);
    g_free(s->latest);
    g_free(s->sending);
}

static const VMStateDescription camera_vmstate = {
    .name = TYPE_GUESTHOUSE_CAMERA,
    .unmigratable = true,
};

static const Property camera_properties[] = {
    DEFINE_PROP_CHR("chardev", GuesthouseCamera, capture.input),
    DEFINE_PROP_STRING("product-name", GuesthouseCamera, capture.product_name),
};

static void camera_class_init(ObjectClass *oc, const void *data)
{
    DeviceClass *dc = DEVICE_CLASS(oc);
    USBDeviceClass *uc = USB_DEVICE_CLASS(oc);

    dc->vmsd = &camera_vmstate;
    device_class_set_props(dc, camera_properties);
    set_bit(DEVICE_CATEGORY_DISPLAY, dc->categories);
    uc->product_desc = "Guesthouse Camera";
    uc->usb_desc = &camera_desc;
    uc->realize = camera_realize;
    uc->unrealize = camera_unrealize;
    uc->handle_attach = camera_reset;
    uc->handle_reset = camera_reset;
    uc->handle_control = camera_control;
    uc->handle_data = camera_data;
    uc->set_interface = camera_set_interface;
}

static const TypeInfo camera_type = {
    .name = TYPE_GUESTHOUSE_CAMERA,
    .parent = TYPE_USB_DEVICE,
    .instance_size = sizeof(GuesthouseCamera),
    .class_init = camera_class_init,
};

static void camera_register(void)
{
    type_register_static(&camera_type);
}
type_init(camera_register)
