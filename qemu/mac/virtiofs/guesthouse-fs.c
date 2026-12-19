/* SPDX-License-Identifier: GPL-2.0-or-later */
/* Experimental macOS VirtIO-FS transport with bounded shared-memory transfer
 * ring, optional dedicated QEMU IOThread, and host-side macOS FSEvents
 * invalidation. The sandboxed child owns all filesystem operations and never
 * maps guest memory. A failed session stays closed. */
#include "qemu/osdep.h"
#include <fcntl.h>
#include <libproc.h>
#include <spawn.h>
#include <sys/mman.h>
#include "qemu/aio-wait.h"
#include "qemu/error-report.h"
#include "qemu/iov.h"
#include "qemu/main-loop.h"
#include "qemu/module.h"
#include "qemu/thread.h"
#include "qemu/timer.h"
#include "qapi/error.h"
#include "hw/core/qdev-properties.h"
#include "hw/virtio/virtio-access.h"
#include "hw/virtio/virtio-bus.h"
#include "hw/virtio/virtio-pci.h"
#include "system/iothread.h"
#include "standard-headers/linux/virtio_fs.h"
#include "guesthouse-fs-watch.h"
#include "wire.h"

#define TYPE_GUESTHOUSE_FS "guesthouse-fs"
#define GHFS_TX_RING_CAP (FS_DEPTH + GHFS_INVAL_RING + 32)
#define GHFS_INVAL_Q_CAP 64

typedef struct Pending {
    VirtQueue *vq;
    VirtQueueElement *elem;
    uint64_t unique, token;
    int64_t expires;
    size_t capacity;
    bool forget, init, jumbo;
} Pending;

typedef struct InvalQueued {
    char path[GHFS_INVAL_PATH_MAX];
    uint16_t len;
    uint8_t flags;
} InvalQueued;

typedef struct GuesthouseFS {
    VirtIODevice parent;
    char *path;
    bool writable, project, quarantine;
    uint32_t cache_ms;
    IOThread *iothread;
    AioContext *ctx;
    bool ioeventfd_started, ioeventfd_starting, ioeventfd_stopping, ioeventfd_disabled;

    VirtQueue *queues[2];
    Pending slots[FS_DEPTH];
    unsigned count;
    bool jumbo_busy;
    uint64_t sequence;
    bool mounted;

    int tx, rx;
    struct ghfs_shm *shm;
    QEMUTimer *deadline;
    QEMUBH *inval_bh;
    GhfsWatch *watch;

    /* Compact 24-byte TX doorbell ring (accessed only on fs->ctx). */
    struct ghfs_doorbell tx_ring[GHFS_TX_RING_CAP];
    unsigned tx_head, tx_tail;
    size_t tx_off;
    bool tx_armed;

    /* Compact 24-byte RX doorbell buffer (accessed only on fs->ctx). */
    uint8_t rx_buf[FS_DEPTH * 2 * sizeof(struct ghfs_doorbell)];
    size_t rx_used;

    /* Host FSEvents callback -> fs->ctx handoff queue. */
    QemuMutex inval_lock;
    InvalQueued inval_q[GHFS_INVAL_Q_CAP];
    unsigned inval_q_head, inval_q_tail;
    bool inval_q_overflow;
    uint64_t inval_prod;
    uint64_t notify_received;
} GuesthouseFS;

static void pump(GuesthouseFS *fs);
static void flush_tx_cb(void *opaque);

static void run_in_ctx(GuesthouseFS *fs, QEMUBHFunc *cb, void *opaque)
{
    if (!fs->ctx || fs->ctx == qemu_get_aio_context()) {
        cb(opaque);
    } else {
        aio_wait_bh_oneshot(fs->ctx, cb, opaque);
    }
}

/* Context: fs->ctx */
static void disconnect_service(GuesthouseFS *fs)
{
    if (fs->rx >= 0) {
        aio_set_fd_handler(fs->ctx, fs->rx, NULL, NULL, NULL, NULL, NULL);
        aio_set_fd_handler(fs->ctx, fs->tx, NULL, NULL, NULL, NULL, NULL);
        close(fs->rx);
        close(fs->tx);
        fs->rx = fs->tx = -1;
    }
    fs->tx_head = fs->tx_tail = 0;
    fs->tx_off = 0;
    fs->tx_armed = false;
    fs->rx_used = 0;
    fs->jumbo_busy = false;
    fs->mounted = false;
}

/* Context: fs->ctx. Never trusts shm header bytes for length or correlation. */
static void finish(GuesthouseFS *fs, Pending *p, int error, uint32_t rep_len)
{
    struct fuse_out_header hdr = {
        .len = error ? sizeof(hdr) : rep_len,
        .error = error,
        .unique = p->unique,
    };
    VirtQueueElement *e = p->elem;
    size_t used = 0;
    if (!p->forget) {
        used = iov_from_buf(e->in_sg, e->in_num, 0, &hdr, sizeof(hdr));
        if (!error && rep_len > sizeof(hdr)) {
            const uint8_t *src = p->jumbo ? fs->shm->jumbo
                                          : fs->shm->slots[p - fs->slots].data;
            used += iov_from_buf(e->in_sg, e->in_num, sizeof(hdr),
                                 src + sizeof(hdr), rep_len - sizeof(hdr));
        }
    }
    if (p->jumbo) {
        fs->jumbo_busy = false;
        p->jumbo = false;
    }
    p->elem = NULL;
    fs->count--;
    virtqueue_push(p->vq, e, used);
    g_free(e);
    virtio_notify(VIRTIO_DEVICE(fs), p->vq);
}

