/*
 * Copyright 2026 Guesthouse contributors
 * SPDX-License-Identifier: GPL-2.0-only OR MIT
 *
 * Kosm-Bus v1.0 Windows 11 ARM64 Virtual HID Framework (VHF) input driver
 * (kosminput.sys, binding to child PDO KOSMBUS\INPUT).
 *
 * Consumes fixed 16-byte binary input events directly from the Normal
 * Write-Back cacheable BAR 4 SPSC input ring (offset KOSM_BUS_BAR4_INPUT_OFFSET,
 * 64 KiB, capacity 2048) triggered by MSI-X vector 4 (KOSM_BUS_MSIX_INPUT_BASE).
 *
 * Translates Linux/evdev keycodes, mouse buttons, relative motion, wheels, and
 * absolute tablet coordinates (0..32767) into composite HID reports submitted
 * through VHF:
 *   - Report ID 1: Boot/Standard Keyboard (Usage Page 0x07)
 *   - Report ID 2: Relative Mouse (Usage Page 0x01)
 *   - Report ID 3: Absolute Digitizer / Tablet (Usage Page 0x0D + 0x01 X/Y)
 */

#include <initguid.h>
#include "kosmbus.h"
#include <vhf.h>

#define KOSM_INPUT_MAX_WHEEL_STEP    64
#define KOSM_INPUT_MAX_DRAIN_PASSES  16u
#define KOSM_INPUT_MAX_DRAIN_EVENTS  4096u

#define KOSM_HID_REPORT_ID_KBD       1u
#define KOSM_HID_REPORT_ID_MOUSE     2u
#define KOSM_HID_REPORT_ID_TABLET    3u

#define KOSM_HID_KBD_MAX_KEYS        6u

#define KOSM_HID_BTN_LEFT            (1u << 0)
#define KOSM_HID_BTN_RIGHT           (1u << 1)
#define KOSM_HID_BTN_MIDDLE          (1u << 2)
#define KOSM_HID_BTN_SIDE            (1u << 3)
#define KOSM_HID_BTN_EXTRA           (1u << 4)

#define KOSM_HID_DIG_TIP             (1u << 0)
#define KOSM_HID_DIG_BARREL          (1u << 1)
#define KOSM_HID_DIG_SECONDARY       (1u << 2)
#define KOSM_HID_DIG_IN_RANGE        (1u << 3)
#define KOSM_HID_DIG_SIDE            (1u << 4)
#define KOSM_HID_DIG_EXTRA           (1u << 5)

/* Packed HID wire reports (matching KosmInputHidReportDescriptor below) */
#pragma pack(push, 1)
typedef struct _KOSM_HID_KBD_REPORT {
	uint8_t ReportId;
	uint8_t Modifiers;
	uint8_t Reserved;
	uint8_t Keys[KOSM_HID_KBD_MAX_KEYS];
} KOSM_HID_KBD_REPORT;

typedef struct _KOSM_HID_MOUSE_REPORT {
	uint8_t ReportId;
	uint8_t Buttons;
	int16_t DeltaX;
	int16_t DeltaY;
	int8_t  Wheel;
	int8_t  HWheel;
} KOSM_HID_MOUSE_REPORT;

typedef struct _KOSM_HID_TABLET_REPORT {
	uint8_t  ReportId;
	uint8_t  Flags;    /* Tip, Barrel, Secondary, InRange, Side, Extra */
	uint16_t AbsX;     /* 0..32767 (KOSM_INPUT_ABS_MIN..MAX) */
	uint16_t AbsY;     /* 0..32767 */
	int8_t   Wheel;
	int8_t   HWheel;
} KOSM_HID_TABLET_REPORT;
#pragma pack(pop)

KOSM_BUS_STATIC_ASSERT(sizeof(KOSM_HID_KBD_REPORT) == 9, "kbd report size");
KOSM_BUS_STATIC_ASSERT(sizeof(KOSM_HID_MOUSE_REPORT) == 8, "mouse report size");
KOSM_BUS_STATIC_ASSERT(sizeof(KOSM_HID_TABLET_REPORT) == 8, "tablet report size");

/*
 * Composite USB HID 1.11 Report Descriptor:
 *   TLC 1 (Report ID 1): Keyboard (Usage Page 0x01 / 0x06, Key Usage Page 0x07)
 *   TLC 2 (Report ID 2): Relative Mouse (Usage Page 0x01 / 0x02)
 *   TLC 3 (Report ID 3): Absolute Digitizer/Tablet (Usage Page 0x0D / 0x02)
 */
