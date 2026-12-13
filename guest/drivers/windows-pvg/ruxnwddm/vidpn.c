// SPDX-License-Identifier: GPL-2.0-only OR MIT
//
// The video present network for one source, one target and the host-advertised
// mode list: Windows proposes configurations; the driver says which are possible,
// fills in the mode sets it left open, and adopts the new preferred mode when
// the Mac viewer window resizes or changes refresh rate.
//
// The steps follow viogpudo's EnumVidPnCofuncModality and CommitVidPn in
// utmapp/viogpu-wddm (BSD-3-Clause, Copyright (C) 2019-2022 Red Hat, Inc.);
// the code is ours.

#include "ruxnwddm.h"

static BOOLEAN pivot_is_source(const DXGKARG_ENUMVIDPNCOFUNCMODALITY *args,
			       D3DDDI_VIDEO_PRESENT_SOURCE_ID source)
{
	return args->EnumPivotType == D3DKMDT_EPT_VIDPNSOURCE &&
	       args->EnumPivot.VidPnSourceId == source;
}

static BOOLEAN pivot_is_target(const DXGKARG_ENUMVIDPNCOFUNCMODALITY *args,
			       D3DDDI_VIDEO_PRESENT_TARGET_ID target)
{
	return args->EnumPivotType == D3DKMDT_EPT_VIDPNTARGET &&
	       args->EnumPivot.VidPnTargetId == target;
}

static ULONG snapshot_modes(RUXNWDDM_ADAPTER *a, RUXNWDDM_MODE out[RUXNWDDM_MAX_MODES + 1])
{
	KIRQL irql;
	ULONG count, i;

	KeAcquireSpinLock(&a->mode_lock, &irql);
	count = min(a->mode_count, (ULONG)RUXNWDDM_MAX_MODES);
	for (i = 0; i < count; i++)
		out[i] = a->modes[i];
	// Keep the connected timing available while Windows constructs the
	// replacement path. It can pin the old timing during enumeration.
	if (a->mode_set && count && !a->adopt_preferred) {
		for (i = 0; i < count; i++)
			if (RtlCompareMemory(&out[i], &a->active_mode, sizeof(out[i])) == sizeof(out[i]))
				break;
		if (i == count)
			out[count++] = a->active_mode;
	}
	KeReleaseSpinLock(&a->mode_lock, irql);
	if (!count) {
		out[0].width = a->scanout.width;
		out[0].height = a->scanout.height;
		out[0].refresh_hz = RUXNWDDM_REFRESH_HZ;
		count = 1;
	}
	return count;
}

void ruxnwddm_modes_update(RUXNWDDM_ADAPTER *a, const RUXNWDDM_MODE *modes, ULONG count)
{
	KIRQL irql;
	ULONG n, i;
	BOOLEAN changed, preferred_changed;

	if (!count)
		return;
	n = min(count, (ULONG)RUXNWDDM_MAX_MODES);
	KeAcquireSpinLock(&a->mode_lock, &irql);
	preferred_changed = !a->mode_count || RtlCompareMemory(a->modes, modes, sizeof(*modes)) != sizeof(*modes);
	for (i = 0; i < n; i++)
		a->modes[i] = modes[i];
	a->mode_count = n;
	changed = !a->mode_set ||
		  modes[0].width != a->active_mode.width ||
		  modes[0].height != a->active_mode.height ||
		  modes[0].refresh_hz != a->active_mode.refresh_hz;
	if (changed || preferred_changed) {
		InterlockedExchange(&a->adopt_preferred, changed && !a->mode_set);
		InterlockedExchange(&a->modes_dirty, 1);
	}
	KeReleaseSpinLock(&a->mode_lock, irql);
}

// The timings must be named, as the driver reports a vertical blank (the
// graphics kernel refuses an unspecified frequency with
// STATUS_GRAPHICS_INVALID_FREQUENCY, run rm5). The device has no timings of
// its own: no blanking.
static void fill_signal(D3DKMDT_VIDEO_SIGNAL_INFO *signal, const RUXNWDDM_MODE *m)
{
	ULONG w = m->width, h = m->height, hz = m->refresh_hz;

	signal->VideoStandard = D3DKMDT_VSS_OTHER;
	signal->TotalSize.cx = w;
	signal->TotalSize.cy = h;
	signal->ActiveSize = signal->TotalSize;
	signal->ScanLineOrdering = D3DDDI_VSSLO_PROGRESSIVE;
	signal->VSyncFreq.Numerator = hz;
	signal->VSyncFreq.Denominator = 1;
	signal->HSyncFreq.Numerator = hz * h;
	signal->HSyncFreq.Denominator = 1;
	signal->PixelRate = (SIZE_T)hz * (SIZE_T)w * (SIZE_T)h;
}

