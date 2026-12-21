/*
 * rmframes, the publishing side. See rmframes.h for the protocol.
 *
 * SPDX-License-Identifier: MIT
 * Copyright (c) 2026 RUXN LLC and contributors
 *
 * Permission is hereby granted, free of charge, to any person obtaining a copy
 * of this software and associated documentation files (the "Software"), to
 * deal in the Software without restriction, including without limitation the
 * rights to use, copy, modify, merge, publish, distribute, sublicense, and/or
 * sell copies of the Software, and to permit persons to whom the Software is
 * furnished to do so, subject to the following conditions: the above
 * copyright notice and this permission notice shall be included in all copies
 * or substantial portions of the Software. THE SOFTWARE IS PROVIDED "AS IS",
 * WITHOUT WARRANTY OF ANY KIND.
 *
 * Threads: the drawing thread calls acquire and cancel, publish may come from
 * any thread; everything that touches a reader's port or the surfaces runs on
 * `queue`, one job at a time. What both sides need is kept in atomics: the
 * generation, and for each slot who holds it.
 *
 * A slot's holders are a bit per reader (its place in `readers`), and
 * DRAWING while the drawing thread has it. A slot is free when no bit is set.
 * The queue sets a reader's bit when a frame in the slot reaches the reader,
 * and clears it on that reader's RELEASE, or for every slot at once when the
 * reader goes or dies.
 *
 * What readers send, and the kernel's notices, are taken in rmframes_recv.c;
 * the ports are in rmframes_pub_internal.h.
 */
#include "rmframes_pub_internal.h"

#include <mach/notify.h>
#include <servers/bootstrap.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* SLOTS carries the surfaces and has to arrive; FRAME never waits. */
#define SLOTS_SEND_TIMEOUT_MS 50

typedef struct publish_job {
    rmf_pub *pub;
    uint32_t generation;
    int slot;
    uint64_t sequence;
    uint64_t host_time;
    uint64_t signal_value;
    bool completed;
} publish_job;

typedef struct slots_job {
    rmf_pub *pub;
    uint32_t generation, count, width, height, format;
    IOSurfaceRef surfaces[RMF_MAX_SLOTS];
} slots_job;

typedef struct cursor_glyph_job {
    rmf_pub *pub;
    uint8_t *pixels;
    uint32_t width, height, hot_x, hot_y, byte_count;
} cursor_glyph_job;

typedef struct cursor_state_job {
    rmf_pub *pub;
    int32_t x, y;
    bool shown;
} cursor_state_job;

bool rmf_slot_is_current(rmf_pub *pub, uint32_t generation, int slot)
{
    return slot >= 0 && slot < RMF_MAX_SLOTS &&
           generation == atomic_load(&pub->generation);
}

/* On queue. Asks the kernel to say on our own notify port, never the service
 * port, when the reader's port dies. A port already dead is not armed: the
 * first send to it fails and lets the reader go. */
void rmf_arm_dead_name(rmf_pub *pub, int index)
{
    rmf_reader *r = &pub->readers[index];
    mach_port_t previous = MACH_PORT_NULL;
    kern_return_t kr;

    kr = mach_port_request_notification(mach_task_self(), r->port,
                                        MACH_NOTIFY_DEAD_NAME, 0, pub->notify,
                                        MACH_MSG_TYPE_MAKE_SEND_ONCE, &previous);
    r->armed = kr == KERN_SUCCESS;
    if (previous != MACH_PORT_NULL) {
        mach_port_deallocate(mach_task_self(), previous);
    }
}

/* On queue. Takes back the reader's dead-name request. When there is none to
 * take back, though it was set, the kernel has already sent its notice: the
 * name is kept in `awaited` until the notice comes. */
