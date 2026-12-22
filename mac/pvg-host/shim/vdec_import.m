/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
/*
 * Mach IOSurface receiver for guesthouse-pvg-host (vdec_import).
 * Runs on its own serial GCD dispatch queue; never blocks Kosmodrom's ring
 * thread or display export thread.
 */
#import <Foundation/Foundation.h>
#import <IOSurface/IOSurface.h>

#include "rmframes/rmframes_peer.h"
#include "vdec_import.h"
#include "vdec_mach_proto.h"

#include <dispatch/dispatch.h>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <mach/notify.h>
#include <pthread.h>
#include <servers/bootstrap.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define VDEC_AUDIT_TOKEN_PID 5
#define VDEC_MAX_PEERS       4
#define VDEC_AWAITED_ROOM    8
#define VDEC_REPLY_TIMEOUT   50 /* ms */
#define VDEC_FOURCC_NV12     0x3231564eu
#define VDEC_FOURCC_P010     0x30313050u

struct vdec_peer {
    mach_port_t alive_port;
    pid_t pid;
    uint32_t epoch;
    bool armed;
};

struct vdec_slot {
    bool live;
    bool orphaned;
    uint32_t slot_index;
    uint32_t surface_handle;
    uint32_t session_id;
    pid_t owner_pid;
    uint64_t frame_id;
    uint64_t pts;
    uint64_t lru_seq;
    uint32_t width;
    uint32_t height;
    uint32_t fourcc;
    uint32_t y_stride;
    uint32_t uv_stride;
    uint32_t iosurface_id;
    uint32_t pin_count;
    IOSurfaceRef surface; /* +1 CF retained, +1 IOSurfaceIncrementUseCount */
};

struct pvg_vdec_import {
    char name[VDEC_MACH_SERVICE_NAME_MAX];
    mach_port_t service;
    mach_port_t notify;
    mach_port_t set;
    dispatch_queue_t queue;
    dispatch_source_t source;
    dispatch_semaphore_t closed_sem;

    pvg_vdec_bind_fn bind_fn;
    pvg_vdec_unbind_fn unbind_fn;
    void *cb_ctx;

    pthread_mutex_t lock;
    struct vdec_slot slots[VDEC_MACH_MAX_SLOTS];
    struct vdec_peer peers[VDEC_MAX_PEERS];
    mach_port_t awaited[VDEC_AWAITED_ROOM];
    uint64_t next_lru;
    uint32_t next_epoch;
    pvg_vdec_stats stats;
    mach_timebase_info_data_t tb;
};

typedef union vdec_recv_buf {
    mach_msg_header_t header;
    vdec_mach_hello_msg hello;
    vdec_mach_import_msg import;
    vdec_mach_release_msg release;
    vdec_mach_close_msg close;
    mach_dead_name_notification_t dead;
    uint8_t raw[512];
} vdec_recv_buf;

static uint64_t mono_ns(struct pvg_vdec_import *srv) {
    return mach_absolute_time() * srv->tb.numer / srv->tb.denom;
}

static int slot_index_for_handle(uint32_t handle) {
    if ((handle & VDEC_MACH_SURFACE_OWN) == 0) return -1;
    uint32_t raw = handle & ~VDEC_MACH_SURFACE_OWN;
    if (raw < VDEC_MACH_SURFACE_BASE || raw >= VDEC_MACH_SURFACE_BASE + VDEC_MACH_MAX_SLOTS)
        return -1;
    return (int)(raw - VDEC_MACH_SURFACE_BASE);
}

/* Releases slot resources unconditionally. Caller holds srv->lock. */
static void finalize_slot_locked(struct pvg_vdec_import *srv, struct vdec_slot *s) {
    if (!s->live) return;
    uint32_t handle = s->surface_handle;
    IOSurfaceRef surf = s->surface;
    s->live = false;
    s->orphaned = false;
    s->surface = NULL;
    if (srv->stats.active > 0) srv->stats.active--;
    srv->stats.released++;
    memset(s, 0, sizeof(*s));

    if (srv->unbind_fn && handle) {
        srv->unbind_fn(srv->cb_ctx, handle);
    }
    if (surf) {
        IOSurfaceDecrementUseCount(surf);
        CFRelease(surf);
    }
}