static const UCHAR KosmInputHidReportDescriptor[] = {
	/* --- TLC 1: Keyboard (Report ID 1, 8-byte payload) --- */
	0x05, 0x01,       /* Usage Page (Generic Desktop) */
	0x09, 0x06,       /* Usage (Keyboard) */
	0xA1, 0x01,       /* Collection (Application) */
	0x85, KOSM_HID_REPORT_ID_KBD,
	0x05, 0x07,       /*   Usage Page (Keyboard/Keypad) */
	0x19, 0xE0,       /*   Usage Minimum (Left Control) */
	0x29, 0xE7,       /*   Usage Maximum (Right GUI) */
	0x15, 0x00,       /*   Logical Minimum (0) */
	0x25, 0x01,       /*   Logical Maximum (1) */
	0x75, 0x01,       /*   Report Size (1) */
	0x95, 0x08,       /*   Report Count (8) */
	0x81, 0x02,       /*   Input (Data, Variable, Absolute) - Modifiers */
	0x95, 0x01,       /*   Report Count (1) */
	0x75, 0x08,       /*   Report Size (8) */
	0x81, 0x01,       /*   Input (Constant) - Reserved */
	0x95, 0x05,       /*   Report Count (5) */
	0x75, 0x01,       /*   Report Size (1) */
	0x05, 0x08,       /*   Usage Page (LEDs) */
	0x19, 0x01,       /*   Usage Minimum (Num Lock) */
	0x29, 0x05,       /*   Usage Maximum (Kana) */
	0x91, 0x02,       /*   Output (Data, Variable, Absolute) - LEDs */
	0x95, 0x01,       /*   Report Count (1) */
	0x75, 0x03,       /*   Report Size (3) */
	0x91, 0x01,       /*   Output (Constant) */
	0x95, 0x06,       /*   Report Count (6) */
	0x75, 0x08,       /*   Report Size (8) */
	0x15, 0x00,       /*   Logical Minimum (0) */
	0x26, 0xFF, 0x00, /*   Logical Maximum (255) */
	0x05, 0x07,       /*   Usage Page (Keyboard/Keypad) */
	0x19, 0x00,       /*   Usage Minimum (0) */
	0x29, 0xE7,       /*   Usage Maximum (231) */
	0x81, 0x00,       /*   Input (Data, Array) - 6-key rollover */
	0xC0,             /* End Collection */

	/* --- TLC 2: Relative Mouse (Report ID 2, 7-byte payload) --- */
	0x05, 0x01,       /* Usage Page (Generic Desktop) */
	0x09, 0x02,       /* Usage (Mouse) */
	0xA1, 0x01,       /* Collection (Application) */
	0x85, KOSM_HID_REPORT_ID_MOUSE,
	0x09, 0x01,       /*   Usage (Pointer) */
	0xA1, 0x00,       /*   Collection (Physical) */
	0x05, 0x09,       /*     Usage Page (Button) */
	0x19, 0x01,       /*     Usage Minimum (Button 1) */
	0x29, 0x05,       /*     Usage Maximum (Button 5) */
	0x15, 0x00,       /*     Logical Minimum (0) */
	0x25, 0x01,       /*     Logical Maximum (1) */
	0x95, 0x05,       /*     Report Count (5) */
	0x75, 0x01,       /*     Report Size (1) */
	0x81, 0x02,       /*     Input (Data, Variable, Absolute) */
	0x95, 0x01,       /*     Report Count (1) */
	0x75, 0x03,       /*     Report Size (3) */
	0x81, 0x01,       /*     Input (Constant) */
	0x05, 0x01,       /*     Usage Page (Generic Desktop) */
	0x09, 0x30,       /*     Usage (X) */
	0x09, 0x31,       /*     Usage (Y) */
	0x16, 0x01, 0x80, /*     Logical Minimum (-32767) */
	0x26, 0xFF, 0x7F, /*     Logical Maximum (32767) */
	0x75, 0x10,       /*     Report Size (16) */
	0x95, 0x02,       /*     Report Count (2) */
	0x81, 0x06,       /*     Input (Data, Variable, Relative) */
	0x09, 0x38,       /*     Usage (Wheel) */
	0x15, 0x81,       /*     Logical Minimum (-127) */
	0x25, 0x7F,       /*     Logical Maximum (127) */
	0x75, 0x08,       /*     Report Size (8) */
	0x95, 0x01,       /*     Report Count (1) */
	0x81, 0x06,       /*     Input (Data, Variable, Relative) */
	0x05, 0x0C,       /*     Usage Page (Consumer) */
	0x0A, 0x38, 0x02, /*     Usage (AC Pan) */
	0x15, 0x81,       /*     Logical Minimum (-127) */
	0x25, 0x7F,       /*     Logical Maximum (127) */
	0x75, 0x08,       /*     Report Size (8) */
	0x95, 0x01,       /*     Report Count (1) */
	0x81, 0x06,       /*     Input (Data, Variable, Relative) */
	0xC0,             /*   End Collection */
	0xC0,             /* End Collection */

	/* --- TLC 3: Absolute Digitizer / Tablet (Report ID 3, 7-byte payload) --- */
	0x05, 0x0D,       /* Usage Page (Digitizers) */
	0x09, 0x02,       /* Usage (Pen) */
	0xA1, 0x01,       /* Collection (Application) */
	0x85, KOSM_HID_REPORT_ID_TABLET,
	0x09, 0x20,       /*   Usage (Stylus) */
	0xA1, 0x00,       /*   Collection (Physical) */
	0x09, 0x42,       /*     Usage (Tip Switch) */
	0x09, 0x44,       /*     Usage (Barrel Switch) */
	0x09, 0x5A,       /*     Usage (Secondary Barrel Switch) */
	0x09, 0x32,       /*     Usage (In Range) */
	0x15, 0x00,       /*     Logical Minimum (0) */
	0x25, 0x01,       /*     Logical Maximum (1) */
	0x75, 0x01,       /*     Report Size (1) */
	0x95, 0x04,       /*     Report Count (4) */
	0x81, 0x02,       /*     Input (Data, Variable, Absolute) - Digitizer flags */
	0x05, 0x09,       /*     Usage Page (Button) */
	0x19, 0x04,       /*     Usage Minimum (Button 4 / Side) */
	0x29, 0x05,       /*     Usage Maximum (Button 5 / Extra) */
	0x95, 0x02,       /*     Report Count (2) */
	0x81, 0x02,       /*     Input (Data, Variable, Absolute) - Side/Extra */
	0x95, 0x01,       /*     Report Count (1) */
	0x75, 0x02,       /*     Report Size (2) */
	0x81, 0x01,       /*     Input (Constant) */
	0x05, 0x01,       /*     Usage Page (Generic Desktop) */
	0x09, 0x30,       /*     Usage (X) */
	0x09, 0x31,       /*     Usage (Y) */
	0x15, 0x00,       /*     Logical Minimum (0) */
	0x26, 0xFF, 0x7F, /*     Logical Maximum (32767) */
	0x35, 0x00,       /*     Physical Minimum (0) */
	0x46, 0xFF, 0x7F, /*     Physical Maximum (32767) */
	0x75, 0x10,       /*     Report Size (16) */
	0x95, 0x02,       /*     Report Count (2) */
	0x81, 0x02,       /*     Input (Data, Variable, Absolute) */
	0x35, 0x00,       /*     Physical Minimum (0 - reset to logical) */
	0x45, 0x00,       /*     Physical Maximum (0 - reset to logical) */
	0x09, 0x38,       /*     Usage (Wheel) */
	0x15, 0x81,       /*     Logical Minimum (-127) */
	0x25, 0x7F,       /*     Logical Maximum (127) */
	0x75, 0x08,       /*     Report Size (8) */
	0x95, 0x01,       /*     Report Count (1) */
	0x81, 0x06,       /*     Input (Data, Variable, Relative) */
	0x05, 0x0C,       /*     Usage Page (Consumer) */
	0x0A, 0x38, 0x02, /*     Usage (AC Pan) */
	0x15, 0x81,       /*     Logical Minimum (-127) */
	0x25, 0x7F,       /*     Logical Maximum (127) */
	0x75, 0x08,       /*     Report Size (8) */
	0x95, 0x01,       /*     Report Count (1) */
	0x81, 0x06,       /*     Input (Data, Variable, Relative) */
	0xC0,             /*   End Collection */
	0xC0              /* End Collection */
};

/*
 * Linux evdev KEY_* (0..255) -> USB HID Usage Page 0x07 scancode table.
 * Modifiers map to 0xE0..0xE7 and are converted into the modifier byte.
 */
