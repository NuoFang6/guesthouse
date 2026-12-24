// SPDX-License-Identifier: GPL-2.0-only OR MIT
//
// DriverEntry and the table of DDIs the graphics kernel calls. Each DDI here
// is a thin entry that finds the adapter and hands the call to the file that
// does the work: adapter.c (start, power, queries), vidpn.c (modes),
// present.c (the bugcheck screen), interrupt.c and escape.c. The driver
// registers as a full render and display driver; the entries only that
// model has are in driver_full.c.
//
// The table's shape follows viogpudo's driver.cpp in utmapp/viogpu-wddm
// (BSD-3-Clause, Copyright (C) 2019-2022 Red Hat, Inc.); the code is ours.

#include "pvg.h"

#define POOL_TAG	'dwxR'

static DXGKDDI_ADD_DEVICE add_device;
static DXGKDDI_START_DEVICE start_device;
static DXGKDDI_STOP_DEVICE stop_device;
static DXGKDDI_RESET_DEVICE reset_device;
static DXGKDDI_REMOVE_DEVICE remove_device;
static DXGKDDI_DISPATCH_IO_REQUEST dispatch_io_request;
static DXGKDDI_INTERRUPT_ROUTINE interrupt_routine;
static DXGKDDI_DPC_ROUTINE dpc_routine;
static DXGKDDI_QUERY_CHILD_RELATIONS query_child_relations;
static DXGKDDI_QUERY_CHILD_STATUS query_child_status;
static DXGKDDI_QUERY_DEVICE_DESCRIPTOR query_device_descriptor;
static DXGKDDI_SET_POWER_STATE set_power_state;
static DXGKDDI_UNLOAD unload;
static DXGKDDI_QUERY_INTERFACE query_interface;
static DXGKDDI_QUERYADAPTERINFO query_adapter_info;
static DXGKDDI_SETPOINTERPOSITION set_pointer_position;
static DXGKDDI_SETPOINTERSHAPE set_pointer_shape;
static DXGKDDI_ESCAPE escape;
static DXGKDDI_ISSUPPORTEDVIDPN is_supported_vidpn;
static DXGKDDI_RECOMMENDFUNCTIONALVIDPN recommend_functional_vidpn;
static DXGKDDI_ENUMVIDPNCOFUNCMODALITY enum_cofunc_modality;
static DXGKDDI_SETVIDPNSOURCEVISIBILITY set_source_visibility;
static DXGKDDI_COMMITVIDPN commit_vidpn;
static DXGKDDI_UPDATEACTIVEVIDPNPRESENTPATH update_active_path;
static DXGKDDI_RECOMMENDMONITORMODES recommend_monitor_modes;
static DXGKDDI_QUERYVIDPNHWCAPABILITY query_vidpn_hw_capability;
static DXGKDDI_STOP_DEVICE_AND_RELEASE_POST_DISPLAY_OWNERSHIP release_post_display;
static DXGKDDI_SYSTEM_DISPLAY_ENABLE system_display_enable;
static DXGKDDI_SYSTEM_DISPLAY_WRITE system_display_write;

DRIVER_INITIALIZE DriverEntry;
static PDRIVER_OBJECT display_driver;