/* Releases ownership of slot; defers finalization if external consumers hold pins.
 * Caller holds srv->lock. */
static bool release_slot_owner_locked(struct pvg_vdec_import *srv, struct vdec_slot *s) {
    if (!s->live || s->orphaned) return false;
    if (s->pin_count > 0) {
        s->orphaned = true;
        return true;
    }
    finalize_slot_locked(srv, s);
    return true;
}

static void arm_peer_dead_name(struct pvg_vdec_import *srv, struct vdec_peer *p) {
    mach_port_t prev = MACH_PORT_NULL;
    kern_return_t kr = mach_port_request_notification(mach_task_self(), p->alive_port,
                                                      MACH_NOTIFY_DEAD_NAME, 0, srv->notify,
                                                      MACH_MSG_TYPE_MAKE_SEND_ONCE, &prev);
    p->armed = (kr == KERN_SUCCESS);
    if (prev != MACH_PORT_NULL) mach_port_deallocate(mach_task_self(), prev);
}

static void disarm_peer_dead_name(struct pvg_vdec_import *srv, struct vdec_peer *p) {
    if (!p->armed) return;
    p->armed = false;
    mach_port_t prev = MACH_PORT_NULL;
    mach_port_request_notification(mach_task_self(), p->alive_port, MACH_NOTIFY_DEAD_NAME, 0,
                                   MACH_PORT_NULL, MACH_MSG_TYPE_MAKE_SEND_ONCE, &prev);
    if (prev != MACH_PORT_NULL) {
        mach_port_deallocate(mach_task_self(), prev);
        return;
    }
    for (int i = 0; i < VDEC_AWAITED_ROOM; i++) {
        if (srv->awaited[i] == MACH_PORT_NULL) {
            srv->awaited[i] = p->alive_port;
            return;
        }
    }
}

static void drop_peer(struct pvg_vdec_import *srv, int idx, bool is_death) {
    struct vdec_peer *p = &srv->peers[idx];
    if (p->alive_port == MACH_PORT_NULL) return;
    pid_t dead_pid = p->pid;
    disarm_peer_dead_name(srv, p);
    mach_port_deallocate(mach_task_self(), p->alive_port);
    memset(p, 0, sizeof(*p));

    if (is_death) {
        pthread_mutex_lock(&srv->lock);
        srv->stats.decoder_deaths++;
        for (uint32_t i = 0; i < VDEC_MACH_MAX_SLOTS; i++) {
            if (srv->slots[i].live && srv->slots[i].owner_pid == dead_pid) {
                release_slot_owner_locked(srv, &srv->slots[i]);
            }
        }
        pthread_mutex_unlock(&srv->lock);
    }
}

static void send_hello_ack(mach_port_t reply, uint32_t status, uint32_t epoch) {
    if (!MACH_PORT_VALID(reply)) return;
    vdec_mach_hello_ack_msg ack;
    memset(&ack, 0, sizeof(ack));
    ack.header.msgh_bits = MACH_MSGH_BITS_SET(MACH_MSG_TYPE_MOVE_SEND_ONCE, 0, 0, 0);
    ack.header.msgh_size = sizeof(ack);
    ack.header.msgh_remote_port = reply;
    ack.header.msgh_id = VDEC_MACH_MSG_HELLO_ACK;
    ack.version = VDEC_MACH_VERSION;
    ack.status = status;
    ack.max_slots = VDEC_MACH_MAX_SLOTS;
    ack.epoch = epoch;
    kern_return_t kr = mach_msg(&ack.header, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof(ack),
                                0, MACH_PORT_NULL, VDEC_REPLY_TIMEOUT, MACH_PORT_NULL);
    if (kr != MACH_MSG_SUCCESS) mach_port_deallocate(mach_task_self(), reply);
}