static const uint8_t KosmEvdevToHidUsage[256] = {
	[1]   = 0x29, /* KEY_ESC */
	[2]   = 0x1E, /* KEY_1 */
	[3]   = 0x1F, /* KEY_2 */
	[4]   = 0x20, /* KEY_3 */
	[5]   = 0x21, /* KEY_4 */
	[6]   = 0x22, /* KEY_5 */
	[7]   = 0x23, /* KEY_6 */
	[8]   = 0x24, /* KEY_7 */
	[9]   = 0x25, /* KEY_8 */
	[10]  = 0x26, /* KEY_9 */
	[11]  = 0x27, /* KEY_0 */
	[12]  = 0x2D, /* KEY_MINUS */
	[13]  = 0x2E, /* KEY_EQUAL */
	[14]  = 0x2A, /* KEY_BACKSPACE */
	[15]  = 0x2B, /* KEY_TAB */
	[16]  = 0x14, /* KEY_Q */
	[17]  = 0x1A, /* KEY_W */
	[18]  = 0x08, /* KEY_E */
	[19]  = 0x15, /* KEY_R */
	[20]  = 0x17, /* KEY_T */
	[21]  = 0x1C, /* KEY_Y */
	[22]  = 0x18, /* KEY_U */
	[23]  = 0x0C, /* KEY_I */
	[24]  = 0x12, /* KEY_O */
	[25]  = 0x13, /* KEY_P */
	[26]  = 0x2F, /* KEY_LEFTBRACE */
	[27]  = 0x30, /* KEY_RIGHTBRACE */
	[28]  = 0x28, /* KEY_ENTER */
	[29]  = 0xE0, /* KEY_LEFTCTRL */
	[30]  = 0x04, /* KEY_A */
	[31]  = 0x16, /* KEY_S */
	[32]  = 0x07, /* KEY_D */
	[33]  = 0x09, /* KEY_F */
	[34]  = 0x0A, /* KEY_G */
	[35]  = 0x0B, /* KEY_H */
	[36]  = 0x0D, /* KEY_J */
	[37]  = 0x0E, /* KEY_K */
	[38]  = 0x0F, /* KEY_L */
	[39]  = 0x33, /* KEY_SEMICOLON */
	[40]  = 0x34, /* KEY_APOSTROPHE */
	[41]  = 0x35, /* KEY_GRAVE */
	[42]  = 0xE1, /* KEY_LEFTSHIFT */
	[43]  = 0x31, /* KEY_BACKSLASH */
	[44]  = 0x1D, /* KEY_Z */
	[45]  = 0x1B, /* KEY_X */
	[46]  = 0x06, /* KEY_C */
	[47]  = 0x19, /* KEY_V */
	[48]  = 0x05, /* KEY_B */
	[49]  = 0x11, /* KEY_N */
	[50]  = 0x10, /* KEY_M */
	[51]  = 0x36, /* KEY_COMMA */
	[52]  = 0x37, /* KEY_DOT */
	[53]  = 0x38, /* KEY_SLASH */
	[54]  = 0xE5, /* KEY_RIGHTSHIFT */
	[55]  = 0x55, /* KEY_KPASTERISK */
	[56]  = 0xE2, /* KEY_LEFTALT */
	[57]  = 0x2C, /* KEY_SPACE */
	[58]  = 0x39, /* KEY_CAPSLOCK */
	[59]  = 0x3A, /* KEY_F1 */
	[60]  = 0x3B, /* KEY_F2 */
	[61]  = 0x3C, /* KEY_F3 */
	[62]  = 0x3D, /* KEY_F4 */
	[63]  = 0x3E, /* KEY_F5 */
	[64]  = 0x3F, /* KEY_F6 */
	[65]  = 0x40, /* KEY_F7 */
	[66]  = 0x41, /* KEY_F8 */
	[67]  = 0x42, /* KEY_F9 */
	[68]  = 0x43, /* KEY_F10 */
	[69]  = 0x53, /* KEY_NUMLOCK */
	[70]  = 0x47, /* KEY_SCROLLLOCK */
	[71]  = 0x5F, /* KEY_KP7 */
	[72]  = 0x60, /* KEY_KP8 */
	[73]  = 0x61, /* KEY_KP9 */
	[74]  = 0x56, /* KEY_KPMINUS */
	[75]  = 0x5C, /* KEY_KP4 */
	[76]  = 0x5D, /* KEY_KP5 */
	[77]  = 0x5E, /* KEY_KP6 */
	[78]  = 0x57, /* KEY_KPPLUS */
	[79]  = 0x59, /* KEY_KP1 */
	[80]  = 0x5A, /* KEY_KP2 */
	[81]  = 0x5B, /* KEY_KP3 */
	[82]  = 0x62, /* KEY_KP0 */
	[83]  = 0x63, /* KEY_KPDOT */
	[86]  = 0x64, /* KEY_102ND */
	[87]  = 0x44, /* KEY_F11 */
	[88]  = 0x45, /* KEY_F12 */
	[96]  = 0x58, /* KEY_KPENTER */
	[97]  = 0xE4, /* KEY_RIGHTCTRL */
	[98]  = 0x54, /* KEY_KPSLASH */
	[99]  = 0x46, /* KEY_SYSRQ */
	[100] = 0xE6, /* KEY_RIGHTALT */
	[102] = 0x4A, /* KEY_HOME */
	[103] = 0x52, /* KEY_UP */
	[104] = 0x4B, /* KEY_PAGEUP */
	[105] = 0x50, /* KEY_LEFT */
	[106] = 0x4F, /* KEY_RIGHT */
	[107] = 0x4D, /* KEY_END */
	[108] = 0x51, /* KEY_DOWN */
	[109] = 0x4E, /* KEY_PAGEDOWN */
	[110] = 0x49, /* KEY_INSERT */
	[111] = 0x4C, /* KEY_DELETE */
	[113] = 0x7F, /* KEY_MUTE */
	[114] = 0x81, /* KEY_VOLUMEDOWN */
	[115] = 0x80, /* KEY_VOLUMEUP */
	[117] = 0x67, /* KEY_KPEQUAL */
	[119] = 0x48, /* KEY_PAUSE */
	[121] = 0x85, /* KEY_KPCOMMA */
	[125] = 0xE3, /* KEY_LEFTMETA */
	[126] = 0xE7, /* KEY_RIGHTMETA */
	[127] = 0x65, /* KEY_COMPOSE / Application */
	[183] = 0x68, /* KEY_F13 */
	[184] = 0x69, /* KEY_F14 */
	[185] = 0x6A, /* KEY_F15 */
	[186] = 0x6B, /* KEY_F16 */
	[187] = 0x6C, /* KEY_F17 */
	[188] = 0x6D, /* KEY_F18 */
	[189] = 0x6E, /* KEY_F19 */
	[190] = 0x6F, /* KEY_F20 */
	[191] = 0x70, /* KEY_F21 */
	[192] = 0x71, /* KEY_F22 */
	[193] = 0x72, /* KEY_F23 */
	[194] = 0x73, /* KEY_F24 */
};