// The entries of this file; driver_full.c fills the rest of the table.
#define FILL_COMMON(init)							\
	do {								\
		(init).DxgkDdiAddDevice = add_device;			\
		(init).DxgkDdiStartDevice = start_device;		\
		(init).DxgkDdiStopDevice = stop_device;			\
		(init).DxgkDdiResetDevice = reset_device;		\
		(init).DxgkDdiRemoveDevice = remove_device;		\
		(init).DxgkDdiDispatchIoRequest = dispatch_io_request;	\
		(init).DxgkDdiInterruptRoutine = interrupt_routine;	\
		(init).DxgkDdiDpcRoutine = dpc_routine;			\
		(init).DxgkDdiQueryChildRelations = query_child_relations; \
		(init).DxgkDdiQueryChildStatus = query_child_status;	\
		(init).DxgkDdiQueryDeviceDescriptor = query_device_descriptor; \
		(init).DxgkDdiSetPowerState = set_power_state;		\
		(init).DxgkDdiUnload = unload;				\
		(init).DxgkDdiQueryInterface = query_interface;		\
		(init).DxgkDdiQueryAdapterInfo = query_adapter_info;	\
		(init).DxgkDdiSetPointerPosition = set_pointer_position; \
		(init).DxgkDdiSetPointerShape = set_pointer_shape;	\
		(init).DxgkDdiEscape = escape;				\
		(init).DxgkDdiIsSupportedVidPn = is_supported_vidpn;	\
		(init).DxgkDdiRecommendFunctionalVidPn = recommend_functional_vidpn; \
		(init).DxgkDdiEnumVidPnCofuncModality = enum_cofunc_modality; \
		(init).DxgkDdiSetVidPnSourceVisibility = set_source_visibility; \
		(init).DxgkDdiCommitVidPn = commit_vidpn;		\
		(init).DxgkDdiUpdateActiveVidPnPresentPath = update_active_path; \
		(init).DxgkDdiRecommendMonitorModes = recommend_monitor_modes; \
		(init).DxgkDdiQueryVidPnHWCapability = query_vidpn_hw_capability; \
		(init).DxgkDdiStopDeviceAndReleasePostDisplayOwnership = release_post_display; \
		(init).DxgkDdiSystemDisplayEnable = system_display_enable; \
		(init).DxgkDdiSystemDisplayWrite = system_display_write; \
	} while (0)

static NTSTATUS initialize_full(PDRIVER_OBJECT driver, PUNICODE_STRING registry_path)
{
	DRIVER_INITIALIZATION_DATA init;

	RtlZeroMemory(&init, sizeof(init));
	FILL_COMMON(init);
	ruxnwddm_fill_full(&init);
	return DxgkInitialize(driver, registry_path, &init);
}

NTSTATUS DriverEntry(PDRIVER_OBJECT driver, PUNICODE_STRING registry_path)
{
	NTSTATUS status;

	status = ruxnwddm_record_init(registry_path);
	if (!NT_SUCCESS(status))
		return status;

	ruxnwddm_record_ulong(L"Model", 2);
	display_driver = driver;
	status = initialize_full(driver, registry_path);
	ruxnwddm_record_ulong(L"InitializeStatus", (ULONG)status);
	if (!NT_SUCCESS(status))
		ruxnwddm_record_free();
	return status;
}

// Declared in ntifs.h, which conflicts with the display headers.
NTKERNELAPI PDEVICE_OBJECT IoGetLowerDeviceObject(PDEVICE_OBJECT device);

// IoSetCompletionRoutineEx needs our device, even with a filter above it.
PDEVICE_OBJECT ruxnwddm_reference_display(RUXNWDDM_ADAPTER *a)
{
	PDEVICE_OBJECT device = IoGetAttachedDeviceReference(a->pdo);

	while (device && device->DriverObject != display_driver) {
		PDEVICE_OBJECT next = IoGetLowerDeviceObject(device);
		ObDereferenceObject(device);
		device = next;
	}
	return device;
}

static void unload(void)
{
	ruxnwddm_record_free();
}