static ULONG signal_refresh_hz(const D3DKMDT_VIDEO_SIGNAL_INFO *signal)
{
	if (!signal->VSyncFreq.Denominator ||
	    signal->VSyncFreq.Numerator == D3DKMDT_FREQUENCY_NOTSPECIFIED)
		return 0;
	return (signal->VSyncFreq.Numerator + signal->VSyncFreq.Denominator / 2) /
	       signal->VSyncFreq.Denominator;
}

static NTSTATUS pinned_source_size(const RUXNWDDM_ADAPTER *a, const DXGK_VIDPN_INTERFACE *vidpn_if,
				   D3DKMDT_HVIDPN vidpn,
				   BOOLEAN *has, ULONG *width, ULONG *height)
{
	const DXGK_VIDPNSOURCEMODESET_INTERFACE *set_if;
	const D3DKMDT_VIDPN_SOURCE_MODE *pinned = NULL;
	D3DKMDT_HVIDPNSOURCEMODESET set;
	NTSTATUS status;

	*has = FALSE;
	*width = 0;
	*height = 0;
	status = vidpn_if->pfnAcquireSourceModeSet(vidpn, RUXNWDDM_SOURCE_ID, &set, &set_if);
	if (status == STATUS_GRAPHICS_SOURCE_NOT_IN_TOPOLOGY ||
	    status == STATUS_GRAPHICS_INVALID_VIDEO_PRESENT_SOURCE)
		return STATUS_SUCCESS;
	if (!NT_SUCCESS(status))
		return status;
	status = set_if->pfnAcquirePinnedModeInfo(set, &pinned);
	if (NT_SUCCESS(status) && pinned) {
		if (pinned->Type == D3DKMDT_RMT_GRAPHICS) {
			*has = TRUE;
			*width = pinned->Format.Graphics.PrimSurfSize.cx;
			*height = pinned->Format.Graphics.PrimSurfSize.cy;
			if (pinned->Format.Graphics.PixelFormat == D3DDDIFMT_A16B16G16R16F &&
			    !kosm_fp16_mode(a, *width, *height))
				status = STATUS_GRAPHICS_INVALID_VIDEO_PRESENT_SOURCE_MODE;
		} else {
			status = STATUS_GRAPHICS_INVALID_VIDEO_PRESENT_SOURCE_MODE;
		}
		set_if->pfnReleaseModeInfo(set, pinned);
	} else if (status == STATUS_GRAPHICS_MODE_NOT_PINNED) {
		status = STATUS_SUCCESS;
	}
	vidpn_if->pfnReleaseSourceModeSet(vidpn, set);
	return status;
}

static NTSTATUS pinned_target_mode(const DXGK_VIDPN_INTERFACE *vidpn_if, D3DKMDT_HVIDPN vidpn,
				   BOOLEAN *has, ULONG *width, ULONG *height, ULONG *hz)
{
	const DXGK_VIDPNTARGETMODESET_INTERFACE *set_if;
	const D3DKMDT_VIDPN_TARGET_MODE *pinned = NULL;
	D3DKMDT_HVIDPNTARGETMODESET set;
	NTSTATUS status;

	*has = FALSE;
	*width = 0;
	*height = 0;
	*hz = 0;
	status = vidpn_if->pfnAcquireTargetModeSet(vidpn, RUXNWDDM_TARGET_ID, &set, &set_if);
	if (status == STATUS_GRAPHICS_TARGET_NOT_IN_TOPOLOGY ||
	    status == STATUS_GRAPHICS_INVALID_VIDEO_PRESENT_TARGET)
		return STATUS_SUCCESS;
	if (!NT_SUCCESS(status))
		return status;
	status = set_if->pfnAcquirePinnedModeInfo(set, &pinned);
	if (NT_SUCCESS(status) && pinned) {
		*has = TRUE;
		*width = pinned->VideoSignalInfo.ActiveSize.cx;
		*height = pinned->VideoSignalInfo.ActiveSize.cy;
		*hz = signal_refresh_hz(&pinned->VideoSignalInfo);
		set_if->pfnReleaseModeInfo(set, pinned);
	} else if (status == STATUS_GRAPHICS_MODE_NOT_PINNED) {
		status = STATUS_SUCCESS;
	}
	vidpn_if->pfnReleaseTargetModeSet(vidpn, set);
	return status;
}