static void disarm_dead_name(rmf_pub *pub, rmf_reader *r)
{
    mach_port_t previous = MACH_PORT_NULL;

    if (!r->armed) {
        return;
    }
    r->armed = false;
    mach_port_request_notification(mach_task_self(), r->port,
                                   MACH_NOTIFY_DEAD_NAME, 0, MACH_PORT_NULL,
                                   MACH_MSG_TYPE_MAKE_SEND_ONCE, &previous);
    if (previous != MACH_PORT_NULL) {
        mach_port_deallocate(mach_task_self(), previous);
        return;
    }
    for (int i = 0; i < RMF_AWAITED_ROOM; i++) {
        if (pub->awaited[i] == MACH_PORT_NULL) {
            pub->awaited[i] = r->port;
            return;
        }
    }
    /* No room: the notice is ignored when it comes, and its reference to a
     * dead name stays, which costs a name and nothing else. */
}

/* On queue. The reader is gone: everything it held is free. */
void rmf_drop_reader(rmf_pub *pub, int index)
{
    rmf_reader *r = &pub->readers[index];

    if (r->port == MACH_PORT_NULL) {
        return;
    }
    disarm_dead_name(pub, r);
    mach_port_deallocate(mach_task_self(), r->port);
    memset(r, 0, sizeof(*r));
    for (int slot = 0; slot < RMF_MAX_SLOTS; slot++) {
        atomic_fetch_and(&pub->holders[slot], ~rmf_reader_bit(index));
    }
    atomic_fetch_sub(&pub->reader_count, 1);
}

/* On queue. */
void rmf_send_slots(rmf_pub *pub, int index)
{
    rmf_reader *r = &pub->readers[index];
    rmf_slots_msg msg;
    kern_return_t kr;

    if (r->port == MACH_PORT_NULL || pub->count == 0) {
        return;
    }
    memset(&msg, 0, sizeof(msg));
    msg.header.msgh_bits = MACH_MSGH_BITS_SET(MACH_MSG_TYPE_COPY_SEND, 0, 0,
                                              MACH_MSGH_BITS_COMPLEX);
    msg.header.msgh_size = sizeof(msg);
    msg.header.msgh_remote_port = r->port;
    msg.header.msgh_id = RMF_MSG_SLOTS;
    msg.body.msgh_descriptor_count = RMF_MAX_SLOTS;
    for (uint32_t i = 0; i < RMF_MAX_SLOTS; i++) {
        msg.surface[i].type = MACH_MSG_PORT_DESCRIPTOR;
        if (i < pub->count) {
            /* A send right of our own, moved into the message. */
            msg.surface[i].name = IOSurfaceCreateMachPort(pub->surfaces[i]);
            msg.surface[i].disposition = MACH_MSG_TYPE_MOVE_SEND;
        } else {
            msg.surface[i].name = MACH_PORT_NULL;
            msg.surface[i].disposition = MACH_MSG_TYPE_COPY_SEND;
        }
    }
    msg.version = RMF_VERSION;
    msg.generation = pub->queued_generation;
    msg.count = pub->count;
    msg.width = pub->width;
    msg.height = pub->height;
    msg.format = pub->format ? pub->format : RMF_FORMAT_BGRA;
    msg.reader = r->number;

    kr = mach_msg(&msg.header, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof(msg),
                  0, MACH_PORT_NULL, SLOTS_SEND_TIMEOUT_MS, MACH_PORT_NULL);
    if (kr == MACH_SEND_TIMED_OUT || kr == MACH_SEND_INTERRUPTED) {
        /* The kernel gave the rights back with the message. */
        mach_msg_destroy(&msg.header);
    } else if (kr != MACH_MSG_SUCCESS) {
        /* Refused before the rights were taken: they are still ours. */
        for (uint32_t i = 0; i < pub->count; i++) {
            mach_port_deallocate(mach_task_self(), msg.surface[i].name);
        }
    }
    if (kr != MACH_MSG_SUCCESS) {
        rmf_drop_reader(pub, index);
    }
}

/* On queue. How many current slots `index` still holds. */
static uint32_t reader_held_count(const rmf_pub *pub, int index)
{
    uint32_t bit = rmf_reader_bit(index);
    uint32_t held = 0;

    for (uint32_t slot = 0; slot < pub->count; slot++) {
        if (atomic_load(&pub->holders[slot]) & bit) {
            held++;
        }
    }
    return held;
}

