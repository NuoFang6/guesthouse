// SPDX-License-Identifier: MIT
//
// The monitor feed of ruxnumd.dll (umd_monitor.c): what Kosmodrom's Monitor
// page reads of a drawing process, one shared record a process and API
// (guest/drivers/windows-pvg/kosm_monitor_feed.h). api is a KOSM_FEED_API_* and kind a
// KOSM_FEED_NOTE_*.

#ifndef RUXNWDDM_UMD_MONITOR_H
#define RUXNWDDM_UMD_MONITOR_H

#include "kosm_monitor_feed.h"
#include "kosm_monitor_overlay.h"

// Private pixels in the format of the game's back buffer. Only FP16 needs
// a larger allocation. A successful read is paired with umd_monitor_drop.
struct umd_overlay {
	struct kosm_overlay_picture *picture;
	BYTE *data;
	UINT stride, row_bytes;
};

BOOL umd_monitor_active(UINT api);
BOOL umd_monitor_read(UINT api, UINT width, UINT height, DXGI_FORMAT fmt, struct umd_overlay *out);
void umd_monitor_drop(struct umd_overlay *overlay);

// A device was made: its DDI interface version, for the record's api_detail
// (the last device made before the record is opened gives it).
void umd_monitor_device(UINT api, UINT interface_version);
// A picture was handed to the kernel to be shown: the shown buffer's size
// (0 when not known) and the present's flip interval
// (DXGI_DDI_FLIP_INTERVAL_TYPE).
void umd_monitor_shown(UINT api, UINT width, UINT height, UINT flip_interval);
// Something the program asked for that the driver does not do, by name.
void umd_monitor_note(UINT api, UINT kind, const char *name);

#endif
