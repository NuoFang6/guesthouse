// SPDX-License-Identifier: MIT
//
// ruxnwddm's escapes on this process's kernel device (pvg_kmt.c).

#ifndef PVG_KMT_H
#define PVG_KMT_H

#include <stdbool.h>

typedef void (*pvg_kmt_log_fn)(const char *line);

// Finds our adapter and makes this process's kernel device on it. Once per
// process; true if already done.
bool pvg_kmt_open(pvg_kmt_log_fn log);
LUID pvg_kmt_adapter_luid(void);
// One of the driver's controls (RUXNPVG_IOCTL_*): in_size bytes in, up to
// out_size bytes out. *status is the driver's NTSTATUS for it; false unless
// it is 0.
bool pvg_kmt_control(DWORD code, const void *in, DWORD in_size, void *out, DWORD out_size,
		     LONG *status);
// A log line for the driver to keep (klog.c), once the adapter is found.
// False when the driver keeps none: the caller then stops sending.
bool pvg_kmt_log(const char *text, unsigned length);
// One of Kosmodrom's escapes (RUXNWDDM_ESCAPE_KOSM_*) on the device.
bool pvg_kmt_kosm_escape(unsigned command, void *buf, unsigned size, LONG *status);

#endif