static void send_import_ack(mach_port_t reply, const vdec_mach_import_ack_msg *src) {
    if (!MACH_PORT_VALID(reply)) return;
    vdec_mach_import_ack_msg ack = *src;
    ack.header.msgh_bits = MACH_MSGH_BITS_SET(MACH_MSG_TYPE_MOVE_SEND_ONCE, 0, 0, 0);
    ack.header.msgh_size = sizeof(ack);
    ack.header.msgh_remote_port = reply;
    ack.header.msgh_local_port = MACH_PORT_NULL;
    ack.header.msgh_id = VDEC_MACH_MSG_IMPORT_ACK;
    ack.version = VDEC_MACH_VERSION;
    kern_return_t kr = mach_msg(&ack.header, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof(ack),
                                0, MACH_PORT_NULL, VDEC_REPLY_TIMEOUT, MACH_PORT_NULL);
    if (kr != MACH_MSG_SUCCESS) mach_port_deallocate(mach_task_self(), reply);
}

static void send_release_ack(mach_port_t reply, uint32_t status) {
    if (!MACH_PORT_VALID(reply)) return;
    vdec_mach_release_ack_msg ack;
    memset(&ack, 0, sizeof(ack));
    ack.header.msgh_bits = MACH_MSGH_BITS_SET(MACH_MSG_TYPE_MOVE_SEND_ONCE, 0, 0, 0);
    ack.header.msgh_size = sizeof(ack);
    ack.header.msgh_remote_port = reply;
    ack.header.msgh_id = VDEC_MACH_MSG_RELEASE_ACK;
    ack.version = VDEC_MACH_VERSION;
    ack.status = status;
    kern_return_t kr = mach_msg(&ack.header, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof(ack),
                                0, MACH_PORT_NULL, VDEC_REPLY_TIMEOUT, MACH_PORT_NULL);
    if (kr != MACH_MSG_SUCCESS) mach_port_deallocate(mach_task_self(), reply);
}

static void send_close_ack(mach_port_t reply, uint32_t status, uint32_t count) {
    if (!MACH_PORT_VALID(reply)) return;
    vdec_mach_close_ack_msg ack;
    memset(&ack, 0, sizeof(ack));
    ack.header.msgh_bits = MACH_MSGH_BITS_SET(MACH_MSG_TYPE_MOVE_SEND_ONCE, 0, 0, 0);
    ack.header.msgh_size = sizeof(ack);
    ack.header.msgh_remote_port = reply;
    ack.header.msgh_id = VDEC_MACH_MSG_CLOSE_ACK;
    ack.version = VDEC_MACH_VERSION;
    ack.status = status;
    ack.released_count = count;
    kern_return_t kr = mach_msg(&ack.header, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof(ack),
                                0, MACH_PORT_NULL, VDEC_REPLY_TIMEOUT, MACH_PORT_NULL);
    if (kr != MACH_MSG_SUCCESS) mach_port_deallocate(mach_task_self(), reply);
}

static void handle_hello(struct pvg_vdec_import *srv, vdec_recv_buf *buf, pid_t pid) {
    mach_port_t reply = buf->header.msgh_remote_port;
    buf->header.msgh_remote_port = MACH_PORT_NULL;

    if ((buf->header.msgh_bits & MACH_MSGH_BITS_COMPLEX) == 0 ||
        buf->header.msgh_size < sizeof(vdec_mach_hello_msg) ||
        buf->hello.body.msgh_descriptor_count != 1 ||
        buf->hello.alive_port.type != MACH_MSG_PORT_DESCRIPTOR ||
        !MACH_PORT_VALID(buf->hello.alive_port.name) ||
        buf->hello.version != VDEC_MACH_VERSION) {
        send_hello_ack(reply, VDEC_MACH_STATUS_ERR, 0);
        return;
    }
    mach_port_t alive = buf->hello.alive_port.name;
    buf->hello.alive_port.name = MACH_PORT_NULL;

    int free_idx = -1;
    for (int i = 0; i < VDEC_MAX_PEERS; i++) {
        if (srv->peers[i].alive_port == alive) {
            mach_port_deallocate(mach_task_self(), alive);
            send_hello_ack(reply, VDEC_MACH_STATUS_OK, srv->peers[i].epoch);
            return;
        }
        if (srv->peers[i].alive_port != MACH_PORT_NULL && srv->peers[i].pid == pid) {
            drop_peer(srv, i, false);
            free_idx = i;
            break;
        }
        if (srv->peers[i].alive_port == MACH_PORT_NULL && free_idx < 0) free_idx = i;
    }
    if (free_idx < 0) {
        drop_peer(srv, 0, false);
        free_idx = 0;
    }
    srv->peers[free_idx].alive_port = alive;
    srv->peers[free_idx].pid = pid;
    srv->peers[free_idx].epoch = ++srv->next_epoch;
    arm_peer_dead_name(srv, &srv->peers[free_idx]);
    send_hello_ack(reply, VDEC_MACH_STATUS_OK, srv->peers[free_idx].epoch);
}

