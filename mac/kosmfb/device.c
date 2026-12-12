// SPDX-License-Identifier: MIT
//
// The device side: the early framebuffer registers in BAR 0, written in the
// order the device expects. Nothing else in the BAR is touched.

#include "kosmfb.h"

static EFI_STATUS RegRead(KOSMFB_DEVICE *Dev, UINT32 Offset, UINT32 *Value)
{
	return Dev->PciIo->Mem.Read(Dev->PciIo, EfiPciIoWidthUint32,
		KOSM_REGISTER_BAR, Offset, 1, Value);
}

static EFI_STATUS RegWrite(KOSMFB_DEVICE *Dev, UINT32 Offset, UINT32 Value)
{
	return Dev->PciIo->Mem.Write(Dev->PciIo, EfiPciIoWidthUint32,
		KOSM_REGISTER_BAR, Offset, 1, &Value);
}

static UINT64 FrameBufferLength(const KOSMFB_MODE *Mode)
{
	UINT64 bytes = (UINT64)Mode->Info.HorizontalResolution *
		Mode->Info.VerticalResolution * KOSM_BYTES_PER_PIXEL;

	return (bytes + KOSM_FB_PAGE_SIZE - 1) & ~(KOSM_FB_PAGE_SIZE - 1);
}

// Turns the early framebuffer on and reads the list of modes the device
// offers, keeping at most KOSMFB_MAX_MODES of them.
EFI_STATUS KosmReadModes(KOSMFB_DEVICE *Dev)
{
	EFI_STATUS status;
	UINT32 count, index;

	status = RegWrite(Dev, KOSM_REG_FB_ENABLE, KOSM_FB_ENABLE_ON);
	if (EFI_ERROR(status))
		return status;
	// A bank turned off keeps no length, and the order of writes starts over.
	Dev->WrittenLength = 0;
	status = RegRead(Dev, KOSM_REG_MODE_COUNT, &count);
	if (EFI_ERROR(status))
		return status;
	if (count > KOSMFB_MAX_MODES)
		count = KOSMFB_MAX_MODES;

	Dev->ModeCount = 0;
	for (index = 0; index < count; index++) {
		KOSMFB_MODE *mode = &Dev->Modes[Dev->ModeCount];
		UINT32 size;

		status = RegWrite(Dev, KOSM_REG_MODE_SELECT, index);
		if (EFI_ERROR(status))
			return status;
		status = RegRead(Dev, KOSM_REG_MODE_SIZE, &size);
		if (EFI_ERROR(status))
			return status;
		if (size == KOSM_MODE_SIZE_NONE)
			break;
		if (KOSM_MODE_WIDTH(size) == 0 || KOSM_MODE_HEIGHT(size) == 0)
			continue;

		memset(mode, 0, sizeof(*mode));
		mode->Size = size;
		mode->Info.Version = 0;
		mode->Info.HorizontalResolution = KOSM_MODE_WIDTH(size);
		mode->Info.VerticalResolution = KOSM_MODE_HEIGHT(size);
		mode->Info.PixelFormat = PixelBlueGreenRedReserved8BitPerColor;
		mode->Info.PixelsPerScanLine = KOSM_MODE_WIDTH(size);
		Dev->ModeCount++;
	}

	return Dev->ModeCount ? EFI_SUCCESS : EFI_UNSUPPORTED;
}

// Puts the framebuffer on the display in the given mode. The start address
// only needs writing the first time, as it never moves.
EFI_STATUS KosmShowMode(KOSMFB_DEVICE *Dev, UINT32 Index, BOOLEAN SetBase)
{
	const KOSMFB_MODE *mode = &Dev->Modes[Index];
	UINT64 length = FrameBufferLength(mode);
	BOOLEAN shrinks;
	EFI_STATUS status;

	if (length > Dev->FrameBufferCapacity)
		return EFI_UNSUPPORTED;

	if (SetBase) {
		status = RegWrite(Dev, KOSM_REG_FB_PAGE,
			(UINT32)(Dev->FrameBufferBase >> KOSM_FB_PAGE_SHIFT));
		if (EFI_ERROR(status))
			return status;
	}
	// The host never lets the block be shorter than the picture on show, so
	// a block that shrinks is written after the smaller picture, which the
	// longer block still holds. A block that grows is written before.
	shrinks = length < Dev->WrittenLength;
	if (!shrinks) {
		status = RegWrite(Dev, KOSM_REG_FB_LENGTH, (UINT32)length);
		if (EFI_ERROR(status))
			return status;
	}
	status = RegWrite(Dev, KOSM_REG_FB_DEPTH, KOSM_BITS_PER_PIXEL);
	if (EFI_ERROR(status))
		return status;
	// The picture appears with this write.
	status = RegWrite(Dev, KOSM_REG_FB_MODE, mode->Size);
	if (EFI_ERROR(status))
		return status;
	if (shrinks) {
		status = RegWrite(Dev, KOSM_REG_FB_LENGTH, (UINT32)length);
		if (EFI_ERROR(status))
			return status;
	}
	Dev->WrittenLength = length;
	return EFI_SUCCESS;
}

VOID KosmTurnOff(KOSMFB_DEVICE *Dev)
{
	RegWrite(Dev, KOSM_REG_FB_ENABLE, KOSM_FB_ENABLE_OFF);
	Dev->WrittenLength = 0;
}
