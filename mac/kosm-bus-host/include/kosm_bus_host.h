/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0-or-later
 *
 * C FFI for the shared macOS Kosm-Bus v1.0 host core (`libkosm_bus_host.a`).
 *
 * Used identically by QEMU (`hw/misc/kosm-bus.c`) via C FFI and natively
 * by `guesthouse-vmm` via the Rust `rlib` crate.
 */

#ifndef KOSM_BUS_HOST_H
#define KOSM_BUS_HOST_H 1

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct KosmBusHost KosmBusHost;

/* Invoked from host worker threads or vm_state_change to assert MSI-X `vector`. */
typedef void (*KosmBusRaiseMsixFn)(void *opaque, uint32_t vector);

/* Returns current wrapping vtimer offset (host_counter - guest_cntvct). Optional. */
typedef uint64_t (*KosmBusClockOffsetFn)(void *opaque);

/* Service enablement bitmask for KosmBusHostConfig.service_mask (1 << KOSM_BUS_SVC_*). */
#define KOSM_BUS_HOST_SVC_INPUT   (1u << 2)
#define KOSM_BUS_HOST_SVC_FS      (1u << 3)
#define KOSM_BUS_HOST_SVC_STREAM  (1u << 4)
#define KOSM_BUS_HOST_SVC_NET     (1u << 5)
#define KOSM_BUS_HOST_SVC_AUDIO   (1u << 6)
#define KOSM_BUS_HOST_SVC_MEMCTRL (1u << 7)

typedef struct KosmBusHostConfig {
	const char *run_dir;
	uint32_t service_mask;
	uint32_t _reserved;
	KosmBusRaiseMsixFn raise_msix;
	KosmBusClockOffsetFn clock_offset;
	void *opaque;
} KosmBusHostConfig;

typedef struct KosmBusSliceInfo {
	int fd;
	uint64_t bar4_offset;
	uint64_t size;
	uint32_t service_id;
	uint32_t slice_id;
} KosmBusSliceInfo;

typedef struct KosmBusDoorbellInfo {
	int fd;
	uint32_t service_id;
	uint32_t queue_id;
	uint32_t bar0_offset;
} KosmBusDoorbellInfo;

/*
 * Creates a Kosm-Bus host instance rooted in `cfg->run_dir`, allocating SHM
 * slices, wake FIFOs, Unix listeners, and background kqueue worker threads.
 * On error, writes a NUL-terminated reason into `err_buf` (when non-NULL and
 * `err_cap > 0`) and returns NULL.
 */
KosmBusHost *kosm_bus_host_create(const KosmBusHostConfig *cfg, char *err_buf, size_t err_cap);

/*
 * Stops all worker threads, closes descriptors, removes run_dir files created
 * by this host, and frees `host`. Safe to call with NULL.
 */
void kosm_bus_host_destroy(KosmBusHost *host);

/* Resets device MMIO state and bumps service epochs. Safe to call with NULL. */
void kosm_bus_host_reset(KosmBusHost *host);

/*
 * Notifies the host of VM run-state transitions (pause/resume).
 * When `running` is true, updates the Admin Page clock seqlock using
 * `clock_offset` and asserts Admin MSI-X vector 0.
 */
void kosm_bus_host_vm_state_change(KosmBusHost *host, bool running);

/* Handles BAR 0 MMIO reads (Page 0 registers & 16 x 64 B Service Directory). */
uint64_t kosm_bus_host_mmio_read(KosmBusHost *host, uint64_t offset, uint32_t size);

/*
 * Handles BAR 0 MMIO writes (Page 0 registers, plus doorbell page writes at
 * 0x04000..0x44000 dispatched to kosm_bus_host_doorbell_kick).
 */
void kosm_bus_host_mmio_write(KosmBusHost *host, uint64_t offset, uint64_t value, uint32_t size);

/* Non-blocking doorbell kick for `(service_id, queue_id)` with optional hint `value`. */
void kosm_bus_host_doorbell_kick(KosmBusHost *host, uint32_t service_id, uint32_t queue_id,
                                 uint64_t value);

/*
 * Enumerates BAR 4 SHM slices owned by `host` (file descriptors remain valid
 * until `kosm_bus_host_destroy`).
 * If `out` is NULL, returns the total slice count.
 * Otherwise writes up to `max_count` entries into `out` and returns the count written.
 */
size_t kosm_bus_host_list_slices(const KosmBusHost *host, KosmBusSliceInfo *out, size_t max_count);

/*
 * Enumerates doorbell notification write-end FDs for ioeventfd registration
 * (file descriptors remain valid until `kosm_bus_host_destroy`).
 * If `out` is NULL, returns the total doorbell count.
 * Otherwise writes up to `max_count` entries into `out` and returns the count written.
 */
size_t kosm_bus_host_list_doorbells(const KosmBusHost *host, KosmBusDoorbellInfo *out,
                                    size_t max_count);

#ifdef __cplusplus
}
#endif

#endif /* KOSM_BUS_HOST_H */