/* On queue. Sends one reader a frame in a slot the caller has marked as the
 * reader's. On failure the mark is taken off again; a reader that has died
 * is let go. */
static void send_frame(rmf_pub *pub, int index, uint32_t generation, int slot,
                       uint64_t sequence, uint64_t host_time,
                       uint64_t signal_value)
{
    rmf_reader *r = &pub->readers[index];
    rmf_frame_msg msg;
    kern_return_t kr;

    memset(&msg, 0, sizeof(msg));
    msg.header.msgh_bits = MACH_MSGH_BITS_SET(MACH_MSG_TYPE_COPY_SEND, 0, 0, 0);
    msg.header.msgh_size = sizeof(msg);
    msg.header.msgh_remote_port = r->port;
    msg.header.msgh_id = RMF_MSG_FRAME;
    msg.generation = generation;
    msg.slot = slot;
    msg.width = pub->width;
    msg.height = pub->height;
    msg.sequence = sequence;
    msg.host_time = host_time;
    msg.signal_value = signal_value;

    kr = mach_msg(&msg.header, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof(msg),
                  0, MACH_PORT_NULL, 0, MACH_PORT_NULL);
    if (kr == MACH_MSG_SUCCESS) {
        atomic_fetch_add(&pub->sent, 1);
        return;
    }
    atomic_fetch_add(&pub->dropped, 1);
    atomic_fetch_and(&pub->holders[slot], ~rmf_reader_bit(index));
    if (kr == MACH_SEND_INVALID_DEST) {
        rmf_drop_reader(pub, index);
    }
}

static void send_cursor_glyph(rmf_pub *pub, int index)
{
    rmf_reader *r = &pub->readers[index];
    rmf_cursor_glyph_msg msg;
    kern_return_t kr;

    if (r->port == MACH_PORT_NULL || !r->cursor_cap || !pub->has_cursor_glyph ||
        !pub->cursor_pixels || pub->cursor_bytes == 0) {
        return;
    }
    memset(&msg, 0, sizeof(msg));
    msg.header.msgh_bits = MACH_MSGH_BITS_SET(MACH_MSG_TYPE_COPY_SEND, 0, 0,
                                              MACH_MSGH_BITS_COMPLEX);
    msg.header.msgh_size = sizeof(msg);
    msg.header.msgh_remote_port = r->port;
    msg.header.msgh_id = RMF_MSG_CURSOR_GLYPH;
    msg.body.msgh_descriptor_count = 1;
    msg.pixels.address = pub->cursor_pixels;
    msg.pixels.size = pub->cursor_bytes;
    msg.pixels.deallocate = FALSE;
    msg.pixels.copy = MACH_MSG_VIRTUAL_COPY;
    msg.pixels.type = MACH_MSG_OOL_DESCRIPTOR;
    msg.width = pub->cursor_w;
    msg.height = pub->cursor_h;
    msg.hot_x = pub->cursor_hot_x;
    msg.hot_y = pub->cursor_hot_y;
    msg.byte_count = pub->cursor_bytes;

    kr = mach_msg(&msg.header, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof(msg),
                  0, MACH_PORT_NULL, 0, MACH_PORT_NULL);
    if (kr == MACH_SEND_INVALID_DEST) {
        rmf_drop_reader(pub, index);
    }
}

static void send_cursor_state(rmf_pub *pub, int index)
{
    rmf_reader *r = &pub->readers[index];
    rmf_cursor_state_msg msg;
    kern_return_t kr;

    if (r->port == MACH_PORT_NULL || !r->cursor_cap || !pub->has_cursor_state) {
        return;
    }
    memset(&msg, 0, sizeof(msg));
    msg.header.msgh_bits = MACH_MSGH_BITS_SET(MACH_MSG_TYPE_COPY_SEND, 0, 0, 0);
    msg.header.msgh_size = sizeof(msg);
    msg.header.msgh_remote_port = r->port;
    msg.header.msgh_id = RMF_MSG_CURSOR_STATE;
    msg.x = pub->cursor_x;
    msg.y = pub->cursor_y;
    msg.shown = pub->cursor_shown ? 1u : 0u;
    msg.flags = 0;

    kr = mach_msg(&msg.header, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof(msg),
                  0, MACH_PORT_NULL, 0, MACH_PORT_NULL);
    if (kr == MACH_SEND_INVALID_DEST) {
        rmf_drop_reader(pub, index);
    }
}