static BOOLEAN mode_matches_entry(const RUXNWDDM_MODE *m,
				  BOOLEAN has_src, ULONG sw, ULONG sh,
				  BOOLEAN has_tgt, ULONG tw, ULONG th, ULONG thz)
{
	if (has_src && (m->width != sw || m->height != sh))
		return FALSE;
	if (has_tgt) {
		if (m->width != tw || m->height != th)
			return FALSE;
		if (thz && m->refresh_hz != thz)
			return FALSE;
	}
	return TRUE;
}

static NTSTATUS add_source_mode_fmt(const DXGK_VIDPNSOURCEMODESET_INTERFACE *set_if,
				    D3DKMDT_HVIDPNSOURCEMODESET set, ULONG width, ULONG height,
				    D3DDDIFORMAT format, ULONG bpp, D3DKMDT_COLOR_BASIS basis)
{
	D3DKMDT_VIDPN_SOURCE_MODE *mode;
	NTSTATUS status;

	status = set_if->pfnCreateNewModeInfo(set, &mode);
	if (!NT_SUCCESS(status))
		return status;
	mode->Type = D3DKMDT_RMT_GRAPHICS;
	mode->Format.Graphics.PrimSurfSize.cx = width;
	mode->Format.Graphics.PrimSurfSize.cy = height;
	mode->Format.Graphics.VisibleRegionSize = mode->Format.Graphics.PrimSurfSize;
	mode->Format.Graphics.Stride = width * bpp;
	mode->Format.Graphics.PixelFormat = format;
	mode->Format.Graphics.ColorBasis = basis;
	mode->Format.Graphics.PixelValueAccessMode = D3DKMDT_PVAM_DIRECT;
	status = set_if->pfnAddMode(set, mode);
	if (!NT_SUCCESS(status)) {
		set_if->pfnReleaseModeInfo(set, mode);
		if (status == STATUS_GRAPHICS_MODE_ALREADY_IN_MODESET)
			status = STATUS_SUCCESS;
	}
	return status;
}

static NTSTATUS add_source_mode(const RUXNWDDM_ADAPTER *a,
				const DXGK_VIDPNSOURCEMODESET_INTERFACE *set_if,
				D3DKMDT_HVIDPNSOURCEMODESET set, ULONG width, ULONG height)
{
	NTSTATUS status;

	status = add_source_mode_fmt(set_if, set, width, height, D3DDDIFMT_A8R8G8B8,
				     RUXNWDDM_BYTES_PER_PIXEL, D3DKMDT_CB_SCRGB);
	if (NT_SUCCESS(status))
		status = add_source_mode_fmt(set_if, set, width, height, D3DDDIFMT_A8B8G8R8,
					     RUXNWDDM_BYTES_PER_PIXEL, D3DKMDT_CB_SCRGB);
	if (NT_SUCCESS(status) && kosm_hdr10_scanout(a))
		status = add_source_mode_fmt(set_if, set, width, height, D3DDDIFMT_A2B10G10R10,
					     RUXNWDDM_BYTES_PER_PIXEL, D3DKMDT_CB_SCRGB);
	if (NT_SUCCESS(status) && kosm_fp16_mode(a, width, height))
		status = add_source_mode_fmt(set_if, set, width, height, D3DDDIFMT_A16B16G16R16F,
					     8, D3DKMDT_CB_SCRGB);
	return status;
}

static NTSTATUS add_target_mode(RUXNWDDM_ADAPTER *a, const DXGK_VIDPNTARGETMODESET_INTERFACE *set_if,
				D3DKMDT_HVIDPNTARGETMODESET set, const RUXNWDDM_MODE *m,
				BOOLEAN preferred)
{
	D3DKMDT_VIDPN_TARGET_MODE *mode;
	NTSTATUS status;

	status = set_if->pfnCreateNewModeInfo(set, &mode);
	if (!NT_SUCCESS(status))
		return status;
	fill_signal(&mode->VideoSignalInfo, m);
	mode->Preference = preferred ? D3DKMDT_MP_PREFERRED : D3DKMDT_MP_NOTPREFERRED;
	mode->WireFormatAndPreference.Rgb = kosm_hdr10_scanout(a) ? 0x06 : 0x02;	// 8 bpc RGB, and 10 with HDR10
	status = set_if->pfnAddMode(set, mode);
	if (!NT_SUCCESS(status)) {
		set_if->pfnReleaseModeInfo(set, mode);
		if (status == STATUS_GRAPHICS_MODE_ALREADY_IN_MODESET)
			status = STATUS_SUCCESS;
	}
	return status;
}