static void handle_import(struct pvg_vdec_import *srv, vdec_recv_buf *buf, pid_t pid) {
    mach_port_t reply = buf->header.msgh_remote_port;
    buf->header.msgh_remote_port = MACH_PORT_NULL;

    vdec_mach_import_ack_msg ack;
    memset(&ack, 0, sizeof(ack));
    ack.status = VDEC_MACH_STATUS_ERR;

    if ((buf->header.msgh_bits & MACH_MSGH_BITS_COMPLEX) == 0 ||
        buf->header.msgh_size < sizeof(vdec_mach_import_msg) ||
        buf->import.body.msgh_descriptor_count != 1 ||
        buf->import.surface.type != MACH_MSG_PORT_DESCRIPTOR ||
        !MACH_PORT_VALID(buf->import.surface.name) ||
        buf->import.version != VDEC_MACH_VERSION) {
        send_import_ack(reply, &ack);
        return;
    }

    mach_port_t surf_port = buf->import.surface.name;
    buf->import.surface.name = MACH_PORT_NULL;
    IOSurfaceRef surf = IOSurfaceLookupFromMachPort(surf_port);
    mach_port_deallocate(mach_task_self(), surf_port);
    uint64_t recv_ts = mono_ns(srv);

    uint32_t w = buf->import.width;
    uint32_t h = buf->import.height;
    uint32_t fourcc = buf->import.fourcc;
    if (!surf || !w || !h || w > 8192 || h > 8192 ||
        (fourcc != VDEC_FOURCC_NV12 && fourcc != VDEC_FOURCC_P010) ||
        IOSurfaceGetPlaneCount(surf) != 2 ||
        IOSurfaceGetWidthOfPlane(surf, 0) < w || IOSurfaceGetHeightOfPlane(surf, 0) < h) {
        if (surf) CFRelease(surf);
        send_import_ack(reply, &ack);
        return;
    }

    IOSurfaceIncrementUseCount(surf);
    uint32_t y_stride = (uint32_t)IOSurfaceGetBytesPerRowOfPlane(surf, 0);
    uint32_t uv_stride = (uint32_t)IOSurfaceGetBytesPerRowOfPlane(surf, 1);
    uint32_t iosurface_id = IOSurfaceGetID(surf);

    pthread_mutex_lock(&srv->lock);
    int chosen = -1;
    uint32_t evicted_handle = 0;
    for (uint32_t i = 0; i < VDEC_MACH_MAX_SLOTS; i++) {
        if (!srv->slots[i].live) {
            chosen = (int)i;
            break;
        }
    }
    if (chosen < 0 && (buf->import.flags & VDEC_MACH_IMPORT_STRICT_BP) == 0) {
        /* Evict oldest unpinned LRU slot so a non-freeing client stays bounded. */
        uint64_t oldest = UINT64_MAX;
        for (uint32_t i = 0; i < VDEC_MACH_MAX_SLOTS; i++) {
            if (srv->slots[i].live && srv->slots[i].pin_count == 0 && srv->slots[i].lru_seq < oldest) {
                oldest = srv->slots[i].lru_seq;
                chosen = (int)i;
            }
        }
        if (chosen >= 0) {
            evicted_handle = srv->slots[chosen].surface_handle;
            finalize_slot_locked(srv, &srv->slots[chosen]);
            srv->stats.lru_evictions++;
        }
    }
    if (chosen < 0) {
        srv->stats.backpressure_full++;
        pthread_mutex_unlock(&srv->lock);
        IOSurfaceDecrementUseCount(surf);
        CFRelease(surf);
        ack.status = VDEC_MACH_STATUS_FULL;
        send_import_ack(reply, &ack);
        return;
    }

    uint32_t handle = VDEC_MACH_SURFACE_OWN | (VDEC_MACH_SURFACE_BASE + (uint32_t)chosen);
    if (srv->bind_fn) {
        int rc = srv->bind_fn(srv->cb_ctx, handle, surf, w, h, fourcc, buf->import.pts);
        if (rc != 0) {
            pthread_mutex_unlock(&srv->lock);
            IOSurfaceDecrementUseCount(surf);
            CFRelease(surf);
            ack.status = VDEC_MACH_STATUS_ERR;
            send_import_ack(reply, &ack);
            return;
        }
    }

    struct vdec_slot *s = &srv->slots[chosen];
    s->live = true;
    s->orphaned = false;
    s->slot_index = (uint32_t)chosen;
    s->surface_handle = handle;
    s->session_id = buf->import.session_id;
    s->owner_pid = pid;
    s->frame_id = buf->import.frame_id;
    s->pts = buf->import.pts;
    s->lru_seq = ++srv->next_lru;
    s->width = w;
    s->height = h;
    s->fourcc = fourcc;
    s->y_stride = y_stride;
    s->uv_stride = uv_stride;
    s->iosurface_id = iosurface_id;
    s->pin_count = 0;
    s->surface = surf;

    srv->stats.active++;
    srv->stats.imported++;
    if (buf->import.send_ts_ns > 0 && recv_ts >= buf->import.send_ts_ns) {
        uint64_t dt = recv_ts - buf->import.send_ts_ns;
        srv->stats.last_handoff_ns = dt;
        srv->stats.sum_handoff_ns += dt;
        if (dt > srv->stats.max_handoff_ns) srv->stats.max_handoff_ns = dt;
    }
    pthread_mutex_unlock(&srv->lock);

    ack.status = VDEC_MACH_STATUS_OK;
    ack.surface_handle = handle;
    ack.evicted_handle = evicted_handle;
    ack.iosurface_id = iosurface_id;
    ack.y_stride = y_stride;
    ack.uv_stride = uv_stride;
    ack.recv_ts_ns = recv_ts;
    send_import_ack(reply, &ack);
}

