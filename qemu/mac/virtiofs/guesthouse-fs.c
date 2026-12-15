/* SPDX-License-Identifier: GPL-2.0-or-later */
/* Experimental macOS transport. The child owns all filesystem
 * operations and never maps guest memory. A failed session stays closed. */
#include "qemu/osdep.h"
#include <libproc.h>
#include "qemu/iov.h"
#include "qemu/module.h"
#include "hw/core/qdev-properties.h"
#include "hw/virtio/virtio-pci.h"
#include "hw/virtio/virtio-access.h"
#include "qapi/error.h"
#include "qemu/main-loop.h"
#include "qemu/timer.h"
#include "wire.h"
#include "standard-headers/linux/virtio_fs.h"

#define TYPE_GUESTHOUSE_FS "guesthouse-fs"

typedef struct Pending {
    VirtQueue *vq;
    VirtQueueElement *elem;
    uint64_t unique, token;
    int64_t expires;
    size_t capacity;
    bool forget, init;
} Pending;

typedef struct GuesthouseFS {
    VirtIODevice parent;
    char *path;
    bool writable, project, quarantine;
    VirtQueue *queues[2];
    Pending slots[FS_DEPTH], *sending;
    unsigned count;
    uint64_t sequence;
    bool mounted;
    int tx, rx;
    QEMUTimer *deadline;
    struct ghfs_request *req;
    struct ghfs_reply *reply;
    size_t sent, received;
} GuesthouseFS;

static void pump(void *opaque);

static void disconnect_service(GuesthouseFS *fs)
{
    if (fs->rx >= 0) {
        qemu_set_fd_handler(fs->rx, NULL, NULL, NULL);
        qemu_set_fd_handler(fs->tx, NULL, NULL, NULL);
        close(fs->rx);
        close(fs->tx);
        fs->rx = fs->tx = -1;
    }
    fs->sending = NULL;
    fs->mounted = false;
}

/* A local error must never overwrite a partially received reply. */
static void finish(GuesthouseFS *fs, Pending *p, int error)
{
    struct fuse_out_header local = {
        .len = sizeof(local), .error = error, .unique = p->unique,
    };
    VirtQueueElement *e = p->elem;
    size_t used = 0;
    if (!p->forget) {
        struct fuse_out_header *out = error ? &local : &fs->reply->h;
        out->unique = p->unique;
        used = iov_from_buf(e->in_sg, e->in_num, 0, out, out->len);
    }
    p->elem = NULL;
    fs->count--;
    virtqueue_push(p->vq, e, used);
    g_free(e);
    virtio_notify(VIRTIO_DEVICE(fs), p->vq);
}

static void detach(GuesthouseFS *fs, Pending *p)
{
    virtqueue_detach_element(p->vq, p->elem, 0);
    g_clear_pointer(&p->elem, g_free);
    fs->count--;
}

static void failed(void *opaque)
{
    GuesthouseFS *fs = opaque;
    fprintf(stderr, "guesthouse-fs service unavailable, returning EIO pending=%u\n", fs->count);
    disconnect_service(fs);
    timer_del(fs->deadline);
    for (unsigned i = 0; i < FS_DEPTH; i++) {
        if (fs->slots[i].elem) {
            finish(fs, &fs->slots[i], -5);
        }
    }
    pump(fs);
}

/* Deadlines only move forward. Leave the first timer armed across
 * completions and check which requests are still live when it fires. */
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

