// SPDX-License-Identifier: MIT
// Optional composition target for a legacy window with no GPU blt destination.
#pragma once
#ifdef __cplusplus
extern "C" {
#endif
struct umd_compose;
struct umd_compose *umd_compose_start(HWND hwnd, UINT width, UINT height, BOOL *busy);
void umd_compose_stop(struct umd_compose *c);
void umd_compose_note(const ULONG64 *token);
void umd_compose_presented(ULONG64 token);
BOOL umd_compose_worker(void);
ULONG64 umd_compose_acquire(struct umd_compose *c);
void umd_compose_submit(struct umd_compose *c, BOOL drawn);
#ifdef __cplusplus
}
#endif