static void handle_release(struct pvg_vdec_import *srv, vdec_recv_buf *buf, pid_t pid) {
    mach_port_t reply = buf->header.msgh_remote_port;
    buf->header.msgh_remote_port = MACH_PORT_NULL;

    if ((buf->header.msgh_bits & MACH_MSGH_BITS_COMPLEX) != 0 ||
        buf->header.msgh_size < sizeof(vdec_mach_release_msg) ||
        buf->release.version != VDEC_MACH_VERSION) {
        send_release_ack(reply, VDEC_MACH_STATUS_ERR);
        return;
    }
    int idx = slot_index_for_handle(buf->release.surface_handle);
    if (idx < 0) {
        send_release_ack(reply, VDEC_MACH_STATUS_BAD_HANDLE);
        return;
    }
    uint32_t status = VDEC_MACH_STATUS_BAD_HANDLE;
    pthread_mutex_lock(&srv->lock);
    struct vdec_slot *s = &srv->slots[idx];
    if (s->live && s->owner_pid == pid && s->surface_handle == buf->release.surface_handle) {
        if (release_slot_owner_locked(srv, s)) status = VDEC_MACH_STATUS_OK;
    }
    pthread_mutex_unlock(&srv->lock);
    send_release_ack(reply, status);
}

static void handle_close_session(struct pvg_vdec_import *srv, vdec_recv_buf *buf, pid_t pid) {
    mach_port_t reply = buf->header.msgh_remote_port;
    buf->header.msgh_remote_port = MACH_PORT_NULL;

    if ((buf->header.msgh_bits & MACH_MSGH_BITS_COMPLEX) != 0 ||
        buf->header.msgh_size < sizeof(vdec_mach_close_msg) ||
        buf->close.version != VDEC_MACH_VERSION) {
        send_close_ack(reply, VDEC_MACH_STATUS_ERR, 0);
        return;
    }
    uint32_t sid = buf->close.session_id;
    uint32_t released = 0;
    pthread_mutex_lock(&srv->lock);
    for (uint32_t i = 0; i < VDEC_MACH_MAX_SLOTS; i++) {
        struct vdec_slot *s = &srv->slots[i];
        if (s->live && s->owner_pid == pid && s->session_id == sid) {
            if (release_slot_owner_locked(srv, s)) released++;
        }
    }
    pthread_mutex_unlock(&srv->lock);
    send_close_ack(reply, VDEC_MACH_STATUS_OK, released);
}

