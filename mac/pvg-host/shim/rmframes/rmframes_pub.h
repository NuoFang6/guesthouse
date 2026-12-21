/*
 * rmframes, the publishing side. See rmframes.h for the protocol.
 *
 * SPDX-License-Identifier: MIT
 * Copyright (c) 2026 RUXN LLC and contributors
 *
 * The same files are built into QEMU's apple-gfx device (qemu-frames.diff),
 * guesthouse-pvg-host and testsource, so they all speak the protocol the
 * same way: rmframes_pub.c and rmframes_recv.c, with rmframes_pub_internal.h
 * between them.
 *
 * Use from one drawing thread:
 *   rmf_pub_set_slots()  when the picture gets a new size
 *   rmf_pub_acquire()    before drawing a frame: a slot, or -1 to draw elsewhere
 *   rmf_pub_publish()    once the slot's frame is drawn (from any thread)
 *   rmf_pub_cancel()     if the drawing failed
 * Messages from readers are taken on a queue of the publisher's own.
 */
#ifndef RMFRAMES_PUB_H
#define RMFRAMES_PUB_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <IOSurface/IOSurfaceRef.h>

typedef struct rmf_pub rmf_pub;

/* Checks in `service` with the bootstrap server. NULL on failure, with the
 * reason in err. */
rmf_pub *rmf_pub_open(const char *service, char *err, size_t err_len);

/* The slots for the current picture size (count at most RMF_MAX_SLOTS). The
 * surfaces are retained; slots of the old size are no longer handed out.
 * Returns the new generation. */
uint32_t rmf_pub_set_slots(rmf_pub *pub, IOSurfaceRef const *surfaces,
                           uint32_t count, uint32_t width, uint32_t height);

/* Same as rmf_pub_set_slots, specifying an RMF_FORMAT_* pixel format. */
uint32_t rmf_pub_set_slots_format(rmf_pub *pub, IOSurfaceRef const *surfaces,
                                  uint32_t count, uint32_t width,
                                  uint32_t height, uint32_t format);

/* A slot that no reader holds, now marked busy, and its generation; -1 when
 * there are no slots or readers hold them all. A slot is handed out with no
 * reader there too: the newest frame is then kept in it for a reader that
 * comes later, and slots are handed out in turn, so the newest one is the
 * last to be drawn over. */
int rmf_pub_acquire(rmf_pub *pub, uint32_t *generation);

/* Like rmf_pub_acquire, restricted to slots in [first_slot, end_slot). */
int rmf_pub_acquire_range(rmf_pub *pub, uint32_t first_slot, uint32_t end_slot,
                          uint32_t *generation);

/* Acquires one specific slot if and only if no reader holds it and it is not
 * currently RMF_DRAWING. Returns `slot` on success, or -1 if contended or out
 * of range. */
int rmf_pub_acquire_slot(rmf_pub *pub, int slot, uint32_t *generation);

/* True when `slot` is currently held by any reader or RMF_DRAWING. */
bool rmf_pub_slot_in_use(rmf_pub *pub, int slot);

/* The frame in `slot` is drawn: send it to every reader. host_time is
 * mach_absolute_time() at drawing. */
void rmf_pub_publish(rmf_pub *pub, uint32_t generation, int slot,
                     uint64_t host_time);

/* Two-phase GPU-synchronized publish: send immediately to readers capable of
 * waiting on `signal_value` while leaving the slot marked busy, and return the
 * allocated frame sequence number. */
uint64_t rmf_pub_publish_gpu(rmf_pub *pub, uint32_t generation, int slot,
                             uint64_t host_time, uint64_t signal_value);

/* On success send a completed frame (signal_value = 0) to CPU readers
 * and to sync readers that missed this announcement and saw no newer one.
 * Cache the result for late joiners. Always clear RMF_DRAWING. */
void rmf_pub_complete_gpu(rmf_pub *pub, uint32_t generation, int slot,
                          uint64_t host_time, uint64_t sequence, bool completed);

/* Nothing was drawn into `slot` after all. */
void rmf_pub_cancel(rmf_pub *pub, uint32_t generation, int slot);

/* Updates the guest hardware cursor glyph (premultiplied BGRA, width*height*4 bytes)
 * and broadcasts it asynchronously to readers that advertised RMF_HELLO_CURSOR. */
void rmf_pub_set_cursor_glyph(rmf_pub *pub, const uint8_t *pixels,
                              uint32_t width, uint32_t height,
                              uint32_t hot_x, uint32_t hot_y);

/* Updates the guest hardware cursor coordinates and visibility, broadcasting to
 * cursor-capable readers. */
void rmf_pub_set_cursor_state(rmf_pub *pub, int32_t x, int32_t y, bool shown);

/* Counters for a log line: frame messages sent to readers (one frame sent to
 * two readers counts two), and those that could not be (a reader's queue was
 * full or it went away). */
void rmf_pub_counts(rmf_pub *pub, uint64_t *sent, uint64_t *dropped);

/* How many readers there are now. */
uint32_t rmf_pub_readers(rmf_pub *pub);

/* Drawing thread. Hide cached and outstanding older pictures from new
 * readers until a new draw is published. */
void rmf_pub_defer(rmf_pub *pub);

/* Messages taken and not acted on: malformed, from no reader, or a notice
 * where only readers' messages may come. A few are usual (a late RELEASE);
 * many say something is sending what it should not. */
uint64_t rmf_pub_ignored(rmf_pub *pub);

void rmf_pub_close(rmf_pub *pub);

#endif
