// SPDX-License-Identifier: MIT
//
// The private data of ruxnwddm's escapes, shared by the driver, the
// user-mode drivers and wddmtool. A program reaches the driver with
// D3DKMTEscape on the adapter; the private data starts with this header and
// the driver answers in the same buffer. Programs built against an earlier
// copy of this file are still answered: an escape keeps its number and its
// structure's layout, and a field that has gone out of use stays as a
// reserved one that reads 0.

#ifndef RUXNWDDM_ESCAPE_H
#define RUXNWDDM_ESCAPE_H

// The surface controls' structures. In user mode their codes need winioctl.h.
#ifndef _KERNEL_MODE
#include <winioctl.h>
#endif
#include "ruxnpvg_ioctl.h"

// "RXWD", so that a stray escape from another program is refused.
#define RUXNWDDM_ESCAPE_MAGIC		0x44575852u
#define RUXNWDDM_ESCAPE_VERSION		1

// What the escape asks.
#define RUXNWDDM_ESCAPE_INFO		1	// the counters below, no device access
#define RUXNWDDM_ESCAPE_UMD_NOTE	4	// the user-mode driver reports an event
#define RUXNWDDM_ESCAPE_PVG		5	// a surface control (pvg_client.c)
#define RUXNWDDM_ESCAPE_PVG_INFO	6	// the clients', surfaces' and flips' counters
#define RUXNWDDM_ESCAPE_BLT_DEST	7	// where this process's blt presents of a surface go
#define RUXNWDDM_ESCAPE_ALLOCATIONS	8	// the live allocations, made and opened (alloc_list.c)
#define RUXNWDDM_ESCAPE_LOG		9	// a line of a process that cannot write a log (klog.c)
#define RUXNWDDM_ESCAPE_LOG_READ	10	// those lines read back; administrators only
#define RUXNWDDM_ESCAPE_MY_SURFACES	11	// live surface tokens of the calling process (alloc_list.c)
// 2, 3 and 12 are not used.
#define RUXNWDDM_ESCAPE_KOSM_INFO	13	// Kosmodrom BAR 4 & kernel transport counters
#define RUXNWDDM_ESCAPE_KOSM_OPEN	14	// open Kosmodrom context + map blocks/doorbell
#define RUXNWDDM_ESCAPE_KOSM_REGION	15	// allocate/import GUEST or SURFACE Kosmodrom region
#define RUXNWDDM_ESCAPE_KOSM_REGION_FREE 16	// release a Kosmodrom region
#define RUXNWDDM_ESCAPE_KOSM_WAIT	17	// wait on queue/event/compl/values_seq/consumed
#define RUXNWDDM_ESCAPE_KOSM_EVENT_BIND	18	// bind a Win32 event HANDLE to a queue commit or event slot
#define RUXNWDDM_ESCAPE_KOSM_CLOSE	19	// close the calling device's Kosmodrom context
#define RUXNWDDM_ESCAPE_KOSM_DOORBELL	20	// kernel-side BAR 4 doorbell ring fallback

#define RUXNWDDM_ESCAPE_VIDEO		21	// video_request and inline data (vdec_request.h)

// What the user-mode driver reports: which event (UMD_NOTE_* in umd.h), a
// value, and the process it happened in. Kept as counters and last values.
#define RUXNWDDM_UMD_NOTES		8

struct ruxnwddm_escape_header {
	unsigned int magic;
	unsigned int version;
	unsigned int command;
	unsigned int status;		// the driver's NTSTATUS for this escape
};

// The framebuffer the bugcheck screen is written to.
#define RUXNWDDM_SCANOUT_NONE		0
#define RUXNWDDM_SCANOUT_EFB		2	// the firmware's, found by the bank on BAR 4