/* Context: fs->ctx */
static void detach(GuesthouseFS *fs, Pending *p)
{
    if (p->jumbo) {
        fs->jumbo_busy = false;
        p->jumbo = false;
    }
    virtqueue_detach_element(p->vq, p->elem, 0);
    g_clear_pointer(&p->elem, g_free);
    fs->count--;
}

/* Context: fs->ctx */
static void failed(GuesthouseFS *fs)
{
    fprintf(stderr, "guesthouse-fs service unavailable, returning EIO pending=%u\n", fs->count);
    disconnect_service(fs);
    timer_del(fs->deadline);
    for (unsigned i = 0; i < FS_DEPTH; i++) {
        if (fs->slots[i].elem) {
            finish(fs, &fs->slots[i], -5, sizeof(struct fuse_out_header));
        }
    }
    pump(fs);
}

/* Context: fs->ctx */
static bool enqueue_doorbell(GuesthouseFS *fs, const struct ghfs_doorbell *db)
{
    unsigned next = (fs->tx_tail + 1) % GHFS_TX_RING_CAP;
    if (next == fs->tx_head) {
        return false;
    }
    fs->tx_ring[fs->tx_tail] = *db;
    fs->tx_tail = next;
    return true;
}

/* Context: fs->ctx */
static void flush_tx(GuesthouseFS *fs)
{
    if (fs->tx < 0) {
        return;
    }
    while (fs->tx_head != fs->tx_tail) {
        unsigned contig = fs->tx_tail > fs->tx_head
                        ? fs->tx_tail - fs->tx_head
                        : GHFS_TX_RING_CAP - fs->tx_head;
        const uint8_t *base = (const uint8_t *)&fs->tx_ring[fs->tx_head] + fs->tx_off;
        size_t bytes = contig * sizeof(struct ghfs_doorbell) - fs->tx_off;
        ssize_t n = write(fs->tx, base, bytes);
        if (n < 0 && errno == EINTR) {
            continue;
        }
        if (n < 0 && errno == EAGAIN) {
            break;
        }
        if (n <= 0) {
            failed(fs);
            return;
        }
        size_t adv = fs->tx_off + (size_t)n;
        fs->tx_head = (fs->tx_head + (unsigned)(adv / sizeof(struct ghfs_doorbell))) %
                      GHFS_TX_RING_CAP;
        fs->tx_off = adv % sizeof(struct ghfs_doorbell);
    }
    bool want_armed = fs->tx_head != fs->tx_tail;
    if (want_armed && !fs->tx_armed) {
        aio_set_fd_handler(fs->ctx, fs->tx, NULL, flush_tx_cb, NULL, NULL, fs);
        fs->tx_armed = true;
    } else if (!want_armed && fs->tx_armed) {
        aio_set_fd_handler(fs->ctx, fs->tx, NULL, NULL, NULL, NULL, NULL);
        fs->tx_armed = false;
    }
}

static void flush_tx_cb(void *opaque)
{
    GuesthouseFS *fs = opaque;
    flush_tx(fs);
    if (fs->tx >= 0 && fs->count < FS_DEPTH) {
        pump(fs);
    }
}

/* Deadlines only move forward. Leave the first timer armed across
 * completions and check which requests are still live when it fires.
 * Context: fs->ctx */
static void watchdog(void *opaque)
{
    GuesthouseFS *fs = opaque;
    int64_t when = INT64_MAX;

    if (!fs->count) {
        return;
    }
    for (unsigned i = 0; i < FS_DEPTH; i++) {
        Pending *p = &fs->slots[i];
        if (p->elem) {
            when = MIN(when, p->expires);
        }
    }
    if (when <= qemu_clock_get_ms(QEMU_CLOCK_REALTIME)) {
        failed(fs);
    } else {
        timer_mod(fs->deadline, when);
    }
}

/* Context: FSEvents GCD serial queue. */
static void on_host_fsevent(void *opaque, const char *rel_path,
                            size_t rel_len, uint32_t wflags)
{
    GuesthouseFS *fs = opaque;
    __atomic_fetch_add(&fs->shm->hdr.host_epoch, 1, __ATOMIC_RELEASE);

    qemu_mutex_lock(&fs->inval_lock);
    unsigned used = fs->inval_q_tail - fs->inval_q_head;
    if ((wflags & GHFS_WATCH_FULL) || rel_len == 0 ||
        rel_len >= GHFS_INVAL_PATH_MAX || used >= GHFS_INVAL_Q_CAP) {
        fs->inval_q_overflow = true;
    } else {
        InvalQueued *q = &fs->inval_q[fs->inval_q_tail++ % GHFS_INVAL_Q_CAP];
        memcpy(q->path, rel_path, rel_len);
        q->path[rel_len] = '\0';
        q->len = (uint16_t)rel_len;
        q->flags = (wflags & GHFS_WATCH_REMOVED) ? GHFS_DB_FLAG_REMOVED : 0;
    }
    qemu_mutex_unlock(&fs->inval_lock);

    qemu_bh_schedule(fs->inval_bh);
}

