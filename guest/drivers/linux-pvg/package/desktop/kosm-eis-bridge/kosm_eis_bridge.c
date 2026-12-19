/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * Optional KWin EIS (libei) DirectWire guest bridge consuming 16-byte
 * KosmInputEvent binary records from a virtio-serial port and emitting
 * atomic move+click (ButtonAt) EIS frames into KWin Wayland.
 *
 * Primary input remains virtio-input-pci + guesthouse-input-ring in QEMU;
 * this bridge is opt-in for KWin Wayland sessions.
 */

#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#ifdef KOSM_EIS_WITH_LIBEI
#include <libei.h>
#endif

#define KOSM_INPUT_ABS_MAX       32767
#define KOSM_INPUT_MAX_REL       10000
#define KOSM_INPUT_MAX_WHEEL     64
#define KOSM_INPUT_MAX_KEYCODE   0x2ffu

#define KOSM_INPUT_FLAG_SYNC        (1u << 0)
#define KOSM_INPUT_FLAG_NO_COALESCE (1u << 1)

enum {
    KOSM_INPUT_NOP            = 0,
    KOSM_INPUT_KEY            = 1,
    KOSM_INPUT_BTN            = 2,
    KOSM_INPUT_REL            = 3,
    KOSM_INPUT_ABS            = 4,
    KOSM_INPUT_WHEEL          = 5,
    KOSM_INPUT_POINTER_TARGET = 6,
    KOSM_INPUT_SYNC           = 7,
    KOSM_INPUT_REL_XY         = 8,
    KOSM_INPUT_ABS_XY         = 9,
};

enum {
    KOSM_BTN_LEFT   = 0,
    KOSM_BTN_MIDDLE = 1,
    KOSM_BTN_RIGHT  = 2,
    KOSM_BTN_SIDE   = 5,
    KOSM_BTN_EXTRA  = 6,
};

/* Linux evdev mouse button codes (linux/input-event-codes.h) */
#define LINUX_BTN_LEFT   0x110u
#define LINUX_BTN_RIGHT  0x111u
#define LINUX_BTN_MIDDLE 0x112u
#define LINUX_BTN_SIDE   0x113u
#define LINUX_BTN_EXTRA  0x114u

typedef struct KosmInputEvent {
    uint8_t  kind;
    uint8_t  flags;
    uint16_t pad;
    uint32_t code;
    int32_t  value;
    uint32_t seq_or_ts;
} KosmInputEvent;

_Static_assert(sizeof(KosmInputEvent) == 16, "KosmInputEvent must be 16 bytes");

typedef struct KosmRegion {
    double x;
    double y;
    double width;
    double height;
} KosmRegion;

typedef struct KosmEisSink {
    void *ctx;
    void (*emit_abs)(void *ctx, double x, double y);
    void (*emit_rel)(void *ctx, double dx, double dy);
    void (*emit_button)(void *ctx, uint32_t linux_btn, bool down);
    void (*emit_button_at)(void *ctx, double x, double y, uint32_t linux_btn, bool down);
    void (*emit_wheel)(void *ctx, double dx, double dy);
    void (*emit_key)(void *ctx, uint32_t linux_key, bool down);
} KosmEisSink;

typedef struct KosmEisDecoder {
    KosmRegion region;
    KosmEisSink sink;
    bool have_abs;
    uint32_t abs_x;
    uint32_t abs_y;
    bool have_rel;
    int64_t rel_dx;
    int64_t rel_dy;
} KosmEisDecoder;

static int32_t clamp_i32(int64_t v, int32_t lo, int32_t hi)
{
    if (v < lo) return lo;
    if (v > hi) return hi;
    return (int32_t)v;
}

static bool map_linux_button(uint32_t code, uint32_t *out_btn)
{
    switch (code) {
    case KOSM_BTN_LEFT:   *out_btn = LINUX_BTN_LEFT;   return true;
    case KOSM_BTN_MIDDLE: *out_btn = LINUX_BTN_MIDDLE; return true;
    case KOSM_BTN_RIGHT:  *out_btn = LINUX_BTN_RIGHT;  return true;
    case KOSM_BTN_SIDE:   *out_btn = LINUX_BTN_SIDE;   return true;
    case KOSM_BTN_EXTRA:  *out_btn = LINUX_BTN_EXTRA;  return true;
    default: return false;
    }
}