// A configuration is possible if it uses only our source and target and any
// pinned modes exist in our current list (or match modes[0] while adopting a
// host resize/refresh change).
NTSTATUS ruxnwddm_is_supported_vidpn(RUXNWDDM_ADAPTER *a, DXGKARG_ISSUPPORTEDVIDPN *args)
{
	const DXGK_VIDPN_INTERFACE *vidpn_if;
	const DXGK_VIDPNTOPOLOGY_INTERFACE *topology_if;
	D3DKMDT_HVIDPNTOPOLOGY topology;
	SIZE_T paths = 0;
	NTSTATUS status;

	args->IsVidPnSupported = FALSE;
	if (!args->hDesiredVidPn) {
		args->IsVidPnSupported = TRUE;
		return STATUS_SUCCESS;
	}
	status = a->dxgk.DxgkCbQueryVidPnInterface(args->hDesiredVidPn, DXGK_VIDPN_INTERFACE_VERSION_V1,
						   &vidpn_if);
	if (NT_SUCCESS(status))
		status = vidpn_if->pfnGetTopology(args->hDesiredVidPn, &topology, &topology_if);
	if (NT_SUCCESS(status))
		status = topology_if->pfnGetNumPaths(topology, &paths);
	if (!NT_SUCCESS(status))
		return status;
	if (paths == 0) {
		args->IsVidPnSupported = TRUE;
		return STATUS_SUCCESS;
	}
	if (paths == 1) {
		const D3DKMDT_VIDPN_PRESENT_PATH *path;
		BOOLEAN ours, has_src = FALSE, has_tgt = FALSE;
		ULONG sw = 0, sh = 0, tw = 0, th = 0, thz = 0;
		RUXNWDDM_MODE modes[RUXNWDDM_MAX_MODES + 1];
		ULONG count, limit, i;

		status = topology_if->pfnAcquireFirstPathInfo(topology, &path);
		if (!NT_SUCCESS(status))
			return status;
		ours = path->VidPnSourceId == RUXNWDDM_SOURCE_ID &&
		       path->VidPnTargetId == RUXNWDDM_TARGET_ID;
		topology_if->pfnReleasePathInfo(topology, path);
		if (!ours)
			return STATUS_SUCCESS;

		status = pinned_source_size(a, vidpn_if, args->hDesiredVidPn, &has_src, &sw, &sh);
		if (status == STATUS_GRAPHICS_INVALID_VIDEO_PRESENT_SOURCE_MODE)
			return STATUS_SUCCESS;
		if (!NT_SUCCESS(status))
			return status;
		status = pinned_target_mode(vidpn_if, args->hDesiredVidPn, &has_tgt, &tw, &th, &thz);
		if (!NT_SUCCESS(status))
			return status;
		if (!has_src && !has_tgt) {
			args->IsVidPnSupported = TRUE;
			return STATUS_SUCCESS;
		}
		if (has_src && has_tgt && (sw != tw || sh != th))
			return STATUS_SUCCESS;

		count = snapshot_modes(a, modes);
		limit = InterlockedCompareExchange(&a->adopt_preferred, 0, 0) ? 1 : count;
		for (i = 0; i < limit; i++) {
			if (mode_matches_entry(&modes[i], has_src, sw, sh, has_tgt, tw, th, thz)) {
				args->IsVidPnSupported = TRUE;
				return STATUS_SUCCESS;
			}
		}
	}
	return STATUS_SUCCESS;
}