/* Context: fs->ctx */
static void send_inval_bh(void *opaque)
{
    GuesthouseFS *fs = opaque;
    InvalQueued batch[GHFS_INVAL_Q_CAP];
    unsigned nbatch = 0;
    bool overflow = false;

    qemu_mutex_lock(&fs->inval_lock);
    overflow = fs->inval_q_overflow;
    fs->inval_q_overflow = false;
    while (fs->inval_q_head != fs->inval_q_tail && nbatch < GHFS_INVAL_Q_CAP) {
        batch[nbatch++] = fs->inval_q[fs->inval_q_head++ % GHFS_INVAL_Q_CAP];
    }
    qemu_mutex_unlock(&fs->inval_lock);

    if (fs->tx < 0) {
        return;
    }

    uint64_t epoch = __atomic_load_n(&fs->shm->hdr.host_epoch, __ATOMIC_ACQUIRE);
    bool sent_any = false;
    bool need_full = overflow;

    for (unsigned i = 0; i < nbatch; i++) {
        uint64_t consumed = __atomic_load_n(&fs->shm->hdr.inval_consumed, __ATOMIC_ACQUIRE);
        if (fs->inval_prod - consumed >= GHFS_INVAL_RING) {
            __atomic_fetch_add(&fs->shm->hdr.inval_dropped, 1, __ATOMIC_RELAXED);
            need_full = true;
            break;
        }
        uint16_t slot = (uint16_t)(fs->inval_prod % GHFS_INVAL_RING);
        memcpy(fs->shm->inval_paths[slot], batch[i].path, batch[i].len + 1);
        __atomic_thread_fence(__ATOMIC_RELEASE);
        fs->inval_prod++;

        struct ghfs_doorbell db = {
            .token = epoch,
            .len = batch[i].len,
            .error = 0,
            .slot = slot,
            .kind = GHFS_DB_INVAL,
            .flags = batch[i].flags,
        };
        if (!enqueue_doorbell(fs, &db)) {
            need_full = true;
            break;
        }
        sent_any = true;
    }

    if (need_full) {
        struct ghfs_doorbell db = {
            .token = epoch,
            .len = 0,
            .error = 0,
            .slot = 0,
            .kind = GHFS_DB_INVAL,
            .flags = GHFS_DB_FLAG_FULL_INVAL,
        };
        if (enqueue_doorbell(fs, &db)) {
            sent_any = true;
        }
    }

    if (sent_any) {
        flush_tx(fs);
    }
}

/* Context: fs->ctx */
static void receive_reply(void *opaque)
{
    GuesthouseFS *fs = opaque;
    bool progress = false;

    for (;;) {
        ssize_t n = read(fs->rx, fs->rx_buf + fs->rx_used,
                         sizeof(fs->rx_buf) - fs->rx_used);
        if (n < 0 && errno == EINTR) {
            continue;
        }
        if (n < 0 && errno == EAGAIN) {
            break;
        }
        if (n <= 0) {
            failed(fs);
            return;
        }
        fs->rx_used += (size_t)n;
        size_t pos = 0;
        while (fs->rx_used - pos >= sizeof(struct ghfs_doorbell)) {
            struct ghfs_doorbell db;
            memcpy(&db, fs->rx_buf + pos, sizeof(db));
            pos += sizeof(db);

            if (db.kind == GHFS_DB_NOTIFY) {
                if (db.slot >= GHFS_NOTIFY_RING ||
                    db.len < sizeof(struct fuse_out_header) ||
                    db.len > GHFS_NOTIFY_BYTES || db.error <= 0) {
                    failed(fs);
                    return;
                }
                /* Linux 7.3 virtio-fs has no notification virtqueue yet
                 * (no VIRTIO_FS_F_NOTIFICATION); consume and release the ring
                 * slot while fsd's fast invalidation + FUSE_AUTO_INVAL_DATA
                 * clears guest cache state. */
                __atomic_fetch_add(&fs->shm->hdr.notify_consumed, 1, __ATOMIC_RELEASE);
                fs->notify_received++;
                continue;
            }

            if (db.kind != GHFS_DB_REP || db.slot >= FS_DEPTH || !fs->count) {
                failed(fs);
                return;
            }
            Pending *p = &fs->slots[db.slot];
            bool db_jumbo = (db.flags & GHFS_DB_FLAG_JUMBO) != 0;
            size_t max_rep = p->jumbo ? (sizeof(struct fuse_out_header) + MAX_READ)
                                      : GHFS_SLOT_BYTES;
            if (!p->elem || db.token != p->token || db.error > 0 ||
                db_jumbo != p->jumbo ||
                db.len < sizeof(struct fuse_out_header) || db.len > max_rep ||
                ((db.error || p->forget) && db.len != sizeof(struct fuse_out_header))) {
                failed(fs);
                return;
            }
            __atomic_thread_fence(__ATOMIC_ACQUIRE);
            if (p->init) {
                fs->mounted = !db.error && db.len <= p->capacity;
            }
            int err = db.error ? db.error : (db.len > p->capacity ? -5 : 0);
            finish(fs, p, err, db.len);
            progress = true;
        }
        fs->rx_used -= pos;
        if (fs->rx_used) {
            memmove(fs->rx_buf, fs->rx_buf + pos, fs->rx_used);
        }
    }

    if (progress && fs->count < FS_DEPTH) {
        pump(fs);
    }
}

