// SPDX-License-Identifier: GPL-2.0-only OR MIT
//
// The adapter's clients and what they hold: surfaces, shared by token, and
// the pointer's picture and place. Only the pvg_*.c files look inside these.
//
// A client stands for each kernel device a program makes on our adapter
// (D3DKMTCreateDevice, or the Direct3D runtime's own): it gets one when it
// first sends a surface control (pvg_client.c), and the device's end is the
// client's end. One more client belongs to the driver itself and has no
// process: the display's, which holds the surfaces that allocations are
// made over and that Windows flips to (flip.c).

#ifndef RUXNWDDM_PVG_H
#define RUXNWDDM_PVG_H

#include "ruxnwddm.h"
#include "ruxnpvg_ioctl.h"

typedef struct _RUXNWDDM_PVG RUXNWDDM_PVG;
typedef struct _RUXNWDDM_CLIENT RUXNWDDM_CLIENT;

struct pvg_surface;

// A client: a kernel device of a program, or the display's own (process
// NULL). Lock order: the adapter's clients_lock, a client's lock, the
// surfaces' lock.
struct _RUXNWDDM_CLIENT {
	RUXNWDDM_PVG *pvg;
	LIST_ENTRY link;	// among the adapter's clients, under clients_lock
	BOOLEAN listed;
	// Held across a whole control and across the client's end.
	RUXNWDDM_LOCK lock;
	PEPROCESS process;	// the maker, referenced; NULL for the display's
	// Surfaces by handle less one; a destroyed one leaves a hole.
	struct pvg_surface *surfaces[RUXNPVG_MAX_SURFACES];
	ULONG surface_count;
};

// A surface: device pages (16 KiB chunks, not necessarily contiguous),
// mapped into the process that made it with an MDL. Shared by token; the
// display's client imports the ones Windows scans out. Kosmodrom registers
// its pages with the helper when it is first shown or laid under a region
// (pvg_kosm_surface.c).
struct pvg_surface {
	PMDL mdl;
	PVOID user;		// where it is mapped in the maker, or NULL
	RUXNWDDM_CLIENT *maker;	// NULL once the maker let it go
	ULONG holders;		// clients that hold it, the maker among them
	ULONG64 token;		// 0 while not exported
	LIST_ENTRY exported;	// on the adapter's list while it has a token
	ULONG width;
	ULONG height;
	ULONG pitch;
	ULONG format;		// PVG_FORMAT_*
	ULONG pixel_bytes;	// 4 or 8
	ULONG64 bytes;		// a whole number of device pages
	// Its user mapping could not be undone: its memory is never given back.
	BOOLEAN kept;
	struct _RUXNWDDM_KOSM *kosm_owner;	// instance that registered these pages
	ULONG kosm_id;
	RUXNWDDM_PAGES kosm_table;
	ULONG64 kosm_free_seq;
	LIST_ENTRY kosm_link;
	volatile LONG kosm_regions;	// includes region creation until its publication
	BOOLEAN dispose_pending;
	BOOLEAN forget_pages;
};

// The pointer as Windows last set it, between DxgkDdiSetPointer* and the
// flip worker that sends it to the display (pvg_kosm_display.c). The lock
// guards the staging buffer and the dirty flags.
struct pvg_cursor {
	KSPIN_LOCK lock;
	ULONG *staging;
	ULONG w;
	ULONG h;
	ULONG hot_x;
	ULONG hot_y;
	INT x;
	INT y;
	BOOLEAN visible;
	BOOLEAN glyph_dirty;
	BOOLEAN show_dirty;
	BOOLEAN pos_dirty;
};

// What the surfaces have done, for the PVG_INFO escape. Bumped with
// Interlocked calls.
typedef struct _RUXNWDDM_SURFACE_COUNTS {
	volatile LONG64 surfaces;
	volatile LONG64 surfaces_freed;
	volatile LONG64 surfaces_kept;
	volatile LONG64 surface_bytes;
	volatile LONG64 exports;
	volatile LONG64 imports;
	volatile LONG64 imports_refused;
	volatile LONG64 import_releases;
	volatile LONG64 exported_now;
	volatile LONG64 holders_now;
	volatile LONG64 outlived_maker;
} RUXNWDDM_SURFACE_COUNTS;

struct _RUXNWDDM_PVG {
	RUXNWDDM_ADAPTER *adapter;

	RUXNWDDM_LOCK clients_lock;
	LIST_ENTRY clients;
	// Surfaces may be made: the adapter is started and powered. Set at
	// start and power-up, cleared at power-down.
	volatile LONG powered;
	volatile LONG64 power_downs, power_ups;	// D3 and back, as the graphics kernel asks