/* Maps [0..32767] tablet coords into a KWin EIS region, keeping the rightmost/bottommost
 * HiDPI physical pixel strictly inside [x, x + width). */
static void place_in_region(const KosmRegion *r, uint32_t ax, uint32_t ay,
                            double *out_x, double *out_y)
{
    double fx = (double)(ax > KOSM_INPUT_ABS_MAX ? KOSM_INPUT_ABS_MAX : ax) /
                (double)KOSM_INPUT_ABS_MAX;
    double fy = (double)(ay > KOSM_INPUT_ABS_MAX ? KOSM_INPUT_ABS_MAX : ay) /
                (double)KOSM_INPUT_ABS_MAX;
    double max_dx = (r->width > 0.01) ? (r->width - 0.01) : 0.0;
    double max_dy = (r->height > 0.01) ? (r->height - 0.01) : 0.0;
    double dx = fx * r->width;
    double dy = fy * r->height;
    if (dx > max_dx) dx = max_dx;
    if (dy > max_dy) dy = max_dy;
    *out_x = r->x + dx;
    *out_y = r->y + dy;
}

static void decoder_flush(KosmEisDecoder *d)
{
    if (d->have_rel) {
        int32_t dx = clamp_i32(d->rel_dx, -KOSM_INPUT_MAX_REL, KOSM_INPUT_MAX_REL);
        int32_t dy = clamp_i32(d->rel_dy, -KOSM_INPUT_MAX_REL, KOSM_INPUT_MAX_REL);
        d->have_rel = false;
        d->rel_dx = 0;
        d->rel_dy = 0;
        if ((dx != 0 || dy != 0) && d->sink.emit_rel) {
            d->sink.emit_rel(d->sink.ctx, (double)dx, (double)dy);
        }
    }
    if (d->have_abs) {
        double rx, ry;
        place_in_region(&d->region, d->abs_x, d->abs_y, &rx, &ry);
        d->have_abs = false;
        if (d->sink.emit_abs) {
            d->sink.emit_abs(d->sink.ctx, rx, ry);
        }
    }
}

static void decoder_push(KosmEisDecoder *d, const KosmInputEvent *ev)
{
    switch (ev->kind) {
    case KOSM_INPUT_NOP:
    case KOSM_INPUT_POINTER_TARGET:
        return;

    case KOSM_INPUT_ABS_XY:
        if (d->have_rel) {
            decoder_flush(d);
        }
        d->abs_x = ev->code <= KOSM_INPUT_ABS_MAX ? ev->code : KOSM_INPUT_ABS_MAX;
        d->abs_y = (uint32_t)clamp_i32(ev->value, 0, KOSM_INPUT_ABS_MAX);
        d->have_abs = true;
        if (ev->flags & KOSM_INPUT_FLAG_NO_COALESCE) {
            decoder_flush(d);
        }
        return;

    case KOSM_INPUT_REL_XY: {
        if (d->have_abs) {
            decoder_flush(d);
        }
        int32_t dx = clamp_i32((int32_t)ev->code, -KOSM_INPUT_MAX_REL, KOSM_INPUT_MAX_REL);
        int32_t dy = clamp_i32(ev->value, -KOSM_INPUT_MAX_REL, KOSM_INPUT_MAX_REL);
        d->rel_dx = clamp_i32(d->rel_dx + dx, -KOSM_INPUT_MAX_REL, KOSM_INPUT_MAX_REL);
        d->rel_dy = clamp_i32(d->rel_dy + dy, -KOSM_INPUT_MAX_REL, KOSM_INPUT_MAX_REL);
        d->have_rel = true;
        if (ev->flags & KOSM_INPUT_FLAG_NO_COALESCE) {
            decoder_flush(d);
        }
        return;
    }

    case KOSM_INPUT_BTN: {
        uint32_t linux_btn = 0;
        if (!map_linux_button(ev->code, &linux_btn)) {
            return;
        }
        /* Atomic ButtonAt: combine pending absolute move + button into one EIS frame. */
        if (d->have_abs && d->sink.emit_button_at) {
            double rx, ry;
            place_in_region(&d->region, d->abs_x, d->abs_y, &rx, &ry);
            d->have_abs = false;
            d->sink.emit_button_at(d->sink.ctx, rx, ry, linux_btn, ev->value != 0);
            return;
        }
        decoder_flush(d);
        if (d->sink.emit_button) {
            d->sink.emit_button(d->sink.ctx, linux_btn, ev->value != 0);
        }
        return;
    }

    case KOSM_INPUT_WHEEL: {
        int32_t n = clamp_i32(ev->value, -KOSM_INPUT_MAX_WHEEL, KOSM_INPUT_MAX_WHEEL);
        decoder_flush(d);
        if (n == 0 || !d->sink.emit_wheel) {
            return;
        }
        /* libei / Wayland: positive dy scrolls down, positive dx scrolls right. */
        if (ev->code == 0) {
            d->sink.emit_wheel(d->sink.ctx, 0.0, (double)(-n) * 15.0);
        } else if (ev->code == 1) {
            d->sink.emit_wheel(d->sink.ctx, (double)n * 15.0, 0.0);
        }
        return;
    }

    case KOSM_INPUT_KEY:
        decoder_flush(d);
        if (ev->code > 0 && ev->code <= KOSM_INPUT_MAX_KEYCODE && d->sink.emit_key) {
            d->sink.emit_key(d->sink.ctx, ev->code, ev->value != 0);
        }
        return;

    case KOSM_INPUT_SYNC:
        decoder_flush(d);
        return;

    default:
        return;
    }
}