/* Context: fs->ctx */
static void pump(GuesthouseFS *fs)
{
    unsigned queued = 0;

    while (fs->count < FS_DEPTH) {
        unsigned slot = 0;
        while (fs->slots[slot].elem) {
            slot++;
        }
        Pending *p = &fs->slots[slot];
        VirtQueueElement *e = NULL;
        VirtQueue *vq = NULL;
        for (int i = 0; i < 2; i++) {
            vq = fs->queues[i];
            if (vq && virtio_queue_ready(vq)) {
                e = virtqueue_pop(vq, sizeof(*e));
                if (e) {
                    break;
                }
            }
        }
        if (!e) {
            break;
        }
        size_t capacity = iov_size(e->in_sg, e->in_num);
        bool want_jumbo = capacity > sizeof(struct fuse_out_header) + GHFS_SLOT_MAX_READ;
        if (want_jumbo && fs->jumbo_busy) {
            virtqueue_unpop(vq, e, 0);
            g_free(e);
            break;
        }
        p->vq = vq;
        p->elem = e;
        p->capacity = capacity;
        p->jumbo = false;
        fs->count++;

        uint8_t *slot_buf = fs->shm->slots[slot].data;
        size_t out_total = iov_size(e->out_sg, e->out_num);
        size_t len = iov_to_buf(e->out_sg, e->out_num, 0, slot_buf,
                                sizeof(struct ghfs_request));
        struct fuse_in_header h = {0};
        if (len >= sizeof(h)) {
            memcpy(&h, slot_buf, sizeof(h));
        }
        p->forget = h.opcode == FUSE_FORGET || h.opcode == FUSE_BATCH_FORGET;
        p->unique = h.unique;
        p->init = h.opcode == FUSE_INIT;
        if (len < sizeof(h) || (!p->forget && p->capacity < sizeof(struct fuse_out_header))) {
            detach(fs, p);
            virtio_error(VIRTIO_DEVICE(fs), "invalid guesthouse-fs descriptor");
            break;
        }
        if (h.len != len || h.len != out_total) {
            finish(fs, p, -22, sizeof(struct fuse_out_header));
            continue;
        }
        if (fs->tx < 0 || (!p->init && !fs->mounted)) {
            finish(fs, p, -5, sizeof(struct fuse_out_header));
            continue;
        }
        if (p->init || h.opcode == FUSE_DESTROY) {
            fs->mounted = false;
        }
        if (want_jumbo) {
            p->jumbo = true;
            fs->jumbo_busy = true;
        }
        p->token = ++fs->sequence * FS_DEPTH + slot;
        h.unique = p->token;
        memcpy(slot_buf, &h, sizeof(h));
        __atomic_thread_fence(__ATOMIC_RELEASE);

        p->expires = qemu_clock_get_ms(QEMU_CLOCK_REALTIME) + 5000;
        if (!timer_pending(fs->deadline)) {
            timer_mod(fs->deadline, p->expires);
        }

        struct ghfs_doorbell db = {
            .token = p->token,
            .len = h.len,
            .error = 0,
            .slot = (uint16_t)slot,
            .kind = GHFS_DB_REQ,
            .flags = (p->jumbo ? GHFS_DB_FLAG_JUMBO : 0) |
                     (p->forget ? GHFS_DB_FLAG_FORGET : 0),
            .aux = (uint32_t)MIN(p->capacity, (size_t)UINT32_MAX),
        };
        if (!enqueue_doorbell(fs, &db)) {
            failed(fs);
            return;
        }
        queued++;
    }

    if (queued) {
        flush_tx(fs);
    }
}

/* Context: fs->ctx */
static void handle(VirtIODevice *vdev, VirtQueue *vq)
{
    (void)vq;
    GuesthouseFS *fs = (GuesthouseFS *)vdev;
    if (fs->count < FS_DEPTH) {
        pump(fs);
    }
}