void rmf_send_cursor_cached(rmf_pub *pub, int index)
{
    send_cursor_glyph(pub, index);
    send_cursor_state(pub, index);
}

/* On queue. A resize may have reused the same index in the next generation. */
static bool stale(rmf_pub *pub, int slot)
{
    uint32_t mask = atomic_load(&pub->stale_slots);
    return mask && ((mask & (1u << slot)) ||
                    !rmf_slot_is_current(pub, pub->queued_generation, slot));
}

/* On queue. A reader that has just come gets the newest frame, if its slot
 * still holds it: the slot is marked as the reader's first, so the drawing
 * thread can't take it meanwhile, and then its draw count says whether it
 * was drawn over before that. */
void rmf_send_newest(rmf_pub *pub, int index)
{
    int slot = pub->newest_slot;
    uint32_t bit = rmf_reader_bit(index);
    uint32_t old;

    if (slot < 0 || stale(pub, slot)) {
        return;
    }
    if (reader_held_count(pub, index) >= RMF_READER_MAX_HELD) {
        atomic_fetch_add(&pub->dropped, 1);
        return;
    }
    old = atomic_load(&pub->holders[slot]);
    do {
        if (old & RMF_DRAWING) {
            return;   /* a newer frame is on its way to everyone */
        }
    } while (!atomic_compare_exchange_weak(&pub->holders[slot], &old, old | bit));
    if (atomic_load(&pub->drawn[slot]) != pub->newest_drawn) {
        atomic_fetch_and(&pub->holders[slot], ~bit);
        return;
    }
    send_frame(pub, index, pub->queued_generation, slot, pub->newest_sequence,
               pub->newest_time, 0);
}

static void do_set_slots(void *opaque)
{
    slots_job *job = opaque;
    rmf_pub *pub = job->pub;

    for (uint32_t i = 0; i < pub->count; i++) {
        CFRelease(pub->surfaces[i]);
    }
    memcpy(pub->surfaces, job->surfaces, sizeof(pub->surfaces));
    pub->count = job->count;
    pub->width = job->width;
    pub->height = job->height;
    pub->format = job->format;
    pub->queued_generation = job->generation;
    pub->newest_slot = -1;
    for (int i = 0; i < RMF_MAX_READERS; i++) {
        rmf_send_slots(pub, i);
    }
    free(job);
}

static void do_publish(void *opaque)
{
    publish_job *job = opaque;
    rmf_pub *pub = job->pub;
    int slot = job->slot;

    if (job->generation != pub->queued_generation || slot < 0 ||
        (uint32_t)slot >= pub->count || stale(pub, slot)) {
        if (rmf_slot_is_current(pub, job->generation, slot)) {
            atomic_fetch_and(&pub->holders[slot], ~RMF_DRAWING);
        }
        free(job);
        return;
    }
    for (int i = 0; i < RMF_MAX_READERS; i++) {
        if (pub->readers[i].port != MACH_PORT_NULL) {
            if (reader_held_count(pub, i) >= RMF_READER_MAX_HELD) {
                atomic_fetch_add(&pub->dropped, 1);
                continue;
            }
            /* Marked first: a RELEASE can only come after the send. */
            atomic_fetch_or(&pub->holders[slot], rmf_reader_bit(i));
            send_frame(pub, i, job->generation, slot, job->sequence,
                       job->host_time, 0);
        }
    }
    pub->newest_slot = slot;
    pub->newest_drawn = atomic_load(&pub->drawn[slot]);
    pub->newest_sequence = job->sequence;
    pub->newest_time = job->host_time;
    atomic_fetch_and(&pub->holders[slot], ~RMF_DRAWING);
    free(job);
}