static NTSTATUS add_device(PDEVICE_OBJECT pdo, PVOID *context)
{
	RUXNWDDM_ADAPTER *a;

	if (!pdo || !context)
		return STATUS_INVALID_PARAMETER;
	a = ExAllocatePool2(POOL_FLAG_NON_PAGED, sizeof(*a), POOL_TAG);
	if (!a)
		return STATUS_NO_MEMORY;
	a->pdo = pdo;
	KeInitializeEvent(&a->video_gate, SynchronizationEvent, TRUE);
	KeInitializeEvent(&a->video_wake, SynchronizationEvent, FALSE);
	a->adapter_power = PowerDeviceD0;
	a->monitor_power = PowerDeviceD0;
	a->source_visible = TRUE;
	KeInitializeSpinLock(&a->mode_lock);
	KeInitializeSpinLock(&a->flip.vsync_lock);
	ruxnwddm_blt_init(a);
	ruxnwddm_alloc_list_init(a);
	a->pvg = ExAllocatePool2(POOL_FLAG_NON_PAGED, sizeof(*a->pvg), POOL_TAG);
	if (!a->pvg) {
		ExFreePoolWithTag(a, POOL_TAG);
		return STATUS_NO_MEMORY;
	}
	pvg_init(a->pvg, a);
	*context = a;
	ruxnwddm_record_count(L"AddDeviceCount");
	return STATUS_SUCCESS;
}

static NTSTATUS remove_device(PVOID context)
{
	RUXNWDDM_ADAPTER *a = context;

	if (a) {
		ruxnwddm_video_stop(a, TRUE);
		// The display's client goes with the adapter; every program's
		// client went with its kernel device.
		if (a->pvg && a->pvg->display_client)
			pvg_client_close(a->pvg->display_client);
		if (a->pvg) {
			pvg_cursor_free(a->pvg);
			ExFreePoolWithTag(a->pvg, POOL_TAG);
		}
		ExFreePoolWithTag(a, POOL_TAG);
	}
	return STATUS_SUCCESS;
}

static NTSTATUS start_device(PVOID context, PDXGK_START_INFO start_info,
			     PDXGKRNL_INTERFACE dxgk, PULONG views, PULONG children)
{
	return ruxnwddm_start(context, start_info, dxgk, views, children);
}

static NTSTATUS stop_device(PVOID context)
{
	return ruxnwddm_stop(context);
}

// Called at bugcheck time to put the display in a known state. Nothing is
// done here: SystemDisplayEnable has the device show the firmware's
// framebuffer again (present.c).
static void reset_device(PVOID context)
{
	UNREFERENCED_PARAMETER(context);
}

static NTSTATUS dispatch_io_request(PVOID context, ULONG source, PVIDEO_REQUEST_PACKET packet)
{
	UNREFERENCED_PARAMETER(context);
	UNREFERENCED_PARAMETER(source);
	UNREFERENCED_PARAMETER(packet);
	return STATUS_NOT_SUPPORTED;
}

static BOOLEAN interrupt_routine(PVOID context, ULONG message)
{
	return ruxnwddm_interrupt(context, message);
}

static void dpc_routine(PVOID context)
{
	ruxnwddm_dpc(context);
}

static NTSTATUS query_child_relations(PVOID context, PDXGK_CHILD_DESCRIPTOR children, ULONG size)
{
	return ruxnwddm_note(L"FailChildRelations",
			     ruxnwddm_query_child_relations(context, children, size));
}

static NTSTATUS query_child_status(PVOID context, PDXGK_CHILD_STATUS status, BOOLEAN non_destructive)
{
	UNREFERENCED_PARAMETER(non_destructive);
	return ruxnwddm_note(L"FailChildStatus", ruxnwddm_query_child_status(context, status));
}

#ifndef STATUS_MONITOR_NO_MORE_DESCRIPTOR_DATA
#define STATUS_MONITOR_NO_MORE_DESCRIPTOR_DATA	((NTSTATUS)0xC01D0008L)
#endif

static UCHAR edid_checksum(const UCHAR *block)
{
	ULONG sum = 0, i;

	for (i = 0; i < 127; i++)
		sum += block[i];
	return (UCHAR)((256u - (sum & 0xffu)) & 0xffu);
}