static void decoder_feed_batch(KosmEisDecoder *d, const KosmInputEvent *events, size_t count)
{
    for (size_t i = 0; i < count; i++) {
        decoder_push(d, &events[i]);
    }
    decoder_flush(d);
}

#ifdef KOSM_EIS_SELFTEST

typedef struct TestLog {
    int abs_count;
    int rel_count;
    int btn_count;
    int btn_at_count;
    int wheel_count;
    int key_count;
    double last_x, last_y;
    double sum_dx, sum_dy;
    uint32_t last_btn;
    bool last_btn_down;
    uint32_t last_key;
} TestLog;

static void on_abs(void *ctx, double x, double y) {
    TestLog *l = (TestLog *)ctx;
    l->abs_count++;
    l->last_x = x;
    l->last_y = y;
}
static void on_rel(void *ctx, double dx, double dy) {
    TestLog *l = (TestLog *)ctx;
    l->rel_count++;
    l->sum_dx += dx;
    l->sum_dy += dy;
}
static void on_btn(void *ctx, uint32_t btn, bool down) {
    TestLog *l = (TestLog *)ctx;
    l->btn_count++;
    l->last_btn = btn;
    l->last_btn_down = down;
}
static void on_btn_at(void *ctx, double x, double y, uint32_t btn, bool down) {
    TestLog *l = (TestLog *)ctx;
    l->btn_at_count++;
    l->last_x = x;
    l->last_y = y;
    l->last_btn = btn;
    l->last_btn_down = down;
}
static void on_wheel(void *ctx, double dx, double dy) {
    TestLog *l = (TestLog *)ctx;
    l->wheel_count++;
    l->sum_dx += dx;
    l->sum_dy += dy;
}
static void on_key(void *ctx, uint32_t key, bool down) {
    TestLog *l = (TestLog *)ctx;
    (void)down;
    l->key_count++;
    l->last_key = key;
}