static void do_publish_gpu(void *opaque)
{
    publish_job *job = opaque;
    rmf_pub *pub = job->pub;
    int slot = job->slot;

    if (job->generation == pub->queued_generation && slot >= 0 &&
        (uint32_t)slot < pub->count && !stale(pub, slot)) {
        for (int i = 0; i < RMF_MAX_READERS; i++) {
            if (pub->readers[i].port != MACH_PORT_NULL && pub->readers[i].gpu_sync) {
                /* Count a full reader only once, even if it releases before completion. */
                pub->readers[i].gpu_offered = job->sequence;
                if (reader_held_count(pub, i) >= RMF_READER_MAX_HELD) {
                    atomic_fetch_add(&pub->dropped, 1);
                    continue;
                }
                atomic_fetch_or(&pub->holders[slot], rmf_reader_bit(i));
                send_frame(pub, i, job->generation, slot, job->sequence,
                           job->host_time, job->signal_value);
            }
        }
    }
    free(job);
}

static void do_complete_gpu(void *opaque)
{
    publish_job *job = opaque;
    rmf_pub *pub = job->pub;
    int slot = job->slot;

    if (job->generation != pub->queued_generation || slot < 0 ||
        (uint32_t)slot >= pub->count || stale(pub, slot)) {
        if (rmf_slot_is_current(pub, job->generation, slot)) {
            atomic_fetch_and(&pub->holders[slot], ~RMF_DRAWING);
        }
        free(job);
        return;
    }
    if (job->completed) {
        for (int i = 0; i < RMF_MAX_READERS; i++) {
            /* A sync reader may have joined after the announcement. Never
             * resend after RELEASE or follow a newer announcement with this one. */
            rmf_reader *r = &pub->readers[i];
            if (r->port != MACH_PORT_NULL && (!r->gpu_sync || r->gpu_offered < job->sequence)) {
                if (reader_held_count(pub, i) >= RMF_READER_MAX_HELD) {
                    atomic_fetch_add(&pub->dropped, 1);
                    continue;
                }
                atomic_fetch_or(&pub->holders[slot], rmf_reader_bit(i));
                send_frame(pub, i, job->generation, slot, job->sequence,
                           job->host_time, 0);
            }
        }
        pub->newest_slot = slot;
        pub->newest_drawn = atomic_load(&pub->drawn[slot]);
        pub->newest_sequence = job->sequence;
        pub->newest_time = job->host_time;
    }
    atomic_fetch_and(&pub->holders[slot], ~RMF_DRAWING);
    free(job);
}

static void do_cancel_source(void *opaque)
{
    rmf_pub *pub = opaque;

    for (int i = 0; i < RMF_MAX_READERS; i++) {
        rmf_drop_reader(pub, i);
    }
    /* Notices still queued go with the notify port; their names are dead and
     * let go here. */
    for (int i = 0; i < RMF_AWAITED_ROOM; i++) {
        if (pub->awaited[i] != MACH_PORT_NULL) {
            mach_port_deallocate(mach_task_self(), pub->awaited[i]);
        }
    }
    mach_port_mod_refs(mach_task_self(), pub->service,
                       MACH_PORT_RIGHT_RECEIVE, -1);
    mach_port_mod_refs(mach_task_self(), pub->notify,
                       MACH_PORT_RIGHT_RECEIVE, -1);
    mach_port_mod_refs(mach_task_self(), pub->set,
                       MACH_PORT_RIGHT_PORT_SET, -1);
    free(pub->cursor_pixels);
    for (uint32_t i = 0; i < pub->count; i++) {
        CFRelease(pub->surfaces[i]);
    }
    free(pub);
}