typedef struct _KOSM_INPUT_CONTEXT {
	WDFDEVICE                  Device;
	KOSMBUS_INTERFACE_STANDARD BusIf;
	BOOLEAN                    BusIfAcquired;
	struct kosm_svc_desc       SvcDesc;

	/* BAR 4 Input SPSC ring mapping */
	struct kosm_ring_hdr          *Hdr;
	const struct kosm_input_event *Entries;
	uint32_t                       Capacity;
	uint32_t                       Mask;
	uint64_t                       Tail;

	/* MSI-X & workqueue */
	ULONG       MsixVector;
	BOOLEAN     MsixRegistered;
	BOOLEAN     EpochRegistered;
	WDFSPINLOCK DrainLock;
	WDFWORKITEM DrainWorkItem;
	volatile LONG Removing;

	/* Virtual HID Framework handle */
	VHFHANDLE VhfHandle;
	BOOLEAN   VhfStarted;

	/* Live HID device state */
	BOOLEAN               ActiveMouse;
	BOOLEAN               DirtyKbd;
	BOOLEAN               DirtyMouse;
	BOOLEAN               DirtyTablet;
	KOSM_HID_KBD_REPORT   KbdState;
	KOSM_HID_MOUSE_REPORT MouseState;
	KOSM_HID_TABLET_REPORT TabletState;
	uint8_t               LedState;
} KOSM_INPUT_CONTEXT, *PKOSM_INPUT_CONTEXT;

WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(KOSM_INPUT_CONTEXT, KosmInputGetContext)

static int32_t KosmClampI32(int32_t Val, int32_t Lo, int32_t Hi)
{
	if (Val < Lo)
		return Lo;
	if (Val > Hi)
		return Hi;
	return Val;
}

static VOID KosmInputSubmitReport(PKOSM_INPUT_CONTEXT Ctx,
				  UCHAR ReportId,
				  PVOID Buffer,
				  ULONG Length)
{
	HID_XFER_PACKET packet;

	if (!Ctx->VhfHandle || !Ctx->VhfStarted)
		return;

	packet.reportBuffer = (PUCHAR)Buffer;
	packet.reportBufferLen = Length;
	packet.reportId = ReportId;
	(void)VhfReadReportSubmit(Ctx->VhfHandle, &packet);
}

static VOID KosmInputFlushKbd(PKOSM_INPUT_CONTEXT Ctx)
{
	if (!Ctx->DirtyKbd)
		return;
	Ctx->KbdState.ReportId = KOSM_HID_REPORT_ID_KBD;
	KosmInputSubmitReport(Ctx, KOSM_HID_REPORT_ID_KBD,
			      &Ctx->KbdState, sizeof(Ctx->KbdState));
	Ctx->DirtyKbd = FALSE;
}

static VOID KosmInputFlushMouse(PKOSM_INPUT_CONTEXT Ctx)
{
	if (!Ctx->DirtyMouse)
		return;
	Ctx->MouseState.ReportId = KOSM_HID_REPORT_ID_MOUSE;
	KosmInputSubmitReport(Ctx, KOSM_HID_REPORT_ID_MOUSE,
			      &Ctx->MouseState, sizeof(Ctx->MouseState));
	/* Clear relative axes after submission while keeping button state */
	Ctx->MouseState.DeltaX = 0;
	Ctx->MouseState.DeltaY = 0;
	Ctx->MouseState.Wheel = 0;
	Ctx->MouseState.HWheel = 0;
	Ctx->DirtyMouse = FALSE;
}

static VOID KosmInputFlushTablet(PKOSM_INPUT_CONTEXT Ctx)
{
	if (!Ctx->DirtyTablet)
		return;
	Ctx->TabletState.ReportId = KOSM_HID_REPORT_ID_TABLET;
	Ctx->TabletState.Flags |= KOSM_HID_DIG_IN_RANGE;
	KosmInputSubmitReport(Ctx, KOSM_HID_REPORT_ID_TABLET,
			      &Ctx->TabletState, sizeof(Ctx->TabletState));
	Ctx->TabletState.Wheel = 0;
	Ctx->TabletState.HWheel = 0;
	Ctx->DirtyTablet = FALSE;
}

static VOID KosmInputSyncDirty(PKOSM_INPUT_CONTEXT Ctx)
{
	KosmInputFlushKbd(Ctx);
	KosmInputFlushMouse(Ctx);
	KosmInputFlushTablet(Ctx);
}

static VOID KosmInputHandleKey(PKOSM_INPUT_CONTEXT Ctx,
			       uint32_t EvdevCode,
			       int32_t Value)
{
	uint8_t usage;
	BOOLEAN pressed = (Value != 0) ? TRUE : FALSE;

	if (EvdevCode == 0u || EvdevCode >= ARRAYSIZE(KosmEvdevToHidUsage))
		return;

	usage = KosmEvdevToHidUsage[EvdevCode];
	if (usage == 0u)
		return;

	if (usage >= 0xE0u && usage <= 0xE7u) {
		uint8_t bit = (uint8_t)(1u << (usage - 0xE0u));

		if (pressed)
			Ctx->KbdState.Modifiers |= bit;
		else
			Ctx->KbdState.Modifiers &= (uint8_t)~bit;
		Ctx->DirtyKbd = TRUE;
		return;
	}

	if (pressed) {
		ULONG i;
		ULONG emptySlot = KOSM_HID_KBD_MAX_KEYS;

		for (i = 0; i < KOSM_HID_KBD_MAX_KEYS; i++) {
			if (Ctx->KbdState.Keys[i] == usage)
				return; /* already held (auto-repeat) */
			if (Ctx->KbdState.Keys[i] == 0u && emptySlot == KOSM_HID_KBD_MAX_KEYS)
				emptySlot = i;
		}
		if (emptySlot < KOSM_HID_KBD_MAX_KEYS) {
			Ctx->KbdState.Keys[emptySlot] = usage;
			Ctx->DirtyKbd = TRUE;
		}
	} else {
		ULONG i;

		for (i = 0; i < KOSM_HID_KBD_MAX_KEYS; i++) {
			if (Ctx->KbdState.Keys[i] == usage) {
				Ctx->KbdState.Keys[i] = 0u;
				Ctx->DirtyKbd = TRUE;
			}
		}
	}
}