/* Context: BQL held */
static int ghfs_start_ioeventfd(VirtIODevice *vdev)
{
    GuesthouseFS *fs = (GuesthouseFS *)vdev;
    BusState *qbus = BUS(qdev_get_parent_bus(DEVICE(fs)));
    VirtioBusClass *k = VIRTIO_BUS_GET_CLASS(qbus);
    unsigned i;
    int r;

    if (fs->ioeventfd_started || fs->ioeventfd_starting) {
        return 0;
    }
    fs->ioeventfd_starting = true;

    r = k->set_guest_notifiers(qbus->parent, 2, true);
    if (r != 0) {
        error_report("guesthouse-fs failed to set guest notifiers (%d)", r);
        goto fail_guest_notifiers;
    }

    memory_region_transaction_begin();
    for (i = 0; i < 2; i++) {
        r = virtio_bus_set_host_notifier(VIRTIO_BUS(qbus), i, true);
        if (r != 0) {
            unsigned j = i;
            error_report("guesthouse-fs failed to set host notifier (%d)", r);
            while (i--) {
                virtio_bus_set_host_notifier(VIRTIO_BUS(qbus), i, false);
            }
            memory_region_transaction_commit();
            while (j--) {
                virtio_bus_cleanup_host_notifier(VIRTIO_BUS(qbus), j);
            }
            goto fail_host_notifiers;
        }
    }
    memory_region_transaction_commit();

    fs->ioeventfd_starting = false;
    fs->ioeventfd_started = true;
    smp_wmb();

    for (i = 0; i < 2; i++) {
        virtio_queue_aio_attach_host_notifier_no_poll(fs->queues[i], fs->ctx);
    }
    return 0;

fail_host_notifiers:
    k->set_guest_notifiers(qbus->parent, 2, false);
fail_guest_notifiers:
    fs->ioeventfd_disabled = true;
    fs->ioeventfd_starting = false;
    return -ENOSYS;
}

/* Context: BH in fs->ctx */
static void ghfs_stop_vq_bh(void *opaque)
{
    VirtQueue *vq = opaque;
    EventNotifier *host_notifier = virtio_queue_get_host_notifier(vq);

    virtio_queue_aio_detach_host_notifier(vq, qemu_get_current_aio_context());
    virtio_queue_host_notifier_read(host_notifier);
}

/* Context: BQL held */
static void ghfs_stop_ioeventfd(VirtIODevice *vdev)
{
    GuesthouseFS *fs = (GuesthouseFS *)vdev;
    BusState *qbus = qdev_get_parent_bus(DEVICE(fs));
    VirtioBusClass *k = VIRTIO_BUS_GET_CLASS(qbus);

    if (!fs->ioeventfd_started || fs->ioeventfd_stopping) {
        return;
    }
    if (fs->ioeventfd_disabled) {
        fs->ioeventfd_disabled = false;
        fs->ioeventfd_started = false;
        return;
    }
    fs->ioeventfd_stopping = true;

    for (unsigned i = 0; i < 2; i++) {
        run_in_ctx(fs, ghfs_stop_vq_bh, fs->queues[i]);
    }

    memory_region_transaction_begin();
    for (unsigned i = 0; i < 2; i++) {
        virtio_bus_set_host_notifier(VIRTIO_BUS(qbus), i, false);
    }
    memory_region_transaction_commit();

    for (unsigned i = 0; i < 2; i++) {
        virtio_bus_cleanup_host_notifier(VIRTIO_BUS(qbus), i);
    }

    fs->ioeventfd_started = false;
    k->set_guest_notifiers(qbus->parent, 2, false);
    fs->ioeventfd_stopping = false;
}

/* Context: fs->ctx */
static void ghfs_reset_bh(void *opaque)
{
    GuesthouseFS *fs = opaque;
    /* With no partial frames, INIT can reset the child on the same
     * pinned directory even if the guest skipped DESTROY. */
    fs->mounted = false;
    timer_del(fs->deadline);
    if (fs->count) {
        disconnect_service(fs);
        for (unsigned i = 0; i < FS_DEPTH; i++) {
            if (fs->slots[i].elem) {
                detach(fs, &fs->slots[i]);
            }
        }
    }
}

/* Context: BQL held */
static void ghfs_reset(VirtIODevice *vdev)
{
    GuesthouseFS *fs = (GuesthouseFS *)vdev;
    run_in_ctx(fs, ghfs_reset_bh, fs);
}

typedef struct QueueResetArgs {
    GuesthouseFS *fs;
    uint32_t index;
} QueueResetArgs;

/* Context: fs->ctx */
static void ghfs_queue_reset_bh(void *opaque)
{
    QueueResetArgs *args = opaque;
    GuesthouseFS *fs = args->fs;
    uint32_t index = args->index;

    if (index >= 2) {
        return;
    }
    VirtQueue *old = fs->queues[index];
    unsigned before = fs->count;
    for (unsigned i = 0; i < FS_DEPTH; i++) {
        Pending *p = &fs->slots[i];
        if (p->elem && p->vq == old) {
            detach(fs, p);
        }
    }
    if (fs->count != before) {
        /* Discard the stream and fail only the surviving ring. */
        fs->queues[index] = NULL;
        failed(fs);
        fs->queues[index] = old;
    }
}