static void handle_dead_name(struct pvg_vdec_import *srv, mach_port_t name) {
    if (!MACH_PORT_VALID(name)) return;
    for (int i = 0; i < VDEC_MAX_PEERS; i++) {
        if (srv->peers[i].alive_port == name && srv->peers[i].armed) {
            srv->peers[i].armed = false;
            drop_peer(srv, i, true);
            mach_port_deallocate(mach_task_self(), name);
            return;
        }
    }
    for (int i = 0; i < VDEC_AWAITED_ROOM; i++) {
        if (srv->awaited[i] == name) {
            srv->awaited[i] = MACH_PORT_NULL;
            mach_port_deallocate(mach_task_self(), name);
            return;
        }
    }
    pthread_mutex_lock(&srv->lock);
    srv->stats.ignored++;
    pthread_mutex_unlock(&srv->lock);
}

static void on_mach_recv(void *opaque) {
    struct pvg_vdec_import *srv = opaque;
    mach_msg_option_t opts = MACH_RCV_MSG | MACH_RCV_TIMEOUT |
                             MACH_RCV_TRAILER_TYPE(MACH_MSG_TRAILER_FORMAT_0) |
                             MACH_RCV_TRAILER_ELEMENTS(MACH_RCV_TRAILER_AUDIT);
    for (;;) {
        vdec_recv_buf buf;
        memset(&buf, 0, sizeof(buf));
        kern_return_t kr = mach_msg(&buf.header, opts, 0, sizeof(buf), srv->set, 0, MACH_PORT_NULL);
        if (kr == MACH_RCV_TIMED_OUT) break;
        if (kr != MACH_MSG_SUCCESS) break;

        mach_msg_size_t trailer_off = (buf.header.msgh_size + 3u) & ~3u;
        const mach_msg_audit_trailer_t *trailer = NULL;
        if (trailer_off + sizeof(*trailer) <= sizeof(buf)) {
            trailer = (const mach_msg_audit_trailer_t *)((const uint8_t *)&buf + trailer_off);
        }
        if (!trailer || trailer->msgh_trailer_size < sizeof(*trailer)) {
            mach_msg_destroy(&buf.header);
            continue;
        }

        if (buf.header.msgh_local_port == srv->notify) {
            pid_t sender_pid = (pid_t)trailer->msgh_audit.val[VDEC_AUDIT_TOKEN_PID];
            if (sender_pid == 0 && buf.header.msgh_id == MACH_NOTIFY_DEAD_NAME &&
                buf.header.msgh_size >= offsetof(mach_dead_name_notification_t, trailer)) {
                handle_dead_name(srv, buf.dead.not_port);
            } else {
                pthread_mutex_lock(&srv->lock);
                srv->stats.ignored++;
                pthread_mutex_unlock(&srv->lock);
            }
            mach_msg_destroy(&buf.header);
            continue;
        }

        if (buf.header.msgh_local_port == srv->service) {
            pid_t pid = (pid_t)trailer->msgh_audit.val[VDEC_AUDIT_TOKEN_PID];
            if (!rmf_peer_is_ours(&trailer->msgh_audit)) {
                pthread_mutex_lock(&srv->lock);
                srv->stats.ignored++;
                pthread_mutex_unlock(&srv->lock);
                mach_msg_destroy(&buf.header);
                continue;
            }
            switch (buf.header.msgh_id) {
            case VDEC_MACH_MSG_HELLO:
                handle_hello(srv, &buf, pid);
                break;
            case VDEC_MACH_MSG_IMPORT:
                handle_import(srv, &buf, pid);
                break;
            case VDEC_MACH_MSG_RELEASE:
                handle_release(srv, &buf, pid);
                break;
            case VDEC_MACH_MSG_CLOSE_SESSION:
                handle_close_session(srv, &buf, pid);
                break;
            default:
                pthread_mutex_lock(&srv->lock);
                srv->stats.ignored++;
                pthread_mutex_unlock(&srv->lock);
                break;
            }
            mach_msg_destroy(&buf.header);
            continue;
        }

        mach_msg_destroy(&buf.header);
    }
}