// Fills the source's mode set if it is not the pivot and has no pinned mode.
static NTSTATUS cofunc_source(RUXNWDDM_ADAPTER *a, const DXGKARG_ENUMVIDPNCOFUNCMODALITY *args,
			      const DXGK_VIDPN_INTERFACE *vidpn_if,
			      D3DDDI_VIDEO_PRESENT_SOURCE_ID source)
{
	const DXGK_VIDPNSOURCEMODESET_INTERFACE *set_if;
	const D3DKMDT_VIDPN_SOURCE_MODE *pinned = NULL;
	D3DKMDT_HVIDPNSOURCEMODESET set;
	BOOLEAN has_tgt = FALSE, adopt;
	ULONG tw = 0, th = 0, thz = 0;
	RUXNWDDM_MODE modes[RUXNWDDM_MAX_MODES + 1];
	ULONG count, limit, i, j;
	NTSTATUS status;

	if (pivot_is_source(args, source))
		return STATUS_SUCCESS;
	status = vidpn_if->pfnAcquireSourceModeSet(args->hConstrainingVidPn, source, &set, &set_if);
	if (!NT_SUCCESS(status))
		return status;
	status = set_if->pfnAcquirePinnedModeInfo(set, &pinned);
	if (NT_SUCCESS(status) && pinned) {
		set_if->pfnReleaseModeInfo(set, pinned);
		return vidpn_if->pfnReleaseSourceModeSet(args->hConstrainingVidPn, set);
	}
	vidpn_if->pfnReleaseSourceModeSet(args->hConstrainingVidPn, set);
	if (!NT_SUCCESS(status) && status != STATUS_GRAPHICS_MODE_NOT_PINNED)
		return status;

	status = pinned_target_mode(vidpn_if, args->hConstrainingVidPn, &has_tgt, &tw, &th, &thz);
	if (!NT_SUCCESS(status))
		return status;

	status = vidpn_if->pfnCreateNewSourceModeSet(args->hConstrainingVidPn, source, &set, &set_if);
	if (!NT_SUCCESS(status))
		return status;

	if (has_tgt) {
		status = add_source_mode(a, set_if, set, tw, th);
	} else {
		count = snapshot_modes(a, modes);
		adopt = InterlockedCompareExchange(&a->adopt_preferred, 0, 0) != 0;
		limit = adopt ? 1 : count;
		status = STATUS_SUCCESS;
		for (i = 0; i < limit && NT_SUCCESS(status); i++) {
			BOOLEAN seen = FALSE;

			for (j = 0; j < i; j++) {
				if (modes[j].width == modes[i].width &&
				    modes[j].height == modes[i].height) {
					seen = TRUE;
					break;
				}
			}
			if (!seen)
				status = add_source_mode(a, set_if, set, modes[i].width, modes[i].height);
		}
	}
	if (NT_SUCCESS(status))
		status = vidpn_if->pfnAssignSourceModeSet(args->hConstrainingVidPn, source, set);
	if (!NT_SUCCESS(status))
		vidpn_if->pfnReleaseSourceModeSet(args->hConstrainingVidPn, set);
	return status;
}

// Add the host timings while the target remains connected.
static void update_monitor_modes(RUXNWDDM_ADAPTER *a)
{
	const DXGK_MONITOR_INTERFACE *monitor;
	DXGKARG_RECOMMENDMONITORMODES args = { 0 };
	HANDLE device = a->dxgk.DeviceHandle;
	NTSTATUS status;

	status = a->dxgk.DxgkCbQueryMonitorInterface(device, DXGK_MONITOR_INTERFACE_VERSION_V1, &monitor);
	if (!NT_SUCCESS(status) || monitor->Version != DXGK_MONITOR_INTERFACE_VERSION_V1)
		return;
	args.VideoPresentTargetId = RUXNWDDM_TARGET_ID;
	status = monitor->pfnAcquireMonitorSourceModeSet(device, args.VideoPresentTargetId,
			&args.hMonitorSourceModeSet, &args.pMonitorSourceModeSetInterface);
	if (NT_SUCCESS(status)) {
		ruxnwddm_recommend_monitor_modes(a, &args);
		monitor->pfnReleaseMonitorSourceModeSet(device, args.hMonitorSourceModeSet);
	}
}