struct ruxnwddm_escape_info {
	struct ruxnwddm_escape_header header;
	unsigned int driver_version;	// 0xMMmmpppp
	unsigned int scanout;		// RUXNWDDM_SCANOUT_*
	unsigned int post_status;	// what DxgkCbAcquirePostDisplayOwnership returned
	unsigned int post_width, post_height, post_pitch, post_format;
	unsigned long long post_address;
	unsigned int width, height, pitch;	// the mode in use
	unsigned int efb_page, efb_bytes, efb_depth, efb_mode;	// the bank as read at start
	unsigned int reserved0[2];
	unsigned int interrupt_messages;
	unsigned int source_visible;
	unsigned int commits;		// CommitVidPn calls that set a mode
	unsigned int power_state;	// DEVICE_POWER_STATE of the adapter
	unsigned long long reserved1[10];
	unsigned long long irqs;	// message 2, as the interrupt routine took it
	unsigned int reserved2[2];
	unsigned long long reserved3[3];
	unsigned int model;		// 2: render and display
	unsigned int vsync_enabled;
	unsigned long long devices, contexts, processes;
	unsigned long long allocations, allocations_freed, primaries;
	unsigned long long submits, paging_submits, paging_ops, paging_skipped;
	unsigned long long fences_written, fences_lost, kernel_presents;
	unsigned long long flips, vsyncs;
	unsigned int umd_count[RUXNWDDM_UMD_NOTES];
	unsigned int umd_value[RUXNWDDM_UMD_NOTES];
	unsigned int umd_process[RUXNWDDM_UMD_NOTES];
};

struct ruxnwddm_escape_note {
	struct ruxnwddm_escape_header header;
	unsigned int what;
	unsigned int value;
	unsigned int process;
	unsigned int reserved;
};

// Where the kernel's blt presents of one of this process's surfaces went:
// the compositor's surface for the window (blt_present.c), so that the
// user-mode driver copies into it on the device (umd_blt.c).
struct ruxnwddm_escape_blt_dest {
	struct ruxnwddm_escape_header header;
	unsigned long long src_token;	// in: the presented surface's token
	unsigned long long dst_token;	// out: 0 if no blt of it was seen
	unsigned int width, height, format;	// out: the destination's
	unsigned int cpu_read;	// out: a standard CPU target without an exported surface
	int src_left, src_top, src_right, src_bottom;
	int dst_left, dst_top, dst_right, dst_bottom;
};

// A surface control (RUXNPVG_IOCTL_* of ruxnpvg_ioctl.h), sent on a kernel
// device the program made on our adapter. data holds the control's input,
// in_length bytes of it; the driver writes the control's output over it and
// says how long it is. The private data's size is this structure's and
// capacity's together. The control's own NTSTATUS comes back in
// header.status.
struct ruxnwddm_escape_pvg {
	struct ruxnwddm_escape_header header;
	unsigned int code;		// in: RUXNPVG_IOCTL_*
	unsigned int in_length;		// in
	unsigned int out_length;	// out
	unsigned int capacity;		// in: bytes of data
	unsigned char data[];
};

// Admin diagnostics: correlate Kosm mappings across contexts. Never return
// an export capability here. The low word only identifies a sample in a run.
#define RUXNWDDM_MAPPING_SAMPLES 64
struct ruxnwddm_mapping_sample {
	unsigned int process, context, mapping, token_low, width, height;
};

// What the clients, the surfaces and the flips have done since the driver
// loaded. With every program closed, surfaces = surfaces_freed +
// surfaces_kept, surface_bytes is what the kept ones hold, imports =
// import_releases and exported_now = holders_now = 0. The driver fills as
// much of this as the caller has room for.
struct ruxnwddm_escape_pvg_info {
	struct ruxnwddm_escape_header header;
	unsigned long long reserved0[10];
	unsigned long long open_clients;	// kernel devices with surfaces of their own, and the display's
	unsigned long long reserved1[14];
	unsigned long long surfaces;
	unsigned long long surfaces_freed;
	unsigned long long surfaces_kept;	// left allocated: their user mapping could not be undone
	unsigned long long surface_bytes;	// allocated now
	unsigned long long reserved2[22];
	unsigned long long exports;		// tokens handed out
	unsigned long long imports;
	unsigned long long imports_refused;	// no exported surface had the token
	unsigned long long import_releases;	// importers that let theirs go
	unsigned long long exported_now;	// surfaces whose token works now
	unsigned long long holders_now;		// clients' holds on surfaces now
	unsigned long long outlived_maker;	// surfaces still held when their maker let go
	unsigned long long flips_shown;		// flips the display was told to show
	unsigned long long reserved3;
	unsigned long long flip_failures;	// shows that failed
	unsigned long long surface_allocations;	// allocations made over a surface
	unsigned long long surface_imports_failed;
	unsigned long long present_flips, present_blts, present_to_primary;	// kernel presents by kind
	unsigned int shown_surface_pid;		// the process whose surface was shown last
	unsigned int reserved4;
	// Timing of the vertical blank and the shows, by KeQueryPerformanceCounter
	// (counts in qpc_frequency a second); buckets as in full.h.
	long long first_vsync, last_vsync, first_swap, last_swap, qpc_frequency;
	unsigned long long vsyncs, flips;
	unsigned long long vsync_gaps[4];	// <12, <20, <28, more ms
	unsigned long long swap_times[5];	// <2, <4, <8, <16, more ms
	unsigned long long swap_most_us, superseded;
	unsigned int high_res_vsync;
	// Power cycles: D3 and back, as the graphics kernel asked.
	unsigned long long power_downs, power_ups;
	unsigned long long reserved5[2];
	unsigned long long flip_failures_before_power_up;
	unsigned long long flips_copied;	// primary snapshots completed before submission
	unsigned long long standard_shows;
	unsigned int mapping_count;
	struct ruxnwddm_mapping_sample mappings[RUXNWDDM_MAPPING_SAMPLES];
	// Appended for older callers. vsyncs counts timer callbacks, including
	// the last one draining after Windows has disabled notifications.
	unsigned long long vsync_reports, vsync_parks, vsync_parked_100ns;
};

