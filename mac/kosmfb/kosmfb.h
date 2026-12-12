// SPDX-License-Identifier: MIT
//
// Shared declarations of the kosmfb driver: the device's registers, the
// per-device state, and the functions the files call across each other.

#ifndef KOSMFB_H
#define KOSMFB_H

#include "efi.h"

// The device this driver binds to, and where its early framebuffer registers
// are: Kosmodrom's device (QEMU's pvg-fwd with kosm-only=on), whose BAR 4
// has eight 32-bit registers for the early framebuffer in its second page.
#define KOSM_VENDOR_ID 0x1af4
#define KOSM_DEVICE_ID 0x10f1
#define KOSM_REGISTER_BAR 4
#define KOSM_REG_FB_BASE 0x4100

// The early framebuffer registers. Writing KOSM_FB_ENABLE_ON turns the early
// framebuffer on; until then the others read 0.
#define KOSM_REG_FB_ENABLE (KOSM_REG_FB_BASE + 0x00)
#define KOSM_REG_MODE_COUNT (KOSM_REG_FB_BASE + 0x04)
#define KOSM_REG_MODE_SELECT (KOSM_REG_FB_BASE + 0x08)
#define KOSM_REG_MODE_SIZE (KOSM_REG_FB_BASE + 0x0c)
#define KOSM_REG_FB_PAGE (KOSM_REG_FB_BASE + 0x10)
#define KOSM_REG_FB_LENGTH (KOSM_REG_FB_BASE + 0x14)
#define KOSM_REG_FB_DEPTH (KOSM_REG_FB_BASE + 0x18)
#define KOSM_REG_FB_MODE (KOSM_REG_FB_BASE + 0x1c)

#define KOSM_FB_ENABLE_OFF 0
#define KOSM_FB_ENABLE_ON 1

// KOSM_REG_MODE_SIZE reads this for a mode index past the last one.
#define KOSM_MODE_SIZE_NONE 0xffffffffU

// A mode size packs the height above the width.
#define KOSM_MODE_HEIGHT(size) ((size) >> 16)
#define KOSM_MODE_WIDTH(size) ((size) & 0xffff)

#define KOSM_BITS_PER_PIXEL 32
#define KOSM_BYTES_PER_PIXEL 4

// The device takes the framebuffer as a number of 16 KiB pages, and its
// length as a whole number of them.
#define KOSM_FB_PAGE_SHIFT 14
#define KOSM_FB_PAGE_SIZE (1ULL << KOSM_FB_PAGE_SHIFT)

// No more modes than this are offered through the GOP.
#define KOSMFB_MAX_MODES 16

typedef struct {
	UINT32 Size; // as the device gives it, height << 16 | width
	EFI_GRAPHICS_OUTPUT_MODE_INFORMATION Info;
} KOSMFB_MODE;

typedef struct KOSMFB_DEVICE {
	struct KOSMFB_DEVICE *Next;

	EFI_HANDLE Controller;
	EFI_HANDLE Child;
	EFI_PCI_IO_PROTOCOL *PciIo;
	UINT64 OriginalAttributes;
	EFI_DEVICE_PATH_PROTOCOL *ChildDevicePath;

	// The whole allocation, and the 16 KiB-aligned framebuffer inside it.
	EFI_PHYSICAL_ADDRESS AllocationBase;
	UINTN AllocationPages;
	EFI_PHYSICAL_ADDRESS FrameBufferBase;
	UINTN FrameBufferCapacity;
	// The block length last written to the device, 0 before the first.
	UINT64 WrittenLength;

	// Set once the framebuffer has been put on the display.
	BOOLEAN Showing;

	UINT32 ModeCount;
	KOSMFB_MODE Modes[KOSMFB_MAX_MODES];

	EFI_GRAPHICS_OUTPUT_PROTOCOL Gop;
	EFI_GRAPHICS_OUTPUT_PROTOCOL_MODE GopMode;
	EFI_GRAPHICS_OUTPUT_MODE_INFORMATION GopModeInfo;
} KOSMFB_DEVICE;

#define KOSMFB_FROM_GOP(gop) \
	((KOSMFB_DEVICE *)((UINT8 *)(gop) - __builtin_offsetof(KOSMFB_DEVICE, Gop)))

extern EFI_BOOT_SERVICES *gBS;

// driver.c: the started device with this controller and, when Child is not
// NULL, this child handle.
KOSMFB_DEVICE *KosmfbFindDevice(EFI_HANDLE Controller, EFI_HANDLE Child);

// device.c
EFI_STATUS KosmReadModes(KOSMFB_DEVICE *Dev);
EFI_STATUS KosmShowMode(KOSMFB_DEVICE *Dev, UINT32 Index, BOOLEAN SetBase);
VOID KosmTurnOff(KOSMFB_DEVICE *Dev);

// gop.c
VOID GopInit(KOSMFB_DEVICE *Dev);
EFI_STATUS GopSetMode(EFI_GRAPHICS_OUTPUT_PROTOCOL *This, UINT32 ModeNumber);

// lib.c
VOID *memcpy(VOID *Dest, const VOID *Src, UINTN Size);
VOID *memmove(VOID *Dest, const VOID *Src, UINTN Size);
VOID *memset(VOID *Dest, int Value, UINTN Size);

#endif