static NTSTATUS cofunc_target(RUXNWDDM_ADAPTER *a, const DXGKARG_ENUMVIDPNCOFUNCMODALITY *args,
			      const DXGK_VIDPN_INTERFACE *vidpn_if,
			      D3DDDI_VIDEO_PRESENT_TARGET_ID target)
{
	const DXGK_VIDPNTARGETMODESET_INTERFACE *set_if;
	const D3DKMDT_VIDPN_TARGET_MODE *pinned = NULL;
	D3DKMDT_HVIDPNTARGETMODESET set;
	BOOLEAN has_src = FALSE, adopt, added = FALSE;
	ULONG sw = 0, sh = 0;
	RUXNWDDM_MODE modes[RUXNWDDM_MAX_MODES + 1];
	ULONG count, limit, i;
	NTSTATUS status;

	if (InterlockedExchange(&a->flip.monitor_pending, 0))
		update_monitor_modes(a);
	if (pivot_is_target(args, target))
		return STATUS_SUCCESS;
	status = vidpn_if->pfnAcquireTargetModeSet(args->hConstrainingVidPn, target, &set, &set_if);
	if (!NT_SUCCESS(status))
		return status;
	status = set_if->pfnAcquirePinnedModeInfo(set, &pinned);
	if (NT_SUCCESS(status) && pinned) {
		set_if->pfnReleaseModeInfo(set, pinned);
		return vidpn_if->pfnReleaseTargetModeSet(args->hConstrainingVidPn, set);
	}
	vidpn_if->pfnReleaseTargetModeSet(args->hConstrainingVidPn, set);
	if (!NT_SUCCESS(status) && status != STATUS_GRAPHICS_MODE_NOT_PINNED)
		return status;

	status = pinned_source_size(a, vidpn_if, args->hConstrainingVidPn, &has_src, &sw, &sh);
	if (status == STATUS_GRAPHICS_INVALID_VIDEO_PRESENT_SOURCE_MODE)
		return status;
	if (!NT_SUCCESS(status))
		return status;

	status = vidpn_if->pfnCreateNewTargetModeSet(args->hConstrainingVidPn, target, &set, &set_if);
	if (!NT_SUCCESS(status))
		return status;

	count = snapshot_modes(a, modes);
	adopt = InterlockedCompareExchange(&a->adopt_preferred, 0, 0) != 0;
	limit = adopt ? 1 : count;
	status = STATUS_SUCCESS;
	for (i = 0; i < limit && NT_SUCCESS(status); i++) {
		if (has_src && (modes[i].width != sw || modes[i].height != sh))
			continue;
		status = add_target_mode(a, set_if, set, &modes[i], !added);
		added = TRUE;
	}
	if (NT_SUCCESS(status) && !added)
		status = add_target_mode(a, set_if, set, &modes[0], TRUE);
	if (NT_SUCCESS(status))
		status = vidpn_if->pfnAssignTargetModeSet(args->hConstrainingVidPn, target, set);
	if (!NT_SUCCESS(status))
		vidpn_if->pfnReleaseTargetModeSet(args->hConstrainingVidPn, set);
	return status;
}

// The path's scaling and rotation, where Windows left them open: identity
// only, since the display shows a surface as it is.
static NTSTATUS cofunc_path(const DXGKARG_ENUMVIDPNCOFUNCMODALITY *args,
			    const DXGK_VIDPNTOPOLOGY_INTERFACE *topology_if,
			    D3DKMDT_HVIDPNTOPOLOGY topology, const D3DKMDT_VIDPN_PRESENT_PATH *path)
{
	D3DKMDT_VIDPN_PRESENT_PATH local = *path;
	BOOLEAN changed = FALSE;
	BOOLEAN pivot_path = args->EnumPivot.VidPnSourceId == path->VidPnSourceId &&
			     args->EnumPivot.VidPnTargetId == path->VidPnTargetId;

	if (!(args->EnumPivotType == D3DKMDT_EPT_SCALING && pivot_path) &&
	    path->ContentTransformation.Scaling == D3DKMDT_VPPS_UNPINNED) {
		RtlZeroMemory(&local.ContentTransformation.ScalingSupport,
			      sizeof(local.ContentTransformation.ScalingSupport));
		local.ContentTransformation.ScalingSupport.Identity = 1;
		changed = TRUE;
	}
	if (!(args->EnumPivotType == D3DKMDT_EPT_ROTATION && pivot_path) &&
	    path->ContentTransformation.Rotation == D3DKMDT_VPPR_UNPINNED) {
		RtlZeroMemory(&local.ContentTransformation.RotationSupport,
			      sizeof(local.ContentTransformation.RotationSupport));
		local.ContentTransformation.RotationSupport.Identity = 1;
		// From the path-independent rotation interface on (WDDM 2.2),
		// a path must also say it takes no offset; without
		// it the graphics kernel stops the system inside
		// UpdatePathSupportInfo (bugcheck 0x113, argument 0x1C, runs rm7
		// and rm8, found on the crash dump's stack). viogpu3d sets it too.
		local.ContentTransformation.RotationSupport.Offset0 = 1;
		changed = TRUE;
	}
	if (!changed)
		return STATUS_SUCCESS;
	return topology_if->pfnUpdatePathSupportInfo(topology, &local);
}