static void write_dtd(UCHAR *dtd, ULONG w, ULONG h, ULONG hz)
{
	const ULONG hblank = 160, vblank = 45;
	ULONG pclk;

	if (w > 4095u)
		w = 4095u;
	if (h > 4095u)
		h = 4095u;
	pclk = (ULONG)(((ULONG64)(w + hblank) * (h + vblank) * hz) / 10000ULL);
	if (pclk > 65535u)
		pclk = (ULONG)(((ULONG64)(w + hblank) * (h + vblank) * 60u) / 10000ULL);
	if (pclk > 65535u)
		pclk = 65535u;

	dtd[0] = (UCHAR)(pclk & 0xffu);
	dtd[1] = (UCHAR)(pclk >> 8);
	dtd[2] = (UCHAR)(w & 0xffu);
	dtd[3] = (UCHAR)(hblank & 0xffu);
	dtd[4] = (UCHAR)(((w >> 8) & 0x0fu) << 4 | ((hblank >> 8) & 0x0fu));
	dtd[5] = (UCHAR)(h & 0xffu);
	dtd[6] = (UCHAR)(vblank & 0xffu);
	dtd[7] = (UCHAR)(((h >> 8) & 0x0fu) << 4 | ((vblank >> 8) & 0x0fu));
	dtd[8] = 48;
	dtd[9] = 32;
	dtd[10] = (3u << 4) | 6u;
	dtd[12] = 0x54;		// 340 mm wide (0x154)
	dtd[13] = 0xbe;		// 190 mm tall (0x0be)
	dtd[14] = 0x10;
	dtd[17] = 0x18;
}