	// Guards every surface's token and holders, the list of exported
	// surfaces, and a surface's registration with Kosmodrom across adapter
	// starts.
	RUXNWDDM_LOCK surfaces_lock;
	LIST_ENTRY exported;
	RUXNWDDM_SURFACE_COUNTS counts;

	struct pvg_cursor cursor;

	// The display's own client (flip.c), made at start.
	RUXNWDDM_CLIENT *display_client;
};

// pvg_client.c: clients, the surface controls, power.
void pvg_init(RUXNWDDM_PVG *pvg, RUXNWDDM_ADAPTER *a);
NTSTATUS pvg_start(RUXNWDDM_PVG *pvg);
void pvg_power_down(RUXNWDDM_PVG *pvg);
void pvg_power_up(RUXNWDDM_PVG *pvg);
RUXNWDDM_CLIENT *pvg_client_create(RUXNWDDM_PVG *pvg, BOOLEAN own_process);
void pvg_client_close(RUXNWDDM_CLIENT *client);
NTSTATUS pvg_escape(RUXNWDDM_PVG *pvg, RUXNWDDM_CLIENT **client_slot, void *data, UINT size);
ULONG64 pvg_open_clients(RUXNWDDM_PVG *pvg);

#define PVG_FORMAT_BGRA		0x42475241u	// "BGRA"
#define PVG_FORMAT_RGB10	0x52313041u	// RGB10A2 storage
#define PVG_FORMAT_BGR10	0x6c313072u	// BGR10A2 storage
#define PVG_FORMAT_RGHA		0x52476841u	// "RGhA" (RGBA16Float)

// pvg_surface.c
NTSTATUS pvg_surface_create(RUXNWDDM_CLIENT *client, ULONG width, ULONG height,
			    ULONG format, ULONG pixel_bytes, struct pvg_surface **out);
NTSTATUS pvg_surface_export(RUXNWDDM_CLIENT *client, struct pvg_surface *surface,
			    ULONG64 *token);
NTSTATUS pvg_surface_import(RUXNWDDM_CLIENT *client, ULONG64 token, struct pvg_surface **out);
NTSTATUS pvg_surface_hold_token(RUXNWDDM_PVG *pvg, ULONG64 token, struct pvg_surface **out);
NTSTATUS pvg_surface_map_user(struct pvg_surface *surface);
void pvg_surface_release(RUXNWDDM_CLIENT *client, struct pvg_surface *surface);
void pvg_surface_hold(RUXNWDDM_PVG *pvg, struct pvg_surface *surface);
void pvg_surface_drop(RUXNWDDM_PVG *pvg, struct pvg_surface *surface);
void pvg_surface_dispose(RUXNWDDM_PVG *pvg, struct pvg_surface *surface);
void pvg_surface_forget(RUXNWDDM_PVG *pvg, struct pvg_surface *surface);

// pvg_cursor.c
void pvg_cursor_init(RUXNWDDM_PVG *pvg);
void pvg_cursor_free(RUXNWDDM_PVG *pvg);
NTSTATUS pvg_cursor_set_shape(RUXNWDDM_PVG *pvg, const DXGKARG_SETPOINTERSHAPE *args);
NTSTATUS pvg_cursor_set_position(RUXNWDDM_PVG *pvg, const DXGKARG_SETPOINTERPOSITION *args);

// pvg_kosm.c / pvg_kosm_ctx.c
NTSTATUS kosm_start(RUXNWDDM_ADAPTER *a);
void kosm_stop(RUXNWDDM_ADAPTER *a);
void kosm_irq(struct _RUXNWDDM_KOSM *kosm);
void kosm_dpc(struct _RUXNWDDM_KOSM *kosm);
NTSTATUS kosm_escape(RUXNWDDM_ADAPTER *a, RUXNWDDM_DEVICE *dev, void *data, UINT size);
void kosm_device_close(RUXNWDDM_DEVICE *dev);
BOOLEAN kosm_calibrate_clock(RUXNWDDM_ADAPTER *a, UINT64 *gpu_clock,
			     UINT64 *cpu_clock, UINT64 *gpu_freq);

// pvg_kosm_display.c
BOOLEAN kosm_display_all(RUXNWDDM_ADAPTER *a);
void kosm_display_take(RUXNWDDM_ADAPTER *a);
void kosm_display_release(RUXNWDDM_ADAPTER *a);
BOOLEAN kosm_display_show(RUXNWDDM_ADAPTER *a, struct pvg_surface *surface);
void kosm_display_flush_cursor(RUXNWDDM_ADAPTER *a, RUXNWDDM_PVG *pvg);
void kosm_display_poll_modes(RUXNWDDM_ADAPTER *a);

#endif