static void on_source_cancel(void *opaque) {
    struct pvg_vdec_import *srv = opaque;
    for (int i = 0; i < VDEC_MAX_PEERS; i++) drop_peer(srv, i, false);
    for (int i = 0; i < VDEC_AWAITED_ROOM; i++) {
        if (srv->awaited[i] != MACH_PORT_NULL) {
            mach_port_deallocate(mach_task_self(), srv->awaited[i]);
            srv->awaited[i] = MACH_PORT_NULL;
        }
    }
    pthread_mutex_lock(&srv->lock);
    for (uint32_t i = 0; i < VDEC_MACH_MAX_SLOTS; i++) {
        finalize_slot_locked(srv, &srv->slots[i]);
    }
    pthread_mutex_unlock(&srv->lock);

    mach_port_t task = mach_task_self();
    mach_port_mod_refs(task, srv->service, MACH_PORT_RIGHT_RECEIVE, -1);
    mach_port_mod_refs(task, srv->notify, MACH_PORT_RIGHT_RECEIVE, -1);
    mach_port_mod_refs(task, srv->set, MACH_PORT_RIGHT_PORT_SET, -1);
    dispatch_semaphore_signal(srv->closed_sem);
}

pvg_vdec_import *pvg_vdec_import_open(const char *service,
                                      pvg_vdec_bind_fn bind_fn,
                                      pvg_vdec_unbind_fn unbind_fn,
                                      void *cb_ctx,
                                      char *err,
                                      size_t err_len) {
    if (!service || !service[0] || strlen(service) >= VDEC_MACH_SERVICE_NAME_MAX) {
        if (err && err_len) snprintf(err, err_len, "invalid vdec Mach service name");
        return NULL;
    }
    struct pvg_vdec_import *srv = calloc(1, sizeof(*srv));
    if (!srv) {
        if (err && err_len) snprintf(err, err_len, "out of memory");
        return NULL;
    }
    mach_timebase_info(&srv->tb);
    pthread_mutex_init(&srv->lock, NULL);
    srv->bind_fn = bind_fn;
    srv->unbind_fn = unbind_fn;
    srv->cb_ctx = cb_ctx;
    srv->stats.capacity = VDEC_MACH_MAX_SLOTS;
    snprintf(srv->name, sizeof(srv->name), "%s", service);

    kern_return_t kr = bootstrap_check_in(bootstrap_port, service, &srv->service);
    if (kr != KERN_SUCCESS) {
        if (err && err_len)
            snprintf(err, err_len, "bootstrap_check_in(%s): %s", service, bootstrap_strerror(kr));
        pthread_mutex_destroy(&srv->lock);
        free(srv);
        return NULL;
    }
    mach_port_t task = mach_task_self();
    kr = mach_port_allocate(task, MACH_PORT_RIGHT_RECEIVE, &srv->notify);
    if (kr == KERN_SUCCESS) kr = mach_port_allocate(task, MACH_PORT_RIGHT_PORT_SET, &srv->set);
    if (kr == KERN_SUCCESS) kr = mach_port_move_member(task, srv->service, srv->set);
    if (kr == KERN_SUCCESS) kr = mach_port_move_member(task, srv->notify, srv->set);
    if (kr != KERN_SUCCESS) {
        if (err && err_len) snprintf(err, err_len, "mach port setup for %s: %s", service, mach_error_string(kr));
        if (srv->notify) mach_port_mod_refs(task, srv->notify, MACH_PORT_RIGHT_RECEIVE, -1);
        if (srv->set) mach_port_mod_refs(task, srv->set, MACH_PORT_RIGHT_PORT_SET, -1);
        mach_port_mod_refs(task, srv->service, MACH_PORT_RIGHT_RECEIVE, -1);
        pthread_mutex_destroy(&srv->lock);
        free(srv);
        return NULL;
    }
    mach_port_limits_t limits = { .mpl_qlimit = MACH_PORT_QLIMIT_LARGE };
    mach_port_set_attributes(task, srv->service, MACH_PORT_LIMITS_INFO,
                             (mach_port_info_t)&limits, MACH_PORT_LIMITS_INFO_COUNT);

    srv->closed_sem = dispatch_semaphore_create(0);
    srv->queue = dispatch_queue_create("guesthouse.vdec.import", DISPATCH_QUEUE_SERIAL);
    srv->source = dispatch_source_create(DISPATCH_SOURCE_TYPE_MACH_RECV, srv->set, 0, srv->queue);
    dispatch_set_context(srv->source, srv);
    dispatch_source_set_event_handler_f(srv->source, on_mach_recv);
    dispatch_source_set_cancel_handler_f(srv->source, on_source_cancel);
    dispatch_resume(srv->source);
    return srv;
}