// Keep Block 0 static so Windows CCD preserves one RXN00010_01_07EA_<edid[127]> monitor
// identity across window resizes, while updating the CTA-861-G extension Block 1 DTD so
// Windows re-reads RecommendMonitorModes after a hotplug pulse.
static void build_edid(RUXNWDDM_ADAPTER *a, UCHAR edid[256])
{
	static const UCHAR cta_hdr[] = {
		0x02, 0x03, 0x0f, 0x01,
		0xe3, 0x05, 0x80, 0x00,			// CTA Colorimetry: BT.2020 RGB
		0xe6, 0x06, 0x05, 0x01, 0x8a, 0x60, 0x08	// HDR Static Metadata: SDR + PQ, 1000 nits
	};
	static const UCHAR range_desc[18] = {
		0x00, 0x00, 0x00, 0xfd, 0x00,
		24, 240, 15, 255, 60, 0x00, 0x0a,
		0x20, 0x20, 0x20, 0x20, 0x20, 0x20
	};
	static const UCHAR name_desc[18] = {
		0x00, 0x00, 0x00, 0xfc, 0x00,
		'G', 'u', 'e', 's', 't', 'h', 'o', 'u', 's', 'e', '\n', ' ', ' '
	};
	static const UCHAR dummy_desc[18] = {
		0x00, 0x00, 0x00, 0x10, 0x00
	};
	BOOLEAN hdr = kosm_hdr10_scanout(a);
	ULONG w = 1280, h = 800, hz = 60;
	KIRQL irql;
	ULONG i;

	RtlZeroMemory(edid, 256);
	KeAcquireSpinLock(&a->mode_lock, &irql);
	if (a->mode_count && a->modes[0].width && a->modes[0].height) {
		w = a->modes[0].width;
		h = a->modes[0].height;
		hz = a->modes[0].refresh_hz ? a->modes[0].refresh_hz : 60;
	} else if (a->scanout.width && a->scanout.height) {
		w = a->scanout.width;
		h = a->scanout.height;
	}
	KeReleaseSpinLock(&a->mode_lock, irql);

	// EDID 1.4 Base Block: digital 10-bit DisplayPort, Display-P3 chromaticity.
	edid[0] = 0x00;
	for (i = 1; i <= 6; i++)
		edid[i] = 0xff;
	edid[7] = 0x00;
	edid[8] = 0x4b;		// "RXN"
	edid[9] = 0x0e;
	edid[10] = 0x01;
	edid[16] = 1;
	edid[17] = 36;		// 2026
	edid[18] = 1;
	edid[19] = 4;
	edid[20] = hdr ? 0xb5 : 0xa5;	// digital, 10 bpc, DisplayPort
	edid[21] = 34;		// 34 cm wide (~15.3" Retina class)
	edid[22] = 19;		// 19 cm tall
	edid[23] = 120;		// gamma 2.2
	edid[24] = 0x03;	// preferred timing native, continuous frequency
	{
		const ULONG rx = 696, ry = 328, gx = 271, gy = 707;
		const ULONG bx = 154, by = 61, wx = 320, wy = 337;

		edid[25] = (UCHAR)(((rx & 3u) << 6) | ((ry & 3u) << 4) | ((gx & 3u) << 2) | (gy & 3u));
		edid[26] = (UCHAR)(((bx & 3u) << 6) | ((by & 3u) << 4) | ((wx & 3u) << 2) | (wy & 3u));
		edid[27] = (UCHAR)(rx >> 2);
		edid[28] = (UCHAR)(ry >> 2);
		edid[29] = (UCHAR)(gx >> 2);
		edid[30] = (UCHAR)(gy >> 2);
		edid[31] = (UCHAR)(bx >> 2);
		edid[32] = (UCHAR)(by >> 2);
		edid[33] = (UCHAR)(wx >> 2);
		edid[34] = (UCHAR)(wy >> 2);
	}
	for (i = 38; i < 54; i++)
		edid[i] = 0x01;

	// Keep the virtual monitor identity stable. Window sizes and refresh
	// rates are enumerated by the miniport, including timings above the
	// 16-bit pixel-clock field in an EDID detailed timing descriptor.
	write_dtd(edid + 54, 1280, 800, 60);
	RtlCopyMemory(edid + 72, range_desc, sizeof(range_desc));
	edid[72 + 4] = 0x08; // EDID 1.4 maximum horizontal frequency offset
	edid[72 + 9] = 255;  // 2550 MHz maximum pixel clock
	RtlCopyMemory(edid + 90, name_desc, sizeof(name_desc));
	RtlCopyMemory(edid + 108, dummy_desc, sizeof(dummy_desc));
	edid[126] = hdr ? 1 : 0;
	edid[127] = edid_checksum(edid);
	if (!hdr)
		return;

	RtlCopyMemory(edid + 128, cta_hdr, sizeof(cta_hdr));
	write_dtd(edid + 128 + sizeof(cta_hdr), w, h, hz);
	edid[255] = edid_checksum(edid + 128);
}

// Synthesize an EDID 1.4 + CTA-861-G HDR extension for the adapter so
// Windows discovers BT.2020 / ST 2084 HDR capability alongside dynamic modes.
static NTSTATUS query_device_descriptor(PVOID context, ULONG child, PDXGK_DEVICE_DESCRIPTOR descriptor)
{
	RUXNWDDM_ADAPTER *a = (RUXNWDDM_ADAPTER *)context;
	UCHAR edid[256];
	ULONG avail, length;

	if (child != RUXNWDDM_TARGET_ID)
		return STATUS_GRAPHICS_CHILD_DESCRIPTOR_NOT_SUPPORTED;
	if (!descriptor || !descriptor->DescriptorBuffer || !descriptor->DescriptorLength)
		return STATUS_INVALID_PARAMETER;
	build_edid(a, edid);
	length = edid[126] ? sizeof(edid) : 128u;
	if (descriptor->DescriptorOffset >= length)
		return STATUS_MONITOR_NO_MORE_DESCRIPTOR_DATA;
	avail = min(descriptor->DescriptorLength, length - descriptor->DescriptorOffset);
	RtlCopyMemory(descriptor->DescriptorBuffer, edid + descriptor->DescriptorOffset, avail);
	descriptor->DescriptorLength = avail;
	ruxnwddm_klog_event(" ddi QueryDeviceDescriptor off,len,c01", descriptor->DescriptorOffset, avail,
			    ((ULONG64)edid[127] << 8) | edid[255], STATUS_SUCCESS);
	return STATUS_SUCCESS;
}