static void receive_reply(void *opaque)
{
    GuesthouseFS *fs = opaque;
    struct fuse_out_header *out = &fs->reply->h;
    /* Drain at most the requests already sent. Only a full set of slots
     * can have stopped pump() without a writable callback pending. */
    unsigned outstanding = fs->count - (fs->sending != NULL);
    bool refill = outstanding == FS_DEPTH;

    for (;;) {
        /* Read ahead on the private pipe, even with multiple replies in
         * flight. Only a validated, incomplete frame needs a bounded tail. */
        uint8_t *bytes = (uint8_t *)fs->reply;
        size_t want = fs->received < sizeof(*out) ? sizeof(*fs->reply) : out->len;
        ssize_t n = read(fs->rx, bytes + fs->received, want - fs->received);
        if (n < 0 && errno == EINTR) {
            continue;
        }
        if (n < 0 && errno == EAGAIN) {
            break;
        }
        if (n <= 0 || !outstanding) {
            failed(fs);
            return;
        }
        fs->received += n;
        while (fs->received >= sizeof(*out)) {
            Pending *p = &fs->slots[out->unique % FS_DEPTH];
            size_t len = out->len;
            if (!p->elem || p == fs->sending || out->unique != p->token ||
                len < sizeof(*out) || len > sizeof(*fs->reply) || out->error > 0 ||
                ((out->error || p->forget) && len != sizeof(*out)) ||
                (outstanding == 1 && len < fs->received)) {
                failed(fs);
                return;
            }
            if (fs->received < len) {
                break;
            }
            if (p->init) {
                fs->mounted = !out->error && len <= p->capacity;
            }
            finish(fs, p, len > p->capacity ? -5 : 0);
            outstanding--;
            fs->received -= len;
            if (fs->received) {
                /* An odd-length reply can split or misalign the next header. */
                memmove(bytes, bytes + len, fs->received);
            }
        }
        if (!outstanding) {
            break;
        }
    }
    if (refill && fs->count < FS_DEPTH) {
        pump(fs);
    }
}

/* Keep only one partial frame on TX. Once a frame is sent its slot
 * needs just the descriptor, correlation token and absolute deadline. */
static void pump(void *opaque)
{
    GuesthouseFS *fs = opaque;
    struct fuse_in_header *h = &fs->req->h;
    bool was_blocked = fs->sending != NULL;

    while (fs->sending || fs->count < FS_DEPTH) {
        if (fs->sending) {
            ssize_t n = write(fs->tx, (uint8_t *)fs->req + fs->sent, h->len - fs->sent);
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
            fs->sent += n;
            if (fs->sent == h->len) {
                fs->sending = NULL;
            }
            continue;
        }
        unsigned slot = 0;
        while (fs->slots[slot].elem) {
            slot++;
        }
        Pending *p = &fs->slots[slot];
        for (int i = 0; i < 2; i++) {
            p->vq = fs->queues[i];
            if (p->vq && virtio_queue_ready(p->vq)) {
                p->elem = virtqueue_pop(p->vq, sizeof(*p->elem));
                if (p->elem) {
                    break;
                }
            }
        }
        VirtQueueElement *e = p->elem;
        if (!e) {
            break;
        }
        fs->count++;
        size_t len = iov_to_buf(e->out_sg, e->out_num, 0, fs->req, sizeof(*fs->req));
        p->capacity = iov_size(e->in_sg, e->in_num);
        p->forget = h->opcode == FUSE_FORGET || h->opcode == FUSE_BATCH_FORGET;
        p->unique = h->unique;
        p->init = h->opcode == FUSE_INIT;
        if (len < sizeof(*h) || (!p->forget && p->capacity < sizeof(struct fuse_out_header))) {
            detach(fs, p);
            virtio_error(VIRTIO_DEVICE(fs), "invalid guesthouse-fs descriptor");
            break;
        }
        if (h->len != len || h->len != iov_size(e->out_sg, e->out_num)) {
            finish(fs, p, -22);
        } else if (fs->tx < 0 || (!p->init && !fs->mounted)) {
            finish(fs, p, -5);
        } else {
            if (p->init || h->opcode == FUSE_DESTROY) {
                fs->mounted = false;
            }
            p->token = h->unique = ++fs->sequence * FS_DEPTH + slot;
            p->expires = qemu_clock_get_ms(QEMU_CLOCK_REALTIME) + 5000;
            if (!timer_pending(fs->deadline)) {
                timer_mod(fs->deadline, p->expires);
            }
            fs->sent = 0;
            fs->sending = p;
        }
    }
    /* Keep the same handler across partial writes and consecutive stalls. */
    if (fs->sending && !was_blocked) {
        qemu_set_fd_handler(fs->tx, NULL, pump, fs);
    } else if (!fs->sending && was_blocked) {
        qemu_set_fd_handler(fs->tx, NULL, NULL, NULL);
    }
}

static void handle(VirtIODevice *vdev, VirtQueue *vq)
{
    GuesthouseFS *fs = (GuesthouseFS *)vdev;
    if (!fs->sending && fs->count < FS_DEPTH) {
        pump(fs);
    }
}

