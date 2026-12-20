/* SPDX-License-Identifier: GPL-2.0-or-later */
/* Host FSEvents invalidation queue, IOThread ioeventfd attach/detach,
 * and VirtIO device/queue reset handlers for guesthouse-fs. */
#pragma once

/* Context: FSEvents GCD serial queue. */
static void on_host_fsevent(void *opaque, const char *rel_path,
                            size_t rel_len, uint32_t wflags)
{
    GuesthouseFS *fs = opaque;
    __atomic_fetch_add(&fs->ctrl_shm->hdr.host_epoch, 1, __ATOMIC_RELEASE);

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

    uint64_t epoch = __atomic_load_n(&fs->ctrl_shm->hdr.host_epoch, __ATOMIC_ACQUIRE);
    bool sent_any = false;
    bool need_full = overflow;

    for (unsigned i = 0; i < nbatch; i++) {
        uint64_t consumed = __atomic_load_n(&fs->ctrl_shm->hdr.inval_consumed, __ATOMIC_ACQUIRE);
        if (fs->inval_prod - consumed >= GHFS_INVAL_RING) {
            __atomic_fetch_add(&fs->ctrl_shm->hdr.inval_dropped, 1, __ATOMIC_RELAXED);
            need_full = true;
            break;
        }
        uint16_t slot = (uint16_t)(fs->inval_prod % GHFS_INVAL_RING);
        memcpy(fs->ctrl_shm->inval_paths[slot], batch[i].path, batch[i].len + 1);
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
