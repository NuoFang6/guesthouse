/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0 */
/*
 * Mach IOSurface receiver for zero-copy hardware video decode in guesthouse-pvg-host.
 * Listens on VM-scoped bootstrap service guesthouse.<id>.vdec, manages a bounded
 * 32-slot LRU/refcounted IOSurface table with back-pressure and crash teardown,
 * and forwards imported surfaces to libkosm_host.dylib.
 */
#ifndef PVG_VDEC_IMPORT_H
#define PVG_VDEC_IMPORT_H

#include <IOSurface/IOSurface.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct pvg_vdec_import pvg_vdec_import;

typedef int (*pvg_vdec_bind_fn)(void *ctx, uint32_t surface_handle,
                                IOSurfaceRef surface, uint32_t width,
                                uint32_t height, uint32_t fourcc, uint64_t pts);

typedef int (*pvg_vdec_unbind_fn)(void *ctx, uint32_t surface_handle);

typedef struct pvg_vdec_stats {
    uint64_t imported;
    uint64_t released;
    uint64_t lru_evictions;
    uint64_t backpressure_full;
    uint64_t decoder_deaths;
    uint64_t ignored;
    uint64_t last_handoff_ns;
    uint64_t max_handoff_ns;
    uint64_t sum_handoff_ns;
    uint32_t active;
    uint32_t pinned;
    uint32_t capacity;
    uint32_t reserved;
} pvg_vdec_stats;

pvg_vdec_import *pvg_vdec_import_open(const char *service,
                                      pvg_vdec_bind_fn bind_fn,
                                      pvg_vdec_unbind_fn unbind_fn,
                                      void *cb_ctx,
                                      char *err,
                                      size_t err_len);

void pvg_vdec_import_close(pvg_vdec_import *srv);

/* Pins a live surface handle so it stays valid even across FREE_SURFACE or
 * decoder SIGKILL. Returns a retained (+1) IOSurfaceRef or NULL. */
IOSurfaceRef pvg_vdec_import_pin(pvg_vdec_import *srv, uint32_t surface_handle);

/* Releases one pin acquired by pvg_vdec_import_pin and finalizes the slot if
 * it was orphaned while pinned. */
void pvg_vdec_import_unpin(pvg_vdec_import *srv, uint32_t surface_handle);

void pvg_vdec_import_stats(pvg_vdec_import *srv, pvg_vdec_stats *out);

#ifdef __cplusplus
}
#endif

#endif /* PVG_VDEC_IMPORT_H */