static VOID KosmInputAccumWheel(PKOSM_INPUT_CONTEXT Ctx,
				BOOLEAN Horiz,
				int32_t Notches)
{
	int32_t clamped;

	if (Notches == 0)
		return;
	clamped = KosmClampI32(Notches, -KOSM_INPUT_MAX_WHEEL_STEP,
				KOSM_INPUT_MAX_WHEEL_STEP);

	if (Ctx->ActiveMouse) {
		if (Horiz) {
			int32_t sum = (int32_t)Ctx->MouseState.HWheel + clamped;
			Ctx->MouseState.HWheel = (int8_t)KosmClampI32(sum, -127, 127);
		} else {
			int32_t sum = (int32_t)Ctx->MouseState.Wheel + clamped;
			Ctx->MouseState.Wheel = (int8_t)KosmClampI32(sum, -127, 127);
		}
		Ctx->DirtyMouse = TRUE;
	} else {
		if (Horiz) {
			int32_t sum = (int32_t)Ctx->TabletState.HWheel + clamped;
			Ctx->TabletState.HWheel = (int8_t)KosmClampI32(sum, -127, 127);
		} else {
			int32_t sum = (int32_t)Ctx->TabletState.Wheel + clamped;
			Ctx->TabletState.Wheel = (int8_t)KosmClampI32(sum, -127, 127);
		}
		Ctx->DirtyTablet = TRUE;
	}
}

static VOID KosmInputSetPointerButton(PKOSM_INPUT_CONTEXT Ctx,
				      uint32_t BtnCode,
				      BOOLEAN Pressed)
{
	uint8_t mouseBit = 0u;
	uint8_t digBit = 0u;

	switch (BtnCode) {
	case KOSM_INPUT_BTN_LEFT:
		mouseBit = KOSM_HID_BTN_LEFT;
		digBit = KOSM_HID_DIG_TIP;
		break;
	case KOSM_INPUT_BTN_RIGHT:
		mouseBit = KOSM_HID_BTN_RIGHT;
		digBit = KOSM_HID_DIG_BARREL;
		break;
	case KOSM_INPUT_BTN_MIDDLE:
		mouseBit = KOSM_HID_BTN_MIDDLE;
		digBit = KOSM_HID_DIG_SECONDARY;
		break;
	case KOSM_INPUT_BTN_SIDE:
		mouseBit = KOSM_HID_BTN_SIDE;
		digBit = KOSM_HID_DIG_SIDE;
		break;
	case KOSM_INPUT_BTN_EXTRA:
		mouseBit = KOSM_HID_BTN_EXTRA;
		digBit = KOSM_HID_DIG_EXTRA;
		break;
	case KOSM_INPUT_BTN_WHEEL_UP:
		if (Pressed)
			KosmInputAccumWheel(Ctx, FALSE, 1);
		return;
	case KOSM_INPUT_BTN_WHEEL_DOWN:
		if (Pressed)
			KosmInputAccumWheel(Ctx, FALSE, -1);
		return;
	case KOSM_INPUT_BTN_WHEEL_LEFT:
		if (Pressed)
			KosmInputAccumWheel(Ctx, TRUE, -1);
		return;
	case KOSM_INPUT_BTN_WHEEL_RIGHT:
		if (Pressed)
			KosmInputAccumWheel(Ctx, TRUE, 1);
		return;
	default:
		return;
	}

	if (Ctx->ActiveMouse) {
		if (Pressed)
			Ctx->MouseState.Buttons |= mouseBit;
		else
			Ctx->MouseState.Buttons &= (uint8_t)~mouseBit;
		Ctx->DirtyMouse = TRUE;
	} else {
		if (Pressed)
			Ctx->TabletState.Flags |= digBit;
		else
			Ctx->TabletState.Flags &= (uint8_t)~digBit;
		Ctx->DirtyTablet = TRUE;
	}
}

static VOID KosmInputDispatchEvent(PKOSM_INPUT_CONTEXT Ctx,
				   const struct kosm_input_event *Ev)
{
	switch (Ev->kind) {
	case KOSM_INPUT_KIND_NOP:
		return;

	case KOSM_INPUT_KIND_KEY:
		KosmInputHandleKey(Ctx, Ev->code, Ev->value);
		if ((Ev->flags & KOSM_INPUT_FLAG_SYNC) != 0u)
			KosmInputFlushKbd(Ctx);
		return;

	case KOSM_INPUT_KIND_BTN:
		KosmInputSetPointerButton(Ctx, Ev->code, Ev->value != 0 ? TRUE : FALSE);
		if ((Ev->flags & KOSM_INPUT_FLAG_SYNC) != 0u) {
			if (Ctx->ActiveMouse)
				KosmInputFlushMouse(Ctx);
			else
				KosmInputFlushTablet(Ctx);
		}
		return;

	case KOSM_INPUT_KIND_REL:
		if (Ev->code == KOSM_INPUT_AXIS_X) {
			int32_t dx = (int32_t)Ctx->MouseState.DeltaX + Ev->value;
			Ctx->MouseState.DeltaX = (int16_t)KosmClampI32(dx, -32767, 32767);
		} else if (Ev->code == KOSM_INPUT_AXIS_Y) {
			int32_t dy = (int32_t)Ctx->MouseState.DeltaY + Ev->value;
			Ctx->MouseState.DeltaY = (int16_t)KosmClampI32(dy, -32767, 32767);
		} else {
			return;
		}
		Ctx->DirtyMouse = TRUE;
		if ((Ev->flags & KOSM_INPUT_FLAG_SYNC) != 0u)
			KosmInputFlushMouse(Ctx);
		return;

	case KOSM_INPUT_KIND_ABS: {
		uint16_t pos = (uint16_t)KosmClampI32(Ev->value,
						       KOSM_INPUT_ABS_MIN,
						       KOSM_INPUT_ABS_MAX);

		if (Ev->code == KOSM_INPUT_AXIS_X)
			Ctx->TabletState.AbsX = pos;
		else if (Ev->code == KOSM_INPUT_AXIS_Y)
			Ctx->TabletState.AbsY = pos;
		else
			return;
		Ctx->DirtyTablet = TRUE;
		if ((Ev->flags & KOSM_INPUT_FLAG_SYNC) != 0u)
			KosmInputFlushTablet(Ctx);
		return;
	}

	case KOSM_INPUT_KIND_WHEEL:
		if (Ev->code != KOSM_INPUT_WHEEL_VERTICAL &&
		    Ev->code != KOSM_INPUT_WHEEL_HORIZONTAL)
			return;
		KosmInputAccumWheel(Ctx,
				    Ev->code == KOSM_INPUT_WHEEL_HORIZONTAL ? TRUE : FALSE,
				    Ev->value);
		if ((Ev->flags & KOSM_INPUT_FLAG_SYNC) != 0u) {
			if (Ctx->ActiveMouse)
				KosmInputFlushMouse(Ctx);
			else
				KosmInputFlushTablet(Ctx);
		}
		return;

	case KOSM_INPUT_KIND_POINTER_TARGET:
		KosmInputFlushMouse(Ctx);
		KosmInputFlushTablet(Ctx);
		if (Ev->code == KOSM_INPUT_POINTER_TABLET ||
		    Ev->code == KOSM_INPUT_POINTER_MOUSE) {
			Ctx->ActiveMouse = (Ev->code == KOSM_INPUT_POINTER_MOUSE) ? TRUE : FALSE;
			KosmStoreRelease32(
				KosmRingSvcStateU32(Ctx->Hdr,
						    KOSM_INPUT_SVC_STATE_ACTIVE_PTR_OFF),
				Ev->code);
		}
		return;

	case KOSM_INPUT_KIND_SYNC:
		KosmInputSyncDirty(Ctx);
		return;

	case KOSM_INPUT_KIND_REL_XY: {
		int32_t dx = (int32_t)Ctx->MouseState.DeltaX + (int32_t)Ev->code;
		int32_t dy = (int32_t)Ctx->MouseState.DeltaY + Ev->value;

		Ctx->MouseState.DeltaX = (int16_t)KosmClampI32(dx, -32767, 32767);
		Ctx->MouseState.DeltaY = (int16_t)KosmClampI32(dy, -32767, 32767);
		Ctx->DirtyMouse = TRUE;
		if ((Ev->flags & KOSM_INPUT_FLAG_SYNC) != 0u)
			KosmInputFlushMouse(Ctx);
		return;
	}

	case KOSM_INPUT_KIND_ABS_XY:
		Ctx->TabletState.AbsX = (uint16_t)KosmClampI32((int32_t)Ev->code,
								KOSM_INPUT_ABS_MIN,
								KOSM_INPUT_ABS_MAX);
		Ctx->TabletState.AbsY = (uint16_t)KosmClampI32(Ev->value,
								KOSM_INPUT_ABS_MIN,
								KOSM_INPUT_ABS_MAX);
		Ctx->DirtyTablet = TRUE;
		if ((Ev->flags & KOSM_INPUT_FLAG_SYNC) != 0u)
			KosmInputFlushTablet(Ctx);
		return;

	default:
		return;
	}
}

