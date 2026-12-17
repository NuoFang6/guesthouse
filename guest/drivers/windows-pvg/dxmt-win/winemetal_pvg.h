/* SPDX-License-Identifier: MIT */
/* What winemetal_pvg.c shares with the stubs gen_stubs.py writes, with
 * wm_shader.c and with wm_surface.c. */
#ifndef WINEMETAL_PVG_H
#define WINEMETAL_PVG_H

#include <stdbool.h>
#include <windows.h>
#include <stdint.h>

void pvg_log(const char *format, ...);
// wm_gaps.c, the diagnostic RUXN_WM_COMPLETED_GAPS=FILE. wm_gaps_lock takes the lock and, with the
// diagnostic on, counts how long that took (0: a fence's value is read, 1: an event is bound to a
// value, 2: a command buffer is waited for or asked its status).
void wm_gaps_start(void);
void wm_gaps_lock(unsigned kind);
// A line for the user-mode driver's log (RUXNUMD_LOG) as well.
void wm_umd_line(const char *line);
// wm_shader.c: whether the triangle's stand-in answers for the shader
// compiler (RUXN_SHADERS=standin).
bool wm_shader_standin(void);

// Each flag guards only a diagnostic line. After the first call, avoid
// writing the cache line again on every retain, release or encoder call.
static inline bool wm_first_call(LONG *once)
{
	return !__atomic_load_n(once, __ATOMIC_RELAXED) && !InterlockedExchange(once, 1);
}

// One of the driver's controls of a surface (ruxnpvg_ioctl.h), sent on this
// process's kernel device.
BOOL wm_control(const char *what, DWORD code, const void *in, DWORD in_size, void *out, DWORD out_size);
bool wm_open_device(void);
uint32_t wm_base_format(uint32_t format);
uint32_t wm_depth_format(uint32_t format);
uint32_t wm_stencil_format(uint32_t format);

// wm_surface.c: the device surfaces textures lie over, for the user-mode
// driver.
struct WMTTextureInfo;
bool wm_surface_wanted(const struct WMTTextureInfo *info);
bool wm_surface_acquire(const struct WMTTextureInfo *info, ULONG *handle_out, ULONG64 *token_out);
void wm_surface_release(ULONG handle);

#endif