static void ghfs_reset(VirtIODevice *vdev)
{
    GuesthouseFS *fs = (GuesthouseFS *)vdev;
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

static void ghfs_queue_reset(VirtIODevice *vdev, uint32_t index)
{
    GuesthouseFS *fs = (GuesthouseFS *)vdev;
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

static void reaped(GPid pid, gint status, gpointer unused)
{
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
    virtio_clear_feature(&f, VIRTIO_F_IN_ORDER);
    return f;
}

static void realize(DeviceState *dev, Error **errp)
{
    GuesthouseFS *fs = (GuesthouseFS *)dev;
    VirtIODevice *vdev = VIRTIO_DEVICE(dev);
    char exe[PROC_PIDPATHINFO_MAXSIZE];
    GError *error = NULL;
    GPid pid;
    if (!fs->path || fs->path[0] != '/' || !fs->path[1] ||
        proc_pidpath(getpid(), exe, sizeof(exe)) <= 0) {
        error_setg(errp, "Expected an absolute Guesthouse share and QEMU path");
        return;
    }
    g_autofree char *dir = g_path_get_dirname(exe);
    g_autofree char *service = g_build_filename(dir, "guesthouse-fsd", NULL);
    /* Older helpers without a sandbox reject this argument. GLib closes
     * unrelated descriptors. Do not pass along QEMU's environment either. */
    const char *mode = fs->writable ? "--sandbox-rw" : "--sandbox";
    if (fs->project) {
        mode = fs->writable ? "--sandbox-project-rw" : "--sandbox-project";
    }
    if (fs->writable && fs->quarantine) {
        mode = fs->project ? "--sandbox-project-quarantine-rw" : "--sandbox-quarantine-rw";
    }
    g_autofree char *mode_arg = g_strdup(mode);
    char *args[] = { service, mode_arg, fs->path, NULL };
    char *env[] = { NULL };
    if (!g_spawn_async_with_pipes("/", args, env,
                                  G_SPAWN_CLOEXEC_PIPES | G_SPAWN_DO_NOT_REAP_CHILD,
                                  NULL, NULL, &pid, &fs->tx, &fs->rx, NULL, &error)) {
        error_setg(errp, "guesthouse-fsd: %s", error->message);
        g_error_free(error);
        return;
    }
    g_child_watch_add(pid, reaped, NULL);
    if (!qemu_set_blocking(fs->rx, false, errp) || !qemu_set_blocking(fs->tx, false, errp)) {
        disconnect_service(fs);
        return;
    }
    fs->req = g_new0(struct ghfs_request, 1);
    fs->reply = g_new(struct ghfs_reply, 1);
    fs->deadline = timer_new_ms(QEMU_CLOCK_REALTIME, watchdog, fs);
    virtio_init(vdev, VIRTIO_ID_FS, sizeof(struct virtio_fs_config));
    fs->queues[0] = virtio_add_queue(vdev, 256, handle);
    fs->queues[1] = virtio_add_queue(vdev, 256, handle);
    qemu_set_fd_handler(fs->rx, receive_reply, NULL, fs);
}

static void unrealize(DeviceState *dev)
{
    VirtIODevice *vdev = VIRTIO_DEVICE(dev);
    GuesthouseFS *fs = (GuesthouseFS *)dev;
    disconnect_service(fs);
    ghfs_reset(vdev);
    timer_free(fs->deadline);
    g_free(fs->req);
    g_free(fs->reply);
    virtio_del_queue(vdev, 1);
    virtio_del_queue(vdev, 0);
    virtio_cleanup(vdev);
}

static const Property props[] = {
    DEFINE_PROP_STRING("path", GuesthouseFS, path),
    DEFINE_PROP_BOOL("writable", GuesthouseFS, writable, false),
    DEFINE_PROP_BOOL("project", GuesthouseFS, project, false),
    DEFINE_PROP_BOOL("quarantine", GuesthouseFS, quarantine, false),
};

static void fs_class(ObjectClass *oc, const void *data)
{
    VirtioDeviceClass *vc = VIRTIO_DEVICE_CLASS(oc);
    device_class_set_props(DEVICE_CLASS(oc), props);
    vc->realize = realize;
    vc->unrealize = unrealize;
    vc->reset = ghfs_reset;
    vc->queue_reset = ghfs_queue_reset;
    vc->get_config = config;
    vc->get_features = features;
}

typedef struct GuesthouseFSPCI {
    VirtIOPCIProxy parent;
    GuesthouseFS fs;
} GuesthouseFSPCI;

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