/*
 * Drains queued BAR 4 input events into VHF HID reports, updates tail with
 * release ordering, rings the input doorbell if producer is parked, and
 * re-arms MSI-X coalescing with a full Dekker barrier.
 */
static VOID KosmInputDrain(PKOSM_INPUT_CONTEXT Ctx)
{
	struct kosm_ring_hdr *hdr = Ctx->Hdr;
	ULONG total = 0u;
	ULONG pass;
	BOOLEAN needWork = FALSE;

	if (!hdr)
		return;

	WdfSpinLockAcquire(Ctx->DrainLock);
	if (InterlockedCompareExchange(&Ctx->Removing, 0, 0) != 0) {
		WdfSpinLockRelease(Ctx->DrainLock);
		return;
	}

	for (pass = 0; pass < KOSM_INPUT_MAX_DRAIN_PASSES; pass++) {
		uint64_t head = KosmLoadAcquire64(&hdr->head);
		uint64_t avail = KosmRingAvailable(head, Ctx->Tail);
		ULONG batch = 0u;

		if (avail > (uint64_t)Ctx->Capacity) {
			DbgPrint("kosminput: ring desync (head=%llu tail=%llu cap=%u); resyncing\n",
				 (unsigned long long)head,
				 (unsigned long long)Ctx->Tail,
				 (unsigned int)Ctx->Capacity);
			Ctx->Tail = head;
			KosmStoreRelease64(&hdr->tail, Ctx->Tail);
			avail = 0ULL;
		}

		while (avail > 0ULL && total < KOSM_INPUT_MAX_DRAIN_EVENTS) {
			struct kosm_input_event ev;
			uint32_t slot = (uint32_t)(Ctx->Tail & (uint64_t)Ctx->Mask);

			RtlCopyMemory(&ev, &Ctx->Entries[slot], sizeof(ev));
			Ctx->Tail++;
			avail--;
			batch++;
			total++;

			KosmInputDispatchEvent(Ctx, &ev);
		}

		if (batch > 0u) {
			KosmInputSyncDirty(Ctx);
			KosmStoreRelease64(&hdr->tail, Ctx->Tail);
			KosmWriteOnce64(&hdr->cons_batches,
					KosmReadOnce64(&hdr->cons_batches) + 1ULL);
			KosmMb();
			if (KosmReadOnce32(&hdr->prod_sleeping) != 0u) {
				Ctx->BusIf.RingDoorbell(Ctx->BusIf.InterfaceHeader.Context,
							KOSM_BUS_SVC_INPUT, 0u,
							(ULONG)Ctx->Tail);
			}
		}

		if (total >= KOSM_INPUT_MAX_DRAIN_EVENTS) {
			needWork = TRUE;
			break;
		}

		if (!KosmRingArmIrqAndCheck(hdr, Ctx->Tail))
			break;
	}

	if (pass == KOSM_INPUT_MAX_DRAIN_PASSES)
		needWork = TRUE;

	WdfSpinLockRelease(Ctx->DrainLock);

	if (needWork && InterlockedCompareExchange(&Ctx->Removing, 0, 0) == 0)
		WdfWorkItemEnqueue(Ctx->DrainWorkItem);
}

static VOID NTAPI KosmInputDrainWorkItem(_In_ WDFWORKITEM WorkItem)
{
	WDFDEVICE device = (WDFDEVICE)WdfWorkItemGetParentObject(WorkItem);
	PKOSM_INPUT_CONTEXT ctx = KosmInputGetContext(device);

	KosmInputDrain(ctx);
}

static VOID NTAPI KosmInputMsixDpc(_In_ PVOID Context, _In_ ULONG Vector)
{
	PKOSM_INPUT_CONTEXT ctx = (PKOSM_INPUT_CONTEXT)Context;

	UNREFERENCED_PARAMETER(Vector);
	KosmInputDrain(ctx);
}

static VOID NTAPI KosmInputOnEpoch(_In_ PVOID Context, _In_ ULONG NewEpoch)
{
	PKOSM_INPUT_CONTEXT ctx = (PKOSM_INPUT_CONTEXT)Context;
	uint64_t head;
	uint64_t hdrTail;

	WdfSpinLockAcquire(ctx->DrainLock);
	if (InterlockedCompareExchange(&ctx->Removing, 0, 0) == 0 && ctx->Hdr) {
		head = KosmLoadAcquire64(&ctx->Hdr->head);
		hdrTail = KosmReadOnce64(&ctx->Hdr->tail);
		if (head - ctx->Tail > (uint64_t)ctx->Capacity || hdrTail != ctx->Tail) {
			ctx->Tail = (head - hdrTail <= (uint64_t)ctx->Capacity) ? hdrTail : head;
		}
		KosmWriteOnce32(&ctx->Hdr->epoch, NewEpoch);

		/* Release any stuck keys/buttons across host restart */
		RtlZeroMemory(&ctx->KbdState, sizeof(ctx->KbdState));
		ctx->MouseState.Buttons = 0u;
		ctx->TabletState.Flags = KOSM_HID_DIG_IN_RANGE;
		ctx->DirtyKbd = TRUE;
		ctx->DirtyMouse = TRUE;
		ctx->DirtyTablet = TRUE;
		KosmInputSyncDirty(ctx);
	}
	WdfSpinLockRelease(ctx->DrainLock);

	KosmInputDrain(ctx);
}