NTSTATUS ruxnwddm_enum_cofunc_modality(RUXNWDDM_ADAPTER *a,
				       const DXGKARG_ENUMVIDPNCOFUNCMODALITY *args)
{
	const DXGK_VIDPN_INTERFACE *vidpn_if;
	const DXGK_VIDPNTOPOLOGY_INTERFACE *topology_if;
	const D3DKMDT_VIDPN_PRESENT_PATH *path, *next;
	D3DKMDT_HVIDPNTOPOLOGY topology;
	NTSTATUS status;

	status = a->dxgk.DxgkCbQueryVidPnInterface(args->hConstrainingVidPn,
						   DXGK_VIDPN_INTERFACE_VERSION_V1, &vidpn_if);
	if (NT_SUCCESS(status))
		status = vidpn_if->pfnGetTopology(args->hConstrainingVidPn, &topology, &topology_if);
	if (NT_SUCCESS(status))
		status = topology_if->pfnAcquireFirstPathInfo(topology, &path);
	if (status == STATUS_GRAPHICS_DATASET_IS_EMPTY)
		return STATUS_SUCCESS;
	if (!NT_SUCCESS(status))
		return status;

	while (path) {
		status = cofunc_source(a, args, vidpn_if, path->VidPnSourceId);
		if (NT_SUCCESS(status))
			status = cofunc_target(a, args, vidpn_if, path->VidPnTargetId);
		if (NT_SUCCESS(status))
			status = cofunc_path(args, topology_if, topology, path);
		if (!NT_SUCCESS(status)) {
			topology_if->pfnReleasePathInfo(topology, path);
			return status;
		}
		status = topology_if->pfnAcquireNextPathInfo(topology, path, &next);
		topology_if->pfnReleasePathInfo(topology, path);
		if (status == STATUS_GRAPHICS_NO_MORE_ELEMENTS_IN_DATASET)
			return STATUS_SUCCESS;
		if (!NT_SUCCESS(status))
			return status;
		path = next;
	}
	return STATUS_SUCCESS;
}