/* Context: BQL held */
static void ghfs_queue_reset(VirtIODevice *vdev, uint32_t index)
{
    QueueResetArgs args = { .fs = (GuesthouseFS *)vdev, .index = index };
    run_in_ctx(args.fs, ghfs_queue_reset_bh, &args);
}

static void reaped(GPid pid, gint status, gpointer unused)
{
    (void)unused;
    if (status) {
        fprintf(stderr, "guesthouse-fsd exited with status %d\n", status);
    }
    g_spawn_close_pid(pid);
}

static void config(VirtIODevice *vdev, uint8_t *data)
{
    struct virtio_fs_config cfg = { .tag = "guesthouse-fs" };
    virtio_stl_p(vdev, &cfg.num_request_queues, 1);
    memcpy(data, &cfg, sizeof(cfg));
}

static uint64_t features(VirtIODevice *vdev, uint64_t f, Error **errp)
{
    (void)vdev;
    (void)errp;
    virtio_clear_feature(&f, VIRTIO_F_IN_ORDER);
    return f;
}

static void ghfs_unrealize_bh(void *opaque)
{
    GuesthouseFS *fs = opaque;
    disconnect_service(fs);
    ghfs_reset_bh(fs);
}

static int move_fd_above(int fd, int min_fd)
{
    int moved = fcntl(fd, F_DUPFD_CLOEXEC, min_fd);
    close(fd);
    return moved;
}