static VOID NTAPI KosmInputVhfWriteReport(
	_In_ PVOID VhfClientContext,
	_In_ VHFOPERATIONHANDLE VhfOperationHandle,
	_In_ PVOID VhfOperationContext,
	_In_ PHID_XFER_PACKET HidTransferPacket)
{
	PKOSM_INPUT_CONTEXT ctx = (PKOSM_INPUT_CONTEXT)VhfClientContext;

	UNREFERENCED_PARAMETER(VhfOperationContext);

	if (HidTransferPacket && HidTransferPacket->reportId == KOSM_HID_REPORT_ID_KBD &&
	    HidTransferPacket->reportBuffer && HidTransferPacket->reportBufferLen >= 2u) {
		ctx->LedState = HidTransferPacket->reportBuffer[1];
	}
	VhfAsyncOperationComplete(VhfOperationHandle, STATUS_SUCCESS);
}

/* ------------------------------------------------------------------------
 * KMDF PnP / Power Callbacks for KOSMBUS\INPUT Child FDO
 * ------------------------------------------------------------------------ */

static NTSTATUS NTAPI KosmInputEvtDevicePrepareHardware(
	_In_ WDFDEVICE Device,
	_In_ WDFCMRESLIST ResourcesRaw,
	_In_ WDFCMRESLIST ResourcesTranslated)
{
	PKOSM_INPUT_CONTEXT ctx = KosmInputGetContext(Device);
	struct kosm_ring_hdr *hdr;
	uint32_t magic;
	uint32_t version;
	uint32_t svcId;
	uint32_t cap;
	uint32_t entrySize;
	uint32_t descOff;
	uint64_t head;
	uint64_t tail;
	VHF_CONFIG vhfCfg;
	NTSTATUS status;

	UNREFERENCED_PARAMETER(ResourcesRaw);
	UNREFERENCED_PARAMETER(ResourcesTranslated);

	status = WdfFdoQueryForInterface(Device,
					 &GUID_KOSMBUS_INTERFACE_STANDARD,
					 (PINTERFACE)&ctx->BusIf,
					 sizeof(ctx->BusIf),
					 KOSMBUS_INTERFACE_VERSION,
					 NULL);
	if (!NT_SUCCESS(status))
		return status;
	ctx->BusIfAcquired = TRUE;

	status = ctx->BusIf.GetServiceDesc(ctx->BusIf.InterfaceHeader.Context,
					   KOSM_BUS_SVC_INPUT, &ctx->SvcDesc);
	if (!NT_SUCCESS(status))
		return status;

	hdr = (struct kosm_ring_hdr *)ctx->BusIf.GetBar4Va(
		ctx->BusIf.InterfaceHeader.Context,
		KOSM_BUS_BAR4_INPUT_OFFSET,
		KOSM_BUS_BAR4_INPUT_SIZE);
	if (!hdr)
		return STATUS_NO_SUCH_DEVICE;

	magic = KosmLoadAcquire32(&hdr->magic);
	version = KosmReadOnce32(&hdr->version);
	svcId = KosmReadOnce32(&hdr->service_id);
	cap = KosmReadOnce32(&hdr->capacity);
	entrySize = KosmReadOnce32(&hdr->entry_size);
	descOff = KosmReadOnce32(&hdr->desc_offset);

	if (magic != KOSM_BUS_RING_MAGIC ||
	    version != KOSM_BUS_RING_VERSION ||
	    svcId != KOSM_BUS_SVC_INPUT ||
	    entrySize != KOSM_INPUT_SLICE_ENTRY_SIZE ||
	    cap != KOSM_INPUT_SLICE_CAPACITY ||
	    descOff != KOSM_INPUT_SLICE_DESC_OFFSET ||
	    !KosmIsPowerOfTwo(cap) ||
	    (uint64_t)descOff + (uint64_t)cap * (uint64_t)entrySize > KOSM_BUS_BAR4_INPUT_SIZE) {
		DbgPrint("kosminput: invalid input ring hdr magic=%#x ver=%u svc=%u cap=%u\n",
			 (unsigned int)magic, (unsigned int)version,
			 (unsigned int)svcId, (unsigned int)cap);
		return STATUS_DEVICE_DATA_ERROR;
	}

	ctx->Hdr = hdr;
	ctx->Entries = (const struct kosm_input_event *)((const UCHAR *)hdr + descOff);
	ctx->Capacity = cap;
	ctx->Mask = cap - 1u;

	head = KosmLoadAcquire64(&hdr->head);
	tail = KosmReadOnce64(&hdr->tail);
	if (head - tail > (uint64_t)cap) {
		tail = head;
		KosmStoreRelease64(&hdr->tail, tail);
	}
	ctx->Tail = tail;

	/* Initialize Virtual HID Framework composite device */
	VHF_CONFIG_INIT(&vhfCfg,
			WdfDeviceWdmGetDeviceObject(Device),
			(USHORT)sizeof(KosmInputHidReportDescriptor),
			(PUCHAR)KosmInputHidReportDescriptor);
	vhfCfg.VhfClientContext = ctx;
	vhfCfg.VendorID = KOSM_BUS_PCI_VENDOR;
	vhfCfg.ProductID = KOSM_BUS_PCI_DEVICE;
	vhfCfg.VersionNumber = 0x0100u;
	vhfCfg.EvtVhfAsyncOperationWriteReport = KosmInputVhfWriteReport;

	status = VhfCreate(&vhfCfg, &ctx->VhfHandle);
	if (!NT_SUCCESS(status)) {
		DbgPrint("kosminput: VhfCreate failed: %#x\n", (unsigned int)status);
		return status;
	}

	status = VhfStart(ctx->VhfHandle);
	if (!NT_SUCCESS(status)) {
		DbgPrint("kosminput: VhfStart failed: %#x\n", (unsigned int)status);
		VhfDelete(ctx->VhfHandle, TRUE);
		ctx->VhfHandle = NULL;
		return status;
	}
	ctx->VhfStarted = TRUE;

	ctx->MsixVector = (ctx->SvcDesc.msix_count > 0u) ?
			  (ULONG)ctx->SvcDesc.msix_base : KOSM_BUS_MSIX_INPUT_BASE;

	status = ctx->BusIf.RegisterEpochCallback(ctx->BusIf.InterfaceHeader.Context,
						  KOSM_BUS_SVC_INPUT,
						  KosmInputOnEpoch, ctx);
	if (!NT_SUCCESS(status))
		goto err_vhf;
	ctx->EpochRegistered = TRUE;

	status = ctx->BusIf.RegisterMsixHandler(ctx->BusIf.InterfaceHeader.Context,
						ctx->MsixVector,
						NULL, KosmInputMsixDpc, ctx);
	if (!NT_SUCCESS(status))
		goto err_epoch;
	ctx->MsixRegistered = TRUE;

	/* Advertise active keyboard/mouse/tablet capabilities */
	KosmStoreRelease32(KosmRingSvcStateU32(hdr, KOSM_INPUT_SVC_STATE_CAPS_OFF),
			   KOSM_INPUT_CAP_MOUSE | KOSM_INPUT_CAP_TABLET |
				   KOSM_INPUT_CAP_KBD);
	KosmStoreRelease32(KosmRingSvcStateU32(hdr, KOSM_INPUT_SVC_STATE_ACTIVE_PTR_OFF),
			   KOSM_INPUT_POINTER_TABLET);

	InterlockedExchange(&ctx->Removing, 0);
	KosmInputDrain(ctx);

	DbgPrint("kosminput: ready (cap=%u, msix=%u)\n",
		 (unsigned int)cap, (unsigned int)ctx->MsixVector);
	return STATUS_SUCCESS;

err_epoch:
	ctx->BusIf.UnregisterEpochCallback(ctx->BusIf.InterfaceHeader.Context,
					   KOSM_BUS_SVC_INPUT);
	ctx->EpochRegistered = FALSE;
err_vhf:
	VhfDelete(ctx->VhfHandle, TRUE);
	ctx->VhfHandle = NULL;
	ctx->VhfStarted = FALSE;
	return status;
}