// Commits our source and target mode (or blanks when the path is turned off).
NTSTATUS ruxnwddm_commit_vidpn(RUXNWDDM_ADAPTER *a, const DXGKARG_COMMITVIDPN *args)
{
	const DXGK_VIDPN_INTERFACE *vidpn_if;
	BOOLEAN has_src = FALSE, has_tgt = FALSE;
	ULONG sw = 0, sh = 0, tw = 0, th = 0, thz = 0;
	RUXNWDDM_MODE modes[RUXNWDDM_MAX_MODES + 1], chosen;
	BOOLEAN requested_change;
	ULONG count, i;
	KIRQL irql;
	LONG prev_hz;
	NTSTATUS status;

	if (args->AffectedVidPnSourceId != RUXNWDDM_SOURCE_ID &&
	    args->AffectedVidPnSourceId != D3DDDI_ID_ALL)
		return STATUS_SUCCESS;

	status = a->dxgk.DxgkCbQueryVidPnInterface(args->hFunctionalVidPn,
						   DXGK_VIDPN_INTERFACE_VERSION_V1, &vidpn_if);
	if (!NT_SUCCESS(status))
		return status;

	status = pinned_source_size(a, vidpn_if, args->hFunctionalVidPn, &has_src, &sw, &sh);
	if (!NT_SUCCESS(status))
		goto done;
	if (!has_src) {
		KeAcquireSpinLock(&a->mode_lock, &irql);
		a->mode_set = FALSE;
		KeReleaseSpinLock(&a->mode_lock, irql);
		if (!a->flip.shown_count)
			ruxnwddm_blank(a);
		return STATUS_SUCCESS;
	}

	status = pinned_target_mode(vidpn_if, args->hFunctionalVidPn, &has_tgt, &tw, &th, &thz);
	if (!NT_SUCCESS(status))
		goto done;

	count = snapshot_modes(a, modes);
	status = STATUS_GRAPHICS_INVALID_VIDEO_PRESENT_SOURCE_MODE;
	RtlZeroMemory(&chosen, sizeof(chosen));
	for (i = 0; i < count; i++) {
		if (mode_matches_entry(&modes[i], TRUE, sw, sh, has_tgt, tw, th, thz)) {
			chosen = modes[i];
			status = STATUS_SUCCESS;
			break;
		}
	}
	if (!NT_SUCCESS(status))
		goto done;

	KeAcquireSpinLock(&a->mode_lock, &irql);
	requested_change = a->mode_count &&
		RtlCompareMemory(&chosen, a->modes, sizeof(chosen)) == sizeof(chosen) &&
		(!a->mode_set || RtlCompareMemory(&chosen, &a->active_mode, sizeof(chosen)) != sizeof(chosen));
	a->active_mode = chosen;
	a->mode_set = TRUE;
	if (RtlCompareMemory(&chosen, a->modes, sizeof(chosen)) == sizeof(chosen))
		InterlockedExchange(&a->adopt_preferred, 0);
	KeReleaseSpinLock(&a->mode_lock, irql);
	if (requested_change)
		ruxnwddm_flip_arm_resize(a);
	prev_hz = InterlockedExchange(&a->active_refresh_hz, (LONG)chosen.refresh_hz);
	if (prev_hz != (LONG)chosen.refresh_hz)
		ruxnwddm_flip_rate_changed(a);

	a->commits++;
	ruxnwddm_record_ulong(L"Commits", a->commits);
	ruxnwddm_record_ulong(L"ModeSet", a->mode_set);
	ruxnwddm_record_ulong(L"ActiveWidth", chosen.width);
	ruxnwddm_record_ulong(L"ActiveHeight", chosen.height);
	ruxnwddm_record_ulong(L"ActiveRefreshHz", chosen.refresh_hz);
	return STATUS_SUCCESS;

done:
	ruxnwddm_record_ulong(L"CommitRefused", (ULONG)status);
	return status;
}

// The monitor's modes, matching the host-offered list with modes[0] preferred.
NTSTATUS ruxnwddm_recommend_monitor_modes(RUXNWDDM_ADAPTER *a,
					  const DXGKARG_RECOMMENDMONITORMODES *args)
{
	const DXGK_MONITORSOURCEMODESET_INTERFACE *set_if = args->pMonitorSourceModeSetInterface;
	RUXNWDDM_MODE modes[RUXNWDDM_MAX_MODES + 1];
	ULONG count = snapshot_modes(a, modes), i;

	for (i = 0; i < count; i++) {
		D3DKMDT_MONITOR_SOURCE_MODE *mode;
		NTSTATUS status;

		status = set_if->pfnCreateNewModeInfo(args->hMonitorSourceModeSet, &mode);
		if (!NT_SUCCESS(status))
			return status;
		fill_signal(&mode->VideoSignalInfo, &modes[i]);
		mode->Origin = D3DKMDT_MCO_DRIVER;
		mode->Preference = i == 0 ? D3DKMDT_MP_PREFERRED : D3DKMDT_MP_NOTPREFERRED;
		mode->ColorBasis = D3DKMDT_CB_SRGB;
		if (kosm_hdr10_scanout(a)) {
			mode->ColorCoeffDynamicRanges.FirstChannel = 10;
			mode->ColorCoeffDynamicRanges.SecondChannel = 10;
			mode->ColorCoeffDynamicRanges.ThirdChannel = 10;
			mode->ColorCoeffDynamicRanges.FourthChannel = 0;
		} else {
			mode->ColorCoeffDynamicRanges.FirstChannel = 8;
			mode->ColorCoeffDynamicRanges.SecondChannel = 8;
			mode->ColorCoeffDynamicRanges.ThirdChannel = 8;
			mode->ColorCoeffDynamicRanges.FourthChannel = 0;
		}
		status = set_if->pfnAddMode(args->hMonitorSourceModeSet, mode);
		if (!NT_SUCCESS(status)) {
			set_if->pfnReleaseModeInfo(args->hMonitorSourceModeSet, mode);
			if (status != STATUS_GRAPHICS_MODE_ALREADY_IN_MODESET)
				return status;
		}
	}
	return STATUS_SUCCESS;
}