int main(void)
{
    TestLog log = { 0 };
    KosmEisDecoder dec = {
        .region = { .x = 0.0, .y = 0.0, .width = 1920.0, .height = 1080.0 },
        .sink = {
            .ctx = &log,
            .emit_abs = on_abs,
            .emit_rel = on_rel,
            .emit_button = on_btn,
            .emit_button_at = on_btn_at,
            .emit_wheel = on_wheel,
            .emit_key = on_key,
        },
    };

    /* 1. Coalesced ABS_XY + BTN merges into a single atomic ButtonAt frame. */
    KosmInputEvent batch1[] = {
        { .kind = KOSM_INPUT_ABS_XY, .flags = KOSM_INPUT_FLAG_SYNC, .code = 1000, .value = 2000 },
        { .kind = KOSM_INPUT_ABS_XY, .flags = KOSM_INPUT_FLAG_SYNC, .code = 32767, .value = 32767 },
        { .kind = KOSM_INPUT_BTN, .flags = KOSM_INPUT_FLAG_SYNC, .code = KOSM_BTN_LEFT, .value = 1 },
    };
    decoder_feed_batch(&dec, batch1, sizeof(batch1) / sizeof(batch1[0]));
    if (log.abs_count != 0 || log.btn_count != 0 || log.btn_at_count != 1 ||
        log.last_btn != LINUX_BTN_LEFT || !log.last_btn_down ||
        !(log.last_x > 1919.9 && log.last_x < 1920.0) ||
        !(log.last_y > 1079.9 && log.last_y < 1080.0)) {
        fprintf(stderr, "FAIL: atomic ButtonAt check failed\n");
        return 1;
    }

    /* 2. Coalesced REL_XY preserves total delta and flushes before KEY. */
    KosmInputEvent batch2[] = {
        { .kind = KOSM_INPUT_REL_XY, .code = (uint32_t)5, .value = -3 },
        { .kind = KOSM_INPUT_REL_XY, .code = (uint32_t)-2, .value = 7 },
        { .kind = KOSM_INPUT_KEY, .code = 30, .value = 1 },
        { .kind = KOSM_INPUT_WHEEL, .code = 0, .value = 2 },
        /* Malformed events must be ignored safely. */
        { .kind = 250, .code = 999999, .value = -999999 },
        { .kind = KOSM_INPUT_BTN, .code = 99, .value = 1 },
    };
    decoder_feed_batch(&dec, batch2, sizeof(batch2) / sizeof(batch2[0]));
    if (log.rel_count != 1 || log.key_count != 1 || log.last_key != 30 ||
        log.wheel_count != 1 || fabs(log.sum_dx - 3.0) > 1e-6 ||
        fabs(log.sum_dy - (4.0 - 30.0)) > 1e-6) {
        fprintf(stderr, "FAIL: rel/key/wheel/malformed check failed\n");
        return 2;
    }

    printf("kosm-eis-bridge selftest: PASS (atomic ButtonAt + coalescing + malformed guards)\n");
    return 0;
}

#else

int main(int argc, char **argv)
{
    const char *port = (argc > 1) ? argv[1] : "/dev/virtio-ports/com.ruxn.guesthouse.input";
    int fd = open(port, O_RDONLY | O_CLOEXEC);
    if (fd < 0) {
        fprintf(stderr, "kosm-eis-bridge: cannot open %s: %s\n", port, strerror(errno));
        return 1;
    }
#ifndef KOSM_EIS_WITH_LIBEI
    fprintf(stderr,
            "kosm-eis-bridge: built without -DKOSM_EIS_WITH_LIBEI; "
            "draining %s in dry-run validation mode\n",
            port);
#endif
    KosmEisDecoder dec = {
        .region = { .x = 0.0, .y = 0.0, .width = 1920.0, .height = 1080.0 },
    };
    uint8_t buf[64 * sizeof(KosmInputEvent)];
    size_t carry = 0;

    for (;;) {
        ssize_t n = read(fd, buf + carry, sizeof(buf) - carry);
        if (n < 0) {
            if (errno == EINTR) continue;
            perror("kosm-eis-bridge: read");
            break;
        }
        if (n == 0) {
            break;
        }
        size_t total = carry + (size_t)n;
        size_t full = total / sizeof(KosmInputEvent);
        if (full > 0) {
            KosmInputEvent evs[64];
            memcpy(evs, buf, full * sizeof(KosmInputEvent));
            decoder_feed_batch(&dec, evs, full);
        }
        carry = total % sizeof(KosmInputEvent);
        if (carry > 0) {
            memmove(buf, buf + full * sizeof(KosmInputEvent), carry);
        }
    }

    close(fd);
    return 0;
}

#endif