/* The notify port and the set. On failure nothing of them is left. */
static kern_return_t make_ports(rmf_pub *pub)
{
    mach_port_t task = mach_task_self();
    kern_return_t kr;

    kr = mach_port_allocate(task, MACH_PORT_RIGHT_RECEIVE, &pub->notify);
    if (kr != KERN_SUCCESS) {
        return kr;
    }
    kr = mach_port_allocate(task, MACH_PORT_RIGHT_PORT_SET, &pub->set);
    if (kr != KERN_SUCCESS) {
        mach_port_mod_refs(task, pub->notify, MACH_PORT_RIGHT_RECEIVE, -1);
        return kr;
    }
    kr = mach_port_move_member(task, pub->service, pub->set);
    if (kr == KERN_SUCCESS) {
        kr = mach_port_move_member(task, pub->notify, pub->set);
    }
    if (kr != KERN_SUCCESS) {
        mach_port_mod_refs(task, pub->notify, MACH_PORT_RIGHT_RECEIVE, -1);
        mach_port_mod_refs(task, pub->set, MACH_PORT_RIGHT_PORT_SET, -1);
    }
    return kr;
}

rmf_pub *rmf_pub_open(const char *service, char *err, size_t err_len)
{
    rmf_pub *pub = calloc(1, sizeof(*pub));
    mach_port_limits_t limits = { .mpl_qlimit = MACH_PORT_QLIMIT_LARGE };
    kern_return_t kr;

    kr = bootstrap_check_in(bootstrap_port, service, &pub->service);
    if (kr != KERN_SUCCESS) {
        snprintf(err, err_len, "bootstrap_check_in(%s): %s", service,
                 bootstrap_strerror(kr));
        free(pub);
        return NULL;
    }
    kr = make_ports(pub);
    if (kr != KERN_SUCCESS) {
        snprintf(err, err_len, "the ports of %s: %s", service,
                 mach_error_string(kr));
        mach_port_mod_refs(mach_task_self(), pub->service,
                           MACH_PORT_RIGHT_RECEIVE, -1);
        free(pub);
        return NULL;
    }
    snprintf(pub->name, sizeof(pub->name), "%s", service);
    pub->newest_slot = -1;
    pub->format = RMF_FORMAT_BGRA;
    /* Releases must never be lost, or slots would stay busy for good. The
     * kernel's notices are send-once messages, which no queue limit stops. */
    mach_port_set_attributes(mach_task_self(), pub->service,
                             MACH_PORT_LIMITS_INFO, (mach_port_info_t)&limits,
                             MACH_PORT_LIMITS_INFO_COUNT);
    pub->queue = dispatch_queue_create("rmframes.publisher", NULL);
    pub->source = dispatch_source_create(DISPATCH_SOURCE_TYPE_MACH_RECV,
                                         pub->set, 0, pub->queue);
    dispatch_set_context(pub->source, pub);
    dispatch_source_set_event_handler_f(pub->source, rmf_pub_receive);
    dispatch_source_set_cancel_handler_f(pub->source, do_cancel_source);
    dispatch_resume(pub->source);
    return pub;
}

uint32_t rmf_pub_set_slots(rmf_pub *pub, IOSurfaceRef const *surfaces,
                           uint32_t count, uint32_t width, uint32_t height)
{
    return rmf_pub_set_slots_format(pub, surfaces, count, width, height,
                                    RMF_FORMAT_BGRA);
}

uint32_t rmf_pub_set_slots_format(rmf_pub *pub, IOSurfaceRef const *surfaces,
                                  uint32_t count, uint32_t width,
                                  uint32_t height, uint32_t format)
{
    slots_job *job = calloc(1, sizeof(*job));

    if (count > RMF_MAX_SLOTS) {
        count = RMF_MAX_SLOTS;
    }
    job->pub = pub;
    job->generation = atomic_fetch_add(&pub->generation, 1) + 1;
    job->count = count;
    job->width = width;
    job->height = height;
    job->format = format ? format : RMF_FORMAT_BGRA;
    for (uint32_t i = 0; i < count; i++) {
        job->surfaces[i] = (IOSurfaceRef)CFRetain(surfaces[i]);
    }
    atomic_store(&pub->slot_count, count);
    for (int slot = 0; slot < RMF_MAX_SLOTS; slot++) {
        atomic_store(&pub->holders[slot], 0);
    }
    dispatch_async_f(pub->queue, job, do_set_slots);
    return job->generation;
}