static NTSTATUS NTAPI KosmInputEvtDeviceReleaseHardware(
	_In_ WDFDEVICE Device,
	_In_ WDFCMRESLIST ResourcesTranslated)
{
	PKOSM_INPUT_CONTEXT ctx = KosmInputGetContext(Device);

	UNREFERENCED_PARAMETER(ResourcesTranslated);

	InterlockedExchange(&ctx->Removing, 1);

	if (ctx->Hdr) {
		KosmWriteOnce32(&ctx->Hdr->irq_state, KOSM_IRQ_FIRED);
		KosmMb();
	}

	if (ctx->BusIfAcquired) {
		if (ctx->MsixRegistered) {
			ctx->BusIf.UnregisterMsixHandler(
				ctx->BusIf.InterfaceHeader.Context,
				ctx->MsixVector);
			ctx->MsixRegistered = FALSE;
		}
		if (ctx->EpochRegistered) {
			ctx->BusIf.UnregisterEpochCallback(
				ctx->BusIf.InterfaceHeader.Context,
				KOSM_BUS_SVC_INPUT);
			ctx->EpochRegistered = FALSE;
		}
	}

	/* Ensure all in-flight MSI-X/epoch DPCs exit before deleting VHF/workitem */
	KeFlushQueuedDpcs();
	if (ctx->DrainLock) {
		WdfSpinLockAcquire(ctx->DrainLock);
		WdfSpinLockRelease(ctx->DrainLock);
	}

	if (ctx->DrainWorkItem)
		WdfWorkItemFlush(ctx->DrainWorkItem);

	if (ctx->VhfHandle) {
		VhfDelete(ctx->VhfHandle, TRUE);
		ctx->VhfHandle = NULL;
		ctx->VhfStarted = FALSE;
	}

	if (ctx->BusIfAcquired) {
		ctx->BusIf.InterfaceHeader.InterfaceDereference(
			ctx->BusIf.InterfaceHeader.Context);
		ctx->BusIfAcquired = FALSE;
	}

	ctx->Hdr = NULL;
	ctx->Entries = NULL;
	return STATUS_SUCCESS;
}

static NTSTATUS NTAPI KosmInputEvtDeviceAdd(
	_In_ WDFDRIVER Driver,
	_Inout_ PWDFDEVICE_INIT DeviceInit)
{
	WDF_PNPPOWER_EVENT_CALLBACKS pnpCallbacks;
	WDF_OBJECT_ATTRIBUTES attrs;
	WDF_WORKITEM_CONFIG workCfg;
	WDFDEVICE device;
	PKOSM_INPUT_CONTEXT ctx;
	NTSTATUS status;

	UNREFERENCED_PARAMETER(Driver);

	WDF_PNPPOWER_EVENT_CALLBACKS_INIT(&pnpCallbacks);
	pnpCallbacks.EvtDevicePrepareHardware = KosmInputEvtDevicePrepareHardware;
	pnpCallbacks.EvtDeviceReleaseHardware = KosmInputEvtDeviceReleaseHardware;
	WdfDeviceInitSetPnpPowerEventCallbacks(DeviceInit, &pnpCallbacks);

	WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attrs, KOSM_INPUT_CONTEXT);
	status = WdfDeviceCreate(&DeviceInit, &attrs, &device);
	if (!NT_SUCCESS(status))
		return status;

	ctx = KosmInputGetContext(device);
	RtlZeroMemory(ctx, sizeof(*ctx));
	ctx->Device = device;

	WDF_OBJECT_ATTRIBUTES_INIT(&attrs);
	attrs.ParentObject = device;
	status = WdfSpinLockCreate(&attrs, &ctx->DrainLock);
	if (!NT_SUCCESS(status))
		return status;

	WDF_WORKITEM_CONFIG_INIT(&workCfg, KosmInputDrainWorkItem);
	WDF_OBJECT_ATTRIBUTES_INIT(&attrs);
	attrs.ParentObject = device;
	status = WdfWorkItemCreate(&workCfg, &attrs, &ctx->DrainWorkItem);
	if (!NT_SUCCESS(status))
		return status;

	return STATUS_SUCCESS;
}

NTSTATUS NTAPI DriverEntry(
	_In_ PDRIVER_OBJECT DriverObject,
	_In_ PUNICODE_STRING RegistryPath)
{
	WDF_DRIVER_CONFIG config;

	WDF_DRIVER_CONFIG_INIT(&config, KosmInputEvtDeviceAdd);
	config.DriverPoolTag = KOSMBUS_POOL_TAG_INPUT;

	return WdfDriverCreate(DriverObject,
			       RegistryPath,
			       WDF_NO_OBJECT_ATTRIBUTES,
			       &config,
			       WDF_NO_HANDLE);
}