// RUXNWDDM_ESCAPE_ALLOCATIONS: the first RUXNWDDM_ALLOCATIONS_MOST live
// allocations, made ones (opener 0) and opened copies (opener set).
#define RUXNWDDM_ALLOCATIONS_MOST	512

struct ruxnwddm_escape_allocation {
	unsigned int process;		// the maker, or for a copy the opener
	unsigned int opened;		// 1 for a copy a device opened
	unsigned int flags, format, width, height;
	unsigned int surface_holders;	// of the surface it holds, 0 if none
	unsigned int reserved;
	unsigned long long surface_token;
};

struct ruxnwddm_escape_allocations {
	struct ruxnwddm_escape_header header;
	unsigned int live, returned;
	struct ruxnwddm_escape_allocation list[RUXNWDDM_ALLOCATIONS_MOST];
};

// RUXNWDDM_ESCAPE_LOG: one line, kept with its process id while
// Parameters\SandboxLog is 1; STATUS_NOT_SUPPORTED in the status when not,
// after which the sender stops sending.
struct ruxnwddm_escape_log {
	struct ruxnwddm_escape_header header;
	unsigned int length;
	unsigned int reserved;
	char text[496];
};

// RUXNWDDM_ESCAPE_LOG_READ: what was written after byte `from` of the log
// (or from the oldest byte kept), `length` bytes of it, and how many bytes
// were ever written.
struct ruxnwddm_escape_log_read {
	struct ruxnwddm_escape_header header;
	unsigned long long from;
	unsigned long long total;
	unsigned int length;
	unsigned int reserved;
	char text[8192];
};

// RUXNWDDM_ESCAPE_MY_SURFACES: live surface-backed allocations created by
// the calling process itself (sandbox-safe, not opened copies), in creation
// order (newest RUXNWDDM_MY_SURFACES_MOST entries if more than that live).
#define RUXNWDDM_MY_SURFACES_MOST	64

struct ruxnwddm_my_surface {
	unsigned long long surface_token;
	unsigned int width, height, format, flags;
};

struct ruxnwddm_escape_my_surfaces {
	struct ruxnwddm_escape_header header;
	unsigned int total;		// total matching live surfaces of this process
	unsigned int count;		// returned entries in entries[]
	struct ruxnwddm_my_surface entries[RUXNWDDM_MY_SURFACES_MOST];
};