static void realize(DeviceState *dev, Error **errp)
{
    GuesthouseFS *fs = (GuesthouseFS *)dev;
    VirtIODevice *vdev = VIRTIO_DEVICE(dev);
    char exe[PROC_PIDPATHINFO_MAXSIZE];
    g_autofree char *dir = NULL;
    g_autofree char *service = NULL;
    g_autofree char *mode_arg = NULL;
    g_autofree char *cache_arg = NULL;
    int shm_fd = -1;
    int tx_pipe[2] = { -1, -1 };
    int rx_pipe[2] = { -1, -1 };
    pid_t pid = -1;

    fs->tx = fs->rx = -1;
    if (!fs->path || fs->path[0] != '/' || !fs->path[1] ||
        proc_pidpath(getpid(), exe, sizeof(exe)) <= 0) {
        error_setg(errp, "Expected an absolute Guesthouse share and QEMU path");
        return;
    }
    if (fs->cache_ms > GHFS_MAX_CACHE_MS) {
        error_setg(errp, "VirtIO-FS cache-ms must be between 0 and %d", GHFS_MAX_CACHE_MS);
        return;
    }

    if (fs->iothread) {
        BusState *qbus = BUS(qdev_get_parent_bus(DEVICE(vdev)));
        VirtioBusClass *k = VIRTIO_BUS_GET_CLASS(qbus);
        if (!k->set_guest_notifiers || !k->ioeventfd_assign) {
            error_setg(errp, "guesthouse-fs is incompatible with iothread "
                             "(transport does not support notifiers)");
            return;
        }
        if (!virtio_device_ioeventfd_enabled(vdev)) {
            error_setg(errp, "ioeventfd is required for guesthouse-fs iothread");
            return;
        }
        fs->ctx = iothread_get_aio_context(fs->iothread);
        object_ref(OBJECT(fs->iothread));
    } else {
        fs->ctx = qemu_get_aio_context();
    }

    /* Allocate an unlinked anonymous POSIX shared memory transfer slab.
     * guesthouse-fsd maps ONLY this bounded slab and never maps guest RAM. */
    int raw_shm = qemu_shm_alloc(sizeof(struct ghfs_shm), errp);
    if (raw_shm < 0) {
        goto fail_iothread;
    }
    shm_fd = move_fd_above(raw_shm, GHFS_SHM_FD + 1);
    if (shm_fd < 0) {
        error_setg_errno(errp, errno, "guesthouse-fs: dup shm fd");
        goto fail_iothread;
    }
    void *mapped = mmap(NULL, sizeof(struct ghfs_shm), PROT_READ | PROT_WRITE,
                        MAP_SHARED, shm_fd, 0);
    if (mapped == MAP_FAILED) {
        error_setg_errno(errp, errno, "guesthouse-fs: mmap shm");
        close(shm_fd);
        goto fail_iothread;
    }
    fs->shm = mapped;
    fs->shm->hdr = (struct ghfs_shm_header){
        .magic = GHFS_SHM_MAGIC,
        .version = GHFS_SHM_VERSION,
        .depth = FS_DEPTH,
        .slot_bytes = GHFS_SLOT_BYTES,
        .jumbo_bytes = GHFS_JUMBO_BYTES,
    };

    if (pipe(tx_pipe) != 0 || pipe(rx_pipe) != 0) {
        error_setg_errno(errp, errno, "guesthouse-fs: pipe");
        goto fail_pipes;
    }
    tx_pipe[0] = move_fd_above(tx_pipe[0], GHFS_SHM_FD + 1);
    tx_pipe[1] = move_fd_above(tx_pipe[1], GHFS_SHM_FD + 1);
    rx_pipe[0] = move_fd_above(rx_pipe[0], GHFS_SHM_FD + 1);
    rx_pipe[1] = move_fd_above(rx_pipe[1], GHFS_SHM_FD + 1);
    if (tx_pipe[0] < 0 || tx_pipe[1] < 0 || rx_pipe[0] < 0 || rx_pipe[1] < 0) {
        error_setg_errno(errp, errno, "guesthouse-fs: dup pipe fds");
        goto fail_pipes;
    }

    dir = g_path_get_dirname(exe);
    service = g_build_filename(dir, "guesthouse-fsd", NULL);
    /* Older helpers without a sandbox reject this argument.
     * POSIX_SPAWN_CLOEXEC_DEFAULT closes every unrelated descriptor and passes
     * only stdin/stdout pipes, stderr, and shm_fd on GHFS_SHM_FD. */
    const char *mode = fs->writable ? "--sandbox-rw" : "--sandbox";
    if (fs->project) {
        mode = fs->writable ? "--sandbox-project-rw" : "--sandbox-project";
    }
    if (fs->writable && fs->quarantine) {
        mode = fs->project ? "--sandbox-project-quarantine-rw" : "--sandbox-quarantine-rw";
    }
    mode_arg = g_strdup(mode);
    cache_arg = fs->cache_ms ? g_strdup_printf("%u", fs->cache_ms) : NULL;
    char *args[] = { service, (char *)"--shm", mode_arg, fs->path, cache_arg, NULL };
    char *env[] = { NULL };

    posix_spawnattr_t attr;
    posix_spawn_file_actions_t fa;
    int spawn_rc = posix_spawnattr_init(&attr);
    if (spawn_rc == 0) {
        spawn_rc = posix_spawnattr_setflags(&attr, POSIX_SPAWN_CLOEXEC_DEFAULT);
    }
    if (spawn_rc != 0) {
        posix_spawnattr_destroy(&attr);
        error_setg_errno(errp, spawn_rc, "guesthouse-fsd: posix_spawnattr");
        goto fail_pipes;
    }
    spawn_rc = posix_spawn_file_actions_init(&fa);
    if (spawn_rc == 0) {
        spawn_rc = posix_spawn_file_actions_addchdir(&fa, "/");
    }
    if (spawn_rc == 0) {
        spawn_rc = posix_spawn_file_actions_adddup2(&fa, tx_pipe[0], STDIN_FILENO);
    }
    if (spawn_rc == 0) {
        spawn_rc = posix_spawn_file_actions_adddup2(&fa, rx_pipe[1], STDOUT_FILENO);
    }
    if (spawn_rc == 0) {
        spawn_rc = posix_spawn_file_actions_addinherit_np(&fa, STDERR_FILENO);
    }
    if (spawn_rc == 0) {
        spawn_rc = posix_spawn_file_actions_adddup2(&fa, shm_fd, GHFS_SHM_FD);
    }
    if (spawn_rc == 0) {
        spawn_rc = posix_spawn(&pid, service, &fa, &attr, args, env);
    }
    posix_spawn_file_actions_destroy(&fa);
    posix_spawnattr_destroy(&attr);
    if (spawn_rc != 0) {
        error_setg_errno(errp, spawn_rc, "guesthouse-fsd: posix_spawn");
        goto fail_pipes;
    }
    close(tx_pipe[0]);
    close(rx_pipe[1]);
    close(shm_fd);
    tx_pipe[0] = rx_pipe[1] = shm_fd = -1;
    fs->tx = tx_pipe[1];
    fs->rx = rx_pipe[0];
    tx_pipe[1] = rx_pipe[0] = -1;

    g_child_watch_add((GPid)pid, reaped, NULL);

    if (!qemu_set_blocking(fs->rx, false, errp) || !qemu_set_blocking(fs->tx, false, errp)) {
        close(fs->rx);
        close(fs->tx);
        fs->rx = fs->tx = -1;
        goto fail_shm;
    }

    qemu_mutex_init(&fs->inval_lock);
    fs->deadline = aio_timer_new(fs->ctx, QEMU_CLOCK_REALTIME, SCALE_MS, watchdog, fs);
    fs->inval_bh = aio_bh_new(fs->ctx, send_inval_bh, fs);

    virtio_init(vdev, VIRTIO_ID_FS, sizeof(struct virtio_fs_config));
    fs->queues[0] = virtio_add_queue(vdev, 256, handle);
    fs->queues[1] = virtio_add_queue(vdev, 256, handle);

    aio_set_fd_handler(fs->ctx, fs->rx, receive_reply, NULL, NULL, NULL, fs);

    /* Start host-side macOS FSEvents watcher (outside fsd's Seatbelt sandbox). */
    fs->watch = ghfs_watch_start(fs->path, on_host_fsevent, fs);
    if (!fs->watch) {
        warn_report("guesthouse-fs: FSEvents watcher failed for %s; falling back to TTL only",
                    fs->path);
    }
    return;

fail_pipes:
    if (tx_pipe[0] >= 0) {
        close(tx_pipe[0]);
    }
    if (tx_pipe[1] >= 0) {
        close(tx_pipe[1]);
    }
    if (rx_pipe[0] >= 0) {
        close(rx_pipe[0]);
    }
    if (rx_pipe[1] >= 0) {
        close(rx_pipe[1]);
    }
    if (shm_fd >= 0) {
        close(shm_fd);
    }
fail_shm:
    munmap(fs->shm, sizeof(*fs->shm));
    fs->shm = NULL;
fail_iothread:
    if (fs->iothread) {
        object_unref(OBJECT(fs->iothread));
    }
    fs->ctx = NULL;
}

