// SPDX-License-Identifier: MIT
//
// The surface controls, shared by the kernel driver and the user-mode
// drivers. A program sends one in a RUXNWDDM_ESCAPE_PVG escape on a kernel
// device it made on the adapter (ruxnwddm_escape.h); the control's
// structure is its input and, where it answers, its output. Include
// <ntddk.h> or <windows.h> and <winioctl.h> first.
//
// Every kernel device has surfaces of its own, numbered from 1. They may be
// used only by the process that made the device, and the device's end lets
// them all go.

#ifndef RUXNPVG_IOCTL_H
#define RUXNPVG_IOCTL_H

#define RUXNPVG_TASK_IOCTL(n) \
	CTL_CODE(FILE_DEVICE_UNKNOWN, 0x810 + (n), METHOD_BUFFERED, \
		 FILE_READ_ACCESS | FILE_WRITE_ACCESS)
// In and out: struct ruxnpvg_get_param.
#define RUXNPVG_IOCTL_GET_PARAM		RUXNPVG_TASK_IOCTL(0)
// In and out: struct ruxnpvg_bo_create.
#define RUXNPVG_IOCTL_BO_CREATE		RUXNPVG_TASK_IOCTL(1)
// In: struct ruxnpvg_surface_handle.
#define RUXNPVG_IOCTL_SURFACE_DESTROY	RUXNPVG_TASK_IOCTL(7)
// In and out: struct ruxnpvg_surface_export. The surface's maker only.
#define RUXNPVG_IOCTL_SURFACE_EXPORT	RUXNPVG_TASK_IOCTL(13)
// In and out: struct ruxnpvg_surface_import.
#define RUXNPVG_IOCTL_SURFACE_IMPORT	RUXNPVG_TASK_IOCTL(14)

// The version of the controls this file describes.
#define RUXNPVG_UAPI_VERSION		2

// For struct ruxnpvg_get_param.
#define RUXNPVG_PARAM_UAPI_VERSION	0
#define RUXNPVG_PARAM_PITCH_ALIGN	12

struct ruxnpvg_get_param {
	ULONG param;
	ULONG pad;
	ULONG64 value;		// out
};

// A surface: width by height pixels, rows of pitch bytes, in device pages,
// zeroed, and mapped into the caller. The display shows it, and a
// Kosmodrom region laid over it lets the host's GPU draw into it. flags
// must have RUXNPVG_BO_SURFACE; size is ignored on the way in.
#define RUXNPVG_BO_SURFACE		1
// The surface is mapped into no process, so only the GPU writes it;
// user_address is 0.
#define RUXNPVG_BO_NO_CPU		2
// Its pixels: four bytes of blue, green, red and alpha unless one of these
// says otherwise. RGBA16F is IEEE half-float ('RGhA', 8 bytes a pixel).
#define RUXNPVG_BO_RGBA16F		4
#define RUXNPVG_BO_RGB10A2		8
#define RUXNPVG_BO_BGR10A2		16
// Up to 128 MiB so 4K/5K FP16 HDR scanouts fit.
#define RUXNPVG_SURFACE_MAX_BYTES	(128ULL << 20)
#define RUXNPVG_SURFACE_MAX_SIDE	8192
// How many surfaces one kernel device can have.
#define RUXNPVG_MAX_SURFACES		512

struct ruxnpvg_bo_create {
	ULONG64 size;		// out: bytes got
	ULONG flags;
	ULONG width;
	ULONG height;
	ULONG handle;		// out: from 1
	ULONG pitch;		// out
	ULONG pad;
	ULONG64 address;	// out: 0
	ULONG64 user_address;	// out: where it is mapped in the caller
};

struct ruxnpvg_surface_handle {
	ULONG handle;
	ULONG pad;
};

// Sharing a surface between kernel devices, as a compositor needs: the
// maker exports it and gets a token, a number of 64 bits drawn at random,
// which it hands to another program however it likes; that program imports
// it with the token and gets a handle of its own for the same surface. The
// importer may lay a region over it, draw into it and show it, but the
// surface is never mapped into its process, so no program but the maker
// can write its pixels from the CPU. Exporting again gives the same token.
// The token works for as long as anyone holds the surface.
struct ruxnpvg_surface_export {
	ULONG handle;		// in
	ULONG pad;
	ULONG64 token;		// out
};

struct ruxnpvg_surface_import {
	ULONG64 token;		// in
	ULONG handle;		// out: one of this device's surfaces
	ULONG width;		// out
	ULONG height;		// out
	ULONG pitch;		// out
	ULONG64 size;		// out
};

#endif