static NTSTATUS set_power_state(PVOID context, ULONG uid, DEVICE_POWER_STATE state, POWER_ACTION action)
{
	return ruxnwddm_set_power(context, uid, state, action);
}

static NTSTATUS query_interface(PVOID context, PQUERY_INTERFACE query)
{
	UNREFERENCED_PARAMETER(context);
	UNREFERENCED_PARAMETER(query);
	return STATUS_NOT_SUPPORTED;
}

static NTSTATUS query_adapter_info(const HANDLE context, const DXGKARG_QUERYADAPTERINFO *args)
{
	RUXNWDDM_ADAPTER *a = (RUXNWDDM_ADAPTER *)context;

	NTSTATUS status;

	ruxnwddm_record_ulong(L"LastQueryType", (ULONG)args->Type);
	status = ruxnwddm_note(L"FailQueryAdapterInfo", ruxnwddm_query_adapter_info_full(a, args));
	// Item B's probe: each query's type, sizes and answer in the lab log.
	ruxnwddm_klog_event(" ddi QueryAdapterInfo type,in,out", (ULONG)args->Type, args->InputDataSize,
			    args->OutputDataSize, status);
	return status;
}

// The pointer's shape and place are kept for the flip worker to send to the
// display (pvg_cursor.c).
static NTSTATUS set_pointer_position(const HANDLE context, const DXGKARG_SETPOINTERPOSITION *args)
{
	RUXNWDDM_ADAPTER *a = (RUXNWDDM_ADAPTER *)context;

	if (!a->pvg)
		return STATUS_NOT_SUPPORTED;
	return pvg_cursor_set_position(a->pvg, args);
}

static NTSTATUS set_pointer_shape(const HANDLE context, const DXGKARG_SETPOINTERSHAPE *args)
{
	RUXNWDDM_ADAPTER *a = (RUXNWDDM_ADAPTER *)context;

	if (!a->pvg)
		return STATUS_NOT_SUPPORTED;
	return pvg_cursor_set_shape(a->pvg, args);
}

static NTSTATUS escape(const HANDLE context, const DXGKARG_ESCAPE *args)
{
	NTSTATUS status = ruxnwddm_escape((RUXNWDDM_ADAPTER *)context, args);

	// Item B's probe: escapes that fail (ours succeed by the thousand).
	if (!NT_SUCCESS(status))
		ruxnwddm_klog_event(" ddi Escape failed size,flags", args->PrivateDriverDataSize, args->Flags.Value, 0,
				    status);
	return status;
}

static NTSTATUS is_supported_vidpn(const HANDLE context, DXGKARG_ISSUPPORTEDVIDPN *args)
{
	RUXNWDDM_ADAPTER *a = (RUXNWDDM_ADAPTER *)context;
	NTSTATUS status = ruxnwddm_note(L"FailIsSupportedVidPn", ruxnwddm_is_supported_vidpn(a, args));

	ruxnwddm_klog_event(" ddi IsSupportedVidPn sup,adopt", args->IsVidPnSupported,
			    (ULONG)InterlockedCompareExchange(&a->adopt_preferred, 0, 0), 0, status);
	return status;
}

// Windows asks this only when it has no configuration of its own; with one
// source and one target it builds the obvious one itself.
static NTSTATUS recommend_functional_vidpn(const HANDLE context,
					   const DXGKARG_RECOMMENDFUNCTIONALVIDPN *const args)
{
	UNREFERENCED_PARAMETER(context);
	UNREFERENCED_PARAMETER(args);
	return STATUS_GRAPHICS_NO_RECOMMENDED_FUNCTIONAL_VIDPN;
}