static void unrealize(DeviceState *dev)
{
    VirtIODevice *vdev = VIRTIO_DEVICE(dev);
    GuesthouseFS *fs = (GuesthouseFS *)dev;

    /* Stop FSEvents before tearing down BH/shm so no callback can race. */
    ghfs_watch_stop(fs->watch);
    fs->watch = NULL;

    ghfs_stop_ioeventfd(vdev);
    run_in_ctx(fs, ghfs_unrealize_bh, fs);

    qemu_bh_delete(fs->inval_bh);
    timer_free(fs->deadline);
    qemu_mutex_destroy(&fs->inval_lock);

    if (fs->shm) {
        munmap(fs->shm, sizeof(*fs->shm));
        fs->shm = NULL;
    }
    if (fs->iothread) {
        object_unref(OBJECT(fs->iothread));
    }
    virtio_del_queue(vdev, 1);
    virtio_del_queue(vdev, 0);
    virtio_cleanup(vdev);
}

static const Property props[] = {
    DEFINE_PROP_STRING("path", GuesthouseFS, path),
    DEFINE_PROP_BOOL("writable", GuesthouseFS, writable, false),
    DEFINE_PROP_BOOL("project", GuesthouseFS, project, false),
    DEFINE_PROP_BOOL("quarantine", GuesthouseFS, quarantine, false),
    DEFINE_PROP_UINT32("cache-ms", GuesthouseFS, cache_ms, 0),
    DEFINE_PROP_LINK("iothread", GuesthouseFS, iothread, TYPE_IOTHREAD, IOThread *),
};

static void fs_class(ObjectClass *oc, const void *data)
{
    (void)data;
    VirtioDeviceClass *vc = VIRTIO_DEVICE_CLASS(oc);
    device_class_set_props(DEVICE_CLASS(oc), props);
    vc->realize = realize;
    vc->unrealize = unrealize;
    vc->reset = ghfs_reset;
    vc->queue_reset = ghfs_queue_reset;
    vc->get_config = config;
    vc->get_features = features;
    vc->start_ioeventfd = ghfs_start_ioeventfd;
    vc->stop_ioeventfd = ghfs_stop_ioeventfd;
}

typedef struct GuesthouseFSPCI {
    VirtIOPCIProxy parent;
    GuesthouseFS fs;
} GuesthouseFSPCI;

static const Property pci_props[] = {
    DEFINE_PROP_BIT("ioeventfd", VirtIOPCIProxy, flags,
                    VIRTIO_PCI_FLAG_USE_IOEVENTFD_BIT, true),
};

static void pci_realize(VirtIOPCIProxy *proxy, Error **errp)
{
    proxy->nvectors = 3;
    qdev_realize(DEVICE(&((GuesthouseFSPCI *)proxy)->fs), BUS(&proxy->bus), errp);
}

static void pci_init(Object *obj)
{
    GuesthouseFS *fs = &((GuesthouseFSPCI *)obj)->fs;
    virtio_instance_init_common(obj, fs, sizeof(*fs), TYPE_GUESTHOUSE_FS);
}

static void pci_class(ObjectClass *oc, const void *data)
{
    (void)data;
    device_class_set_props(DEVICE_CLASS(oc), pci_props);
    VIRTIO_PCI_CLASS(oc)->realize = pci_realize;
    PCI_DEVICE_CLASS(oc)->vendor_id = PCI_VENDOR_ID_REDHAT_QUMRANET;
    PCI_DEVICE_CLASS(oc)->class_id = PCI_CLASS_STORAGE_OTHER;
    set_bit(DEVICE_CATEGORY_STORAGE, DEVICE_CLASS(oc)->categories);
}

static void register_ghfs(void)
{
    static const TypeInfo fs = {
        .name = TYPE_GUESTHOUSE_FS, .parent = TYPE_VIRTIO_DEVICE,
        .instance_size = sizeof(GuesthouseFS), .class_init = fs_class,
    };
    static const VirtioPCIDeviceTypeInfo pci = {
        .base_name = "guesthouse-fs-pci-base", .non_transitional_name = "guesthouse-fs-pci",
        .instance_size = sizeof(GuesthouseFSPCI), .instance_init = pci_init, .class_init = pci_class,
    };
    type_register_static(&fs);
    virtio_pci_types_register_insecure(&pci);
}
type_init(register_ghfs)