// Kosmodrom BAR 4 bypass escapes (pvg_kosm.c / pvg_kosm_ctx.c / pvg_kosm_wait.c).
// Fixed-width 32/64-bit fields only so ARM64, ARM64EC, and x86 WoW64 match.
struct ruxnwddm_escape_kosm_info {
	struct ruxnwddm_escape_header header;
	unsigned int ready;
	unsigned int helper_gone;
	unsigned int helper_version;
	unsigned int helper_epoch;
	unsigned int bar4_length;
	unsigned int interrupt_messages;
	unsigned long long pool_bytes;
	unsigned long long pool_used_bytes;
	unsigned int contexts_open;
	unsigned int kosm_only;		// always 1: the adapter is Kosmodrom's device
	unsigned long long kring_head;
	unsigned long long kring_tail;
	unsigned long long irqs;
	unsigned long long woken;
	unsigned long long waits;
	unsigned long long slept;
	unsigned long long timeouts;
	unsigned long long doorbells;
	unsigned long long regions;
	unsigned long long region_bytes;
	unsigned long long region_fails;
	unsigned long long kring_records;
	unsigned long long kring_room_waits;
	unsigned long long event_binds;
	unsigned long long event_signalled;
	// Optional extension for wddmtool. The prefix remains valid for older callers.
	unsigned int surfaces_enabled;
	unsigned int surfaces_waiting;
	unsigned long long surfaces_made;
	unsigned long long surface_frees_sent;
	unsigned long long surface_frees_acked;
	unsigned long long owned_shows;
	unsigned long long reserved_shows;
	unsigned long long shown;
	unsigned long long show_refused;
	unsigned long long owned_regions;
	unsigned long long reserved_regions;
	// FP16 extension: accepted guest regions and acknowledged flips.
	unsigned long long owned_fp16_regions;
	unsigned long long owned_fp16_shows;
	unsigned long long standard_fp16_shows;
	unsigned int fp16_scanout;
	unsigned int pad_fp16;
};

struct ruxnwddm_escape_kosm_open {
	struct ruxnwddm_escape_header header;
	unsigned int version;		// in: caller's KOSM_VERSION; out: agreed
	unsigned int flags;		// in: 0
	unsigned int queues;		// in/out
	unsigned int ring_size;		// in/out
	unsigned int values_count;	// in/out
	unsigned int events_count;	// in/out
	unsigned int compl_count;	// in/out
	unsigned int regions_count;	// out
	unsigned int ctx_index;		// out
	unsigned int block_size;	// out: also returned on contiguous block allocation failure
	unsigned long long block_va;	// out: RW user mapping of context block
	unsigned long long device_va;	// out: RO user mapping of device page
	unsigned long long device_size;	// out
	unsigned long long doorbell_va;	// out: WO user mapping of doorbell (0 -> use escape)
};

struct ruxnwddm_escape_kosm_region {
	struct ruxnwddm_escape_header header;
	unsigned long long size;	// in (GUEST); 0 in / bytes out (SURFACE)
	unsigned int kind;		// in: KOSM_REGION_GUEST or KOSM_REGION_SURFACE
	unsigned int flags;		// in: KOSM_REGION_*
	unsigned int surface_handle;	// in: SURFACE (when not IMPORTED)
	unsigned int surface_format;	// in: SURFACE optional Metal pixel format (0 = default)
	unsigned long long surface_token;	// in: SURFACE with KOSM_REGION_IMPORTED
	unsigned int region;		// out: 1..regions_count-1
	unsigned int serial;		// out
	unsigned long long user_va;	// out (GUEST only)
	unsigned int width;		// out (SURFACE only)
	unsigned int height;		// out (SURFACE only)
	unsigned int pitch;		// out (SURFACE only)
	unsigned int pad1;
};

struct ruxnwddm_escape_kosm_region_free {
	struct ruxnwddm_escape_header header;
	unsigned int region;
	unsigned int serial;
};

struct ruxnwddm_escape_kosm_wait {
	struct ruxnwddm_escape_header header;
	unsigned int what;		// KOSM_WAIT_*
	unsigned int index;		// queue or event index
	unsigned long long value;
	long long timeout_ns;		// relative; <= 0 polls once
	unsigned long long seen;	// out
};

struct ruxnwddm_escape_kosm_event_bind {
	struct ruxnwddm_escape_header header;
	unsigned int what;		// KOSM_WAIT_QUEUE or KOSM_WAIT_EVENT
	unsigned int index;
	unsigned long long value;
	unsigned long long event_handle;	// Win32 Event HANDLE
};

struct ruxnwddm_escape_kosm_close {
	struct ruxnwddm_escape_header header;
};

struct ruxnwddm_escape_kosm_doorbell {
	struct ruxnwddm_escape_header header;
};

#endif