static NTSTATUS enum_cofunc_modality(const HANDLE context,
				     const DXGKARG_ENUMVIDPNCOFUNCMODALITY *const args)
{
	NTSTATUS status = ruxnwddm_note(L"FailCofuncModality", ruxnwddm_enum_cofunc_modality((RUXNWDDM_ADAPTER *)context, args));

	ruxnwddm_klog_event(" ddi EnumCofuncModality", 0, 0, 0, status);
	return status;
}

static NTSTATUS set_source_visibility(const HANDLE context, const DXGKARG_SETVIDPNSOURCEVISIBILITY *args)
{
	RUXNWDDM_ADAPTER *a = (RUXNWDDM_ADAPTER *)context;

	if (args->VidPnSourceId != RUXNWDDM_SOURCE_ID && args->VidPnSourceId != D3DDDI_ID_ALL)
		return STATUS_INVALID_PARAMETER;
	a->source_visible = args->Visible;
	ruxnwddm_klog_event(" ddi SetVidPnSourceVisibility source,visible", args->VidPnSourceId, args->Visible, 0, 0);
	if (!args->Visible)
		ruxnwddm_blank(a);
	return STATUS_SUCCESS;
}

static NTSTATUS commit_vidpn(const HANDLE context, const DXGKARG_COMMITVIDPN *const args)
{
	NTSTATUS status = ruxnwddm_note(L"FailCommitVidPn", ruxnwddm_commit_vidpn((RUXNWDDM_ADAPTER *)context, args));

	ruxnwddm_klog_event(" ddi CommitVidPn", 0, 0, 0, status);
	return status;
}

// Rotation and scaling stay identity, so a changed path needs nothing.
static NTSTATUS update_active_path(const HANDLE context,
				   const DXGKARG_UPDATEACTIVEVIDPNPRESENTPATH *const args)
{
	UNREFERENCED_PARAMETER(context);
	UNREFERENCED_PARAMETER(args);
	return STATUS_SUCCESS;
}

static NTSTATUS recommend_monitor_modes(const HANDLE context,
					const DXGKARG_RECOMMENDMONITORMODES *const args)
{
	NTSTATUS status = ruxnwddm_note(L"FailMonitorModes", ruxnwddm_recommend_monitor_modes((RUXNWDDM_ADAPTER *)context, args));

	ruxnwddm_klog_event(" ddi RecommendMonitorModes", 0, 0, 0, status);
	return status;
}

// The driver neither rotates, scales, clones nor converts colours.
static NTSTATUS query_vidpn_hw_capability(const HANDLE context, DXGKARG_QUERYVIDPNHWCAPABILITY *args)
{
	UNREFERENCED_PARAMETER(context);
	RtlZeroMemory(&args->VidPnHWCaps, sizeof(args->VidPnHWCaps));
	ruxnwddm_klog_event(" ddi QueryVidPnHWCapability source,target", args->SourceId, args->TargetId, 0, 0);
	return STATUS_SUCCESS;
}

static NTSTATUS release_post_display(PVOID context, D3DDDI_VIDEO_PRESENT_TARGET_ID target,
				     PDXGK_DISPLAY_INFORMATION info)
{
	return ruxnwddm_release_post_display(context, target, info);
}

static NTSTATUS system_display_enable(PVOID context, D3DDDI_VIDEO_PRESENT_TARGET_ID target,
				      PDXGKARG_SYSTEM_DISPLAY_ENABLE_FLAGS flags, UINT *width,
				      UINT *height, D3DDDIFORMAT *format)
{
	UNREFERENCED_PARAMETER(target);
	UNREFERENCED_PARAMETER(flags);
	return ruxnwddm_system_display_enable(context, width, height, format);
}

static void system_display_write(PVOID context, PVOID source, UINT width, UINT height,
				 UINT stride, UINT x, UINT y)
{
	ruxnwddm_system_display_write(context, source, width, height, stride, x, y);
}