void pvg_vdec_import_close(pvg_vdec_import *srv) {
    if (!srv) return;
    dispatch_source_cancel(srv->source);
    dispatch_semaphore_wait(srv->closed_sem, DISPATCH_TIME_FOREVER);
    srv->source = nil;
    srv->queue = nil;
    srv->closed_sem = nil;
    pthread_mutex_destroy(&srv->lock);
    free(srv);
}

IOSurfaceRef pvg_vdec_import_pin(pvg_vdec_import *srv, uint32_t surface_handle) {
    if (!srv) return NULL;
    int idx = slot_index_for_handle(surface_handle);
    if (idx < 0) return NULL;
    IOSurfaceRef out = NULL;
    pthread_mutex_lock(&srv->lock);
    struct vdec_slot *s = &srv->slots[idx];
    if (s->live && s->surface && s->surface_handle == surface_handle) {
        if (s->pin_count == 0) srv->stats.pinned++;
        s->pin_count++;
        s->lru_seq = ++srv->next_lru;
        out = (IOSurfaceRef)CFRetain(s->surface);
    }
    pthread_mutex_unlock(&srv->lock);
    return out;
}

void pvg_vdec_import_unpin(pvg_vdec_import *srv, uint32_t surface_handle) {
    if (!srv) return;
    int idx = slot_index_for_handle(surface_handle);
    if (idx < 0) return;
    pthread_mutex_lock(&srv->lock);
    struct vdec_slot *s = &srv->slots[idx];
    if (s->live && s->surface_handle == surface_handle && s->pin_count > 0) {
        s->pin_count--;
        if (s->pin_count == 0) {
            if (srv->stats.pinned > 0) srv->stats.pinned--;
            if (s->orphaned) finalize_slot_locked(srv, s);
        }
    }
    pthread_mutex_unlock(&srv->lock);
}

void pvg_vdec_import_stats(pvg_vdec_import *srv, pvg_vdec_stats *out) {
    if (!out) return;
    memset(out, 0, sizeof(*out));
    if (!srv) return;
    pthread_mutex_lock(&srv->lock);
    *out = srv->stats;
    pthread_mutex_unlock(&srv->lock);
}