int rmf_pub_acquire_range(rmf_pub *pub, uint32_t first_slot, uint32_t end_slot,
                          uint32_t *generation)
{
    uint32_t count = atomic_load(&pub->slot_count);
    if (end_slot > count) {
        end_slot = count;
    }
    if (first_slot >= end_slot) {
        return -1;
    }
    uint32_t span = end_slot - first_slot;
    uint32_t start = atomic_load(&pub->next) % span;

    for (uint32_t k = 0; k < span; k++) {
        uint32_t slot = first_slot + ((start + k) % span);
        uint32_t old = atomic_load(&pub->holders[slot]);

        /* The queue may mark the slot meanwhile; then it is not free. */
        while (old == 0) {
            if (atomic_compare_exchange_weak(&pub->holders[slot], &old,
                                             RMF_DRAWING)) {
                atomic_fetch_add(&pub->drawn[slot], 1);
                if (atomic_load(&pub->stale_slots) & (1u << slot)) {
                    atomic_fetch_and(&pub->stale_slots, ~(1u << slot));
                }
                atomic_store(&pub->next, (start + k + 1) % span);
                *generation = atomic_load(&pub->generation);
                return (int)slot;
            }
        }
    }
    return -1;
}

int rmf_pub_acquire(rmf_pub *pub, uint32_t *generation)
{
    return rmf_pub_acquire_range(pub, 0, RMF_MAX_SLOTS, generation);
}

int rmf_pub_acquire_slot(rmf_pub *pub, int slot, uint32_t *generation)
{
    uint32_t count = atomic_load(&pub->slot_count);
    if (slot < 0 || (uint32_t)slot >= count) {
        return -1;
    }
    uint32_t old = 0;
    if (!atomic_compare_exchange_strong(&pub->holders[slot], &old,
                                        RMF_DRAWING)) {
        return -1;
    }
    atomic_fetch_add(&pub->drawn[slot], 1);
    if (atomic_load(&pub->stale_slots) & (1u << slot)) {
        atomic_fetch_and(&pub->stale_slots, ~(1u << slot));
    }
    *generation = atomic_load(&pub->generation);
    return slot;
}

bool rmf_pub_slot_in_use(rmf_pub *pub, int slot)
{
    uint32_t count = atomic_load(&pub->slot_count);
    if (slot < 0 || (uint32_t)slot >= count) {
        return false;
    }
    return atomic_load(&pub->holders[slot]) != 0;
}

void rmf_pub_publish(rmf_pub *pub, uint32_t generation, int slot,
                     uint64_t host_time)
{
    publish_job *job = malloc(sizeof(*job));

    job->pub = pub;
    job->generation = generation;
    job->slot = slot;
    job->sequence = atomic_fetch_add(&pub->sequence, 1) + 1;
    job->host_time = host_time;
    job->signal_value = 0;
    job->completed = true;
    dispatch_async_f(pub->queue, job, do_publish);
}

uint64_t rmf_pub_publish_gpu(rmf_pub *pub, uint32_t generation, int slot,
                             uint64_t host_time, uint64_t signal_value)
{
    publish_job *job = malloc(sizeof(*job));
    uint64_t sequence = atomic_fetch_add(&pub->sequence, 1) + 1;

    job->pub = pub;
    job->generation = generation;
    job->slot = slot;
    job->sequence = sequence;
    job->host_time = host_time;
    job->signal_value = signal_value;
    job->completed = false;
    dispatch_async_f(pub->queue, job, do_publish_gpu);
    return sequence;
}

void rmf_pub_complete_gpu(rmf_pub *pub, uint32_t generation, int slot,
                          uint64_t host_time, uint64_t sequence, bool completed)
{
    publish_job *job = malloc(sizeof(*job));

    job->pub = pub;
    job->generation = generation;
    job->slot = slot;
    job->sequence = sequence;
    job->host_time = host_time;
    job->signal_value = 0;
    job->completed = completed;
    dispatch_async_f(pub->queue, job, do_complete_gpu);
}

