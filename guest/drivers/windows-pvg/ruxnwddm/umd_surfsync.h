// SPDX-License-Identifier: MIT
//
// Cross-process reader-writer synchronization for shared display surfaces
// (Local\RuxnSurfSync).
//
// Because ruxnumd.dll submits GPU work directly to per-process Kosmodrom
// contexts without pfnRenderCb allocation tracking, dxgkrnl/DXGI does not
// know when the compositor (dwm.exe, D3D11) is actively sampling an
// application's flip-model backbuffer, and may recycle that backbuffer back
// to a fast application (e.g. a 2-buffer swapchain at high FPS) while DWM's
// GPU composite is still reading it.
//
// Writers (D3D12/D3D11 apps) hold a write reference on surface_token from the
// first GPU submission touching it until GPU completion of the present (or
// transition back to PRESENT); readers (DWM / processes sampling an opened
// surface) hold a read reference from SRV bind / copy until GPU completion of
// the reader's present. Uncontended acquires are a single atomic CAS.

#ifndef RUXNWDDM_UMD_SURFSYNC_H
#define RUXNWDDM_UMD_SURFSYNC_H

#include <windows.h>

#define UMD_SURFSYNC_FRAME_MAX	32

void umd_surfsync_read_begin(ULONG64 token);
void umd_surfsync_read_end(ULONG64 token);
void umd_surfsync_write_begin(ULONG64 token);
void umd_surfsync_write_end(ULONG64 token);
void umd_surfsync_log_stats(const char *who);

#endif