void rmf_pub_cancel(rmf_pub *pub, uint32_t generation, int slot)
{
    if (rmf_slot_is_current(pub, generation, slot)) {
        atomic_fetch_and(&pub->holders[slot], ~RMF_DRAWING);
    }
}

void rmf_pub_counts(rmf_pub *pub, uint64_t *sent, uint64_t *dropped)
{
    *sent = atomic_load(&pub->sent);
    *dropped = atomic_load(&pub->dropped);
}

uint32_t rmf_pub_readers(rmf_pub *pub)
{
    return atomic_load(&pub->reader_count);
}

void rmf_pub_defer(rmf_pub *pub)
{
    /* DRAWING and reader holds stay put. Acquire clears just its own bit. */
    atomic_store(&pub->stale_slots, (1u << RMF_MAX_SLOTS) - 1);
}

uint64_t rmf_pub_ignored(rmf_pub *pub)
{
    return atomic_load(&pub->ignored);
}

static void do_set_cursor_glyph(void *opaque)
{
    cursor_glyph_job *job = opaque;
    rmf_pub *pub = job->pub;

    free(pub->cursor_pixels);
    pub->cursor_pixels = job->pixels;
    pub->cursor_w = job->width;
    pub->cursor_h = job->height;
    pub->cursor_hot_x = job->hot_x;
    pub->cursor_hot_y = job->hot_y;
    pub->cursor_bytes = job->byte_count;
    pub->has_cursor_glyph = true;
    for (int i = 0; i < RMF_MAX_READERS; i++) {
        send_cursor_glyph(pub, i);
    }
    free(job);
}

static void do_set_cursor_state(void *opaque)
{
    cursor_state_job *job = opaque;
    rmf_pub *pub = job->pub;

    pub->cursor_x = job->x;
    pub->cursor_y = job->y;
    pub->cursor_shown = job->shown;
    pub->has_cursor_state = true;
    for (int i = 0; i < RMF_MAX_READERS; i++) {
        send_cursor_state(pub, i);
    }
    free(job);
}

void rmf_pub_set_cursor_glyph(rmf_pub *pub, const uint8_t *pixels,
                              uint32_t width, uint32_t height,
                              uint32_t hot_x, uint32_t hot_y)
{
    if (!pub || !pixels || width == 0 || height == 0 ||
        width > RMF_CURSOR_MAX_SIDE || height > RMF_CURSOR_MAX_SIDE) {
        return;
    }
    uint32_t bytes = width * height * 4u;
    uint8_t *copy = malloc(bytes);
    if (!copy) {
        return;
    }
    memcpy(copy, pixels, bytes);
    cursor_glyph_job *job = malloc(sizeof(*job));
    if (!job) {
        free(copy);
        return;
    }
    job->pub = pub;
    job->pixels = copy;
    job->width = width;
    job->height = height;
    job->hot_x = hot_x;
    job->hot_y = hot_y;
    job->byte_count = bytes;
    dispatch_async_f(pub->queue, job, do_set_cursor_glyph);
}

void rmf_pub_set_cursor_state(rmf_pub *pub, int32_t x, int32_t y, bool shown)
{
    if (!pub) {
        return;
    }
    cursor_state_job *job = malloc(sizeof(*job));
    if (!job) {
        return;
    }
    job->pub = pub;
    job->x = x;
    job->y = y;
    job->shown = shown;
    dispatch_async_f(pub->queue, job, do_set_cursor_state);
}

static void do_close(void *opaque)
{
    dispatch_source_t source = opaque;

    dispatch_source_cancel(source);
    dispatch_release(source);
}

void rmf_pub_close(rmf_pub *pub)
{
    /* Cancel after the queued publishes. Only the source's cancel handler
     * knows when the last receive has finished and can free pub. */
    dispatch_queue_t queue = pub->queue;
    dispatch_async_f(queue, pub->source, do_close);
    dispatch_release(queue);
}
