// SPDX-License-Identifier: GPL-2.0-only OR MIT
//
// Escapes: the private calls programs make with D3DKMTEscape. INFO reads
// the driver's counters and touches no register.
//
// PVG carries a surface control to the client of the kernel device the
// escape names (pvg_client.c); PVG_INFO reads the counters of the clients,
// the surfaces and the flips. The KOSM escapes are the Kosmodrom
// transport's (pvg_kosm_ctx.c).
//
// Escapes come at PASSIVE_LEVEL in the caller's process. Windows lets any
// process send them, so each one is checked for size and magic, and only
// administrators may list the live allocations, read the kernel log, or
// read more than the driver's version and the adapter's presence from INFO
// and PVG_INFO.

#include "pvg.h"

#define POOL_TAG_ESCAPE	'exur'	// PVG_INFO's room while it is filled

// From ntifs.h, which does not mix with the display headers.
NTKERNELAPI BOOLEAN SeTokenIsAdmin(PACCESS_TOKEN token);

static PACCESS_TOKEN effective_token(PSECURITY_SUBJECT_CONTEXT subject)
{
	return subject->ClientToken ? subject->ClientToken : subject->PrimaryToken;
}

// What any process may read: which driver this is. The rest, the display's
// addresses and sizes and the counters, is for administrators.
static void fill_info_basics(struct ruxnwddm_escape_info *info)
{
	RtlZeroMemory((UCHAR *)info + sizeof(info->header), sizeof(*info) - sizeof(info->header));
	info->driver_version = RUXNWDDM_DRIVER_VERSION;
	info->model = 2;
}

static void fill_info(RUXNWDDM_ADAPTER *a, struct ruxnwddm_escape_info *info)
{
	fill_info_basics(info);
	info->scanout = a->scanout.kind;
	info->post_status = (unsigned int)a->post_status;
	info->post_width = a->post.Width;
	info->post_height = a->post.Height;
	info->post_pitch = a->post.Pitch;
	info->post_format = (unsigned int)a->post.ColorFormat;
	info->post_address = (unsigned long long)a->post.PhysicAddress.QuadPart;
	info->width = a->scanout.width;
	info->height = a->scanout.height;
	info->pitch = a->scanout.pitch;
	info->efb_page = a->efb_page;
	info->efb_bytes = a->efb_bytes;
	info->efb_depth = a->efb_depth;
	info->efb_mode = a->efb_mode;
	info->interrupt_messages = a->interrupt_messages;
	info->source_visible = a->source_visible;
	info->commits = a->commits;
	info->power_state = (unsigned int)a->adapter_power;
	info->irqs = (unsigned long long)a->irqs;
	info->vsync_enabled = !!a->flip.vsync_enabled;
	info->devices = (unsigned long long)a->counts.devices;
	info->contexts = (unsigned long long)a->counts.contexts;
	info->processes = (unsigned long long)a->counts.processes;
	info->allocations = (unsigned long long)a->counts.allocations;
	info->allocations_freed = (unsigned long long)a->counts.allocations_freed;
	info->primaries = (unsigned long long)a->counts.primaries;
	info->submits = (unsigned long long)a->counts.submits;
	info->paging_submits = (unsigned long long)a->counts.paging_submits;
	info->paging_ops = (unsigned long long)a->counts.paging_ops;
	info->paging_skipped = (unsigned long long)a->counts.paging_skipped;
	info->fences_written = (unsigned long long)a->counts.fences_written;
	info->fences_lost = (unsigned long long)a->counts.fences_lost;
	info->kernel_presents = (unsigned long long)a->counts.presents;
	info->flips = a->flip.flips;
	info->vsyncs = a->flip.vsyncs;
	for (ULONG i = 0; i < RUXNWDDM_UMD_NOTES; i++) {
		info->umd_count[i] = (unsigned int)a->counts.umd_count[i];
		info->umd_value[i] = a->counts.umd_value[i];
		info->umd_process[i] = a->counts.umd_process[i];
	}
}

// Kept in memory, and the first of each in the registry, so a run can read
// it after the fact even if wddmtool cannot reach the adapter.
static void umd_note(RUXNWDDM_ADAPTER *a, const struct ruxnwddm_escape_note *note)
{
	static const PCWSTR names[RUXNWDDM_UMD_NOTES] = {
		L"UmdNote0", L"UmdOpenAdapter", L"UmdCreateDevice", L"UmdCreateResource",
		L"UmdPresent", L"UmdDraws", L"UmdFailed", L"UmdNote7",
	};
	ULONG what = note->what < RUXNWDDM_UMD_NOTES ? note->what : 0;
	ULONG process = (ULONG)(ULONG_PTR)PsGetCurrentProcessId();

	if (InterlockedIncrement(&a->counts.umd_count[what]) <= 4) {
		ruxnwddm_record_ulong(names[what], note->value);
		ruxnwddm_record_count(L"UmdNotes");
	}
	a->counts.umd_value[what] = note->value;
	// The process is the caller, whatever the note says.
	a->counts.umd_process[what] = process;
}

static void fill_pvg_info(RUXNWDDM_ADAPTER *a, struct ruxnwddm_escape_pvg_info *info)
{
	const RUXNWDDM_SURFACE_COUNTS *c = &a->pvg->counts;

	info->open_clients = pvg_open_clients(a->pvg);
	info->surfaces = (ULONG64)c->surfaces;
	info->surfaces_freed = (ULONG64)c->surfaces_freed;
	info->surfaces_kept = (ULONG64)c->surfaces_kept;
	info->surface_bytes = (ULONG64)c->surface_bytes;
	info->exports = (ULONG64)c->exports;
	info->imports = (ULONG64)c->imports;
	info->imports_refused = (ULONG64)c->imports_refused;
	info->import_releases = (ULONG64)c->import_releases;
	info->exported_now = (ULONG64)c->exported_now;
	info->holders_now = (ULONG64)c->holders_now;
	info->outlived_maker = (ULONG64)c->outlived_maker;
	info->flips_shown = a->flip.shown_count;
	info->standard_shows = a->flip.standard_shows;
	{
		KIRQL irql;

		KeAcquireSpinLock(&a->blt_dests.lock, &irql);
		info->mapping_count = a->blt_dests.mapping_count;
		RtlCopyMemory(info->mappings, a->blt_dests.mappings, sizeof(info->mappings));
		KeReleaseSpinLock(&a->blt_dests.lock, irql);
	}
	info->flips_copied = a->flip.copied_count;
	info->flip_failures = a->flip.failures;
	info->surface_allocations = (unsigned long long)a->counts.surface_allocations;
	info->surface_imports_failed = (unsigned long long)a->counts.surface_imports_failed;
	info->present_flips = (unsigned long long)a->counts.present_flips;
	info->present_blts = (unsigned long long)a->counts.present_blts;
	info->present_to_primary = (unsigned long long)a->counts.present_to_primary;
	info->shown_surface_pid = a->flip.shown_pid;
	info->first_vsync = a->flip.first_vsync;
	info->last_vsync = a->flip.last_vsync;
	info->first_swap = a->flip.first_swap;
	info->last_swap = a->flip.last_swap;
	info->qpc_frequency = a->flip.qpc_frequency;
	info->vsyncs = a->flip.vsyncs;
	info->flips = a->flip.flips;
	info->vsync_reports = a->flip.vsync_reports;
	{
		KIRQL irql;

		KeAcquireSpinLock(&a->flip.vsync_lock, &irql);
		info->vsync_parks = a->flip.vsync_parks;
		info->vsync_parked_100ns = a->flip.vsync_parked_100ns;
		if (a->flip.vsync_parked_since)
			info->vsync_parked_100ns += KeQueryInterruptTime() - a->flip.vsync_parked_since;
		KeReleaseSpinLock(&a->flip.vsync_lock, irql);
	}
	RtlCopyMemory(info->vsync_gaps, a->flip.vsync_gaps, sizeof(info->vsync_gaps));
	RtlCopyMemory(info->swap_times, a->flip.swap_times, sizeof(info->swap_times));
	info->swap_most_us = a->flip.swap_most_us;
	info->superseded = a->flip.superseded;
	info->high_res_vsync = a->flip.high_res_timer != NULL;
	info->power_downs = (unsigned long long)a->pvg->power_downs;
	info->power_ups = (unsigned long long)a->pvg->power_ups;
	info->flip_failures_before_power_up = a->flip.failures_before_power_up;
}

static BOOLEAN caller_is_admin(void)
{
	SECURITY_SUBJECT_CONTEXT subject;
	BOOLEAN admin;

	SeCaptureSubjectContext(&subject);
	admin = SeTokenIsAdmin(effective_token(&subject));
	SeReleaseSubjectContext(&subject);
	return admin;
}

NTSTATUS ruxnwddm_escape(RUXNWDDM_ADAPTER *a, const DXGKARG_ESCAPE *args)
{
	struct ruxnwddm_escape_header *header = args->pPrivateDriverData;
	UINT size = args->PrivateDriverDataSize;
	NTSTATUS status;

	if (!header || size < sizeof(*header) || header->magic != RUXNWDDM_ESCAPE_MAGIC ||
	    header->version != RUXNWDDM_ESCAPE_VERSION)
		return STATUS_INVALID_PARAMETER;

	switch (header->command) {
	case RUXNWDDM_ESCAPE_INFO:
		if (size < sizeof(struct ruxnwddm_escape_info))
			return STATUS_BUFFER_TOO_SMALL;
		if (caller_is_admin())
			fill_info(a, (struct ruxnwddm_escape_info *)header);
		else
			fill_info_basics((struct ruxnwddm_escape_info *)header);
		status = STATUS_SUCCESS;
		break;
	case RUXNWDDM_ESCAPE_UMD_NOTE:
		if (size < sizeof(struct ruxnwddm_escape_note))
			return STATUS_BUFFER_TOO_SMALL;
		umd_note(a, (const struct ruxnwddm_escape_note *)header);
		status = STATUS_SUCCESS;
		break;
	case RUXNWDDM_ESCAPE_PVG: {
		RUXNWDDM_DEVICE *dev = args->hDevice;

		if (!a->pvg)
			return STATUS_INVALID_PARAMETER;
		status = pvg_escape(a->pvg, dev ? (RUXNWDDM_CLIENT **)&dev->client : NULL, header,
				    size);
		break;
	}
	case RUXNWDDM_ESCAPE_ALLOCATIONS:
		if (size < sizeof(struct ruxnwddm_escape_allocations))
			return STATUS_BUFFER_TOO_SMALL;
		if (!caller_is_admin()) {
			status = STATUS_ACCESS_DENIED;
			break;
		}
		ruxnwddm_alloc_list_fill(a, (struct ruxnwddm_escape_allocations *)header);
		status = STATUS_SUCCESS;
		break;
	case RUXNWDDM_ESCAPE_LOG:
		if (size < sizeof(struct ruxnwddm_escape_log))
			return STATUS_BUFFER_TOO_SMALL;
		status = ruxnwddm_klog_line((struct ruxnwddm_escape_log *)header);
		break;
	case RUXNWDDM_ESCAPE_LOG_READ:
		if (size < sizeof(struct ruxnwddm_escape_log_read))
			return STATUS_BUFFER_TOO_SMALL;
		status = caller_is_admin() ? ruxnwddm_klog_read((struct ruxnwddm_escape_log_read *)header) :
					     STATUS_ACCESS_DENIED;
		break;
	case RUXNWDDM_ESCAPE_BLT_DEST:
		if (size < sizeof(struct ruxnwddm_escape_blt_dest))
			return STATUS_BUFFER_TOO_SMALL;
		status = ruxnwddm_blt_dest(a, (struct ruxnwddm_escape_blt_dest *)header);
		break;
	case RUXNWDDM_ESCAPE_MY_SURFACES:
		if (size < sizeof(struct ruxnwddm_escape_my_surfaces))
			return STATUS_BUFFER_TOO_SMALL;
		ruxnwddm_my_surfaces_fill(a, (struct ruxnwddm_escape_my_surfaces *)header);
		status = STATUS_SUCCESS;
		break;
	case RUXNWDDM_ESCAPE_PVG_INFO: {
		// As much as the caller has room for: fields are only ever added
		// at the end, and winemetal finds the adapter with this escape, so
		// a caller built against an older header must still be answered
		// (run rn19: one was not, and nothing drew).
		struct ruxnwddm_escape_pvg_info *info;
		ULONG room = min(size, (ULONG)sizeof(*info));

		if (!a->pvg)
			return STATUS_INVALID_PARAMETER;
		info = ExAllocatePool2(POOL_FLAG_NON_PAGED, sizeof(*info), POOL_TAG_ESCAPE);
		if (!info)
			return STATUS_INSUFFICIENT_RESOURCES;
		RtlCopyMemory(info, header, sizeof(*header));
		// Any process may ask, to find the adapter by the answer's header;
		// the counters and the processes behind them are for administrators.
		if (caller_is_admin())
			fill_pvg_info(a, info);
		RtlCopyMemory((UCHAR *)header + sizeof(*header), (UCHAR *)info + sizeof(*header),
			      room - sizeof(*header));
		ExFreePoolWithTag(info, POOL_TAG_ESCAPE);
		status = STATUS_SUCCESS;
		break;
	}
	case RUXNWDDM_ESCAPE_VIDEO:
		status = ruxnwddm_video_escape(a, args->hDevice, header, size);
		break;
	case RUXNWDDM_ESCAPE_KOSM_INFO:
	case RUXNWDDM_ESCAPE_KOSM_OPEN:
	case RUXNWDDM_ESCAPE_KOSM_REGION:
	case RUXNWDDM_ESCAPE_KOSM_REGION_FREE:
	case RUXNWDDM_ESCAPE_KOSM_WAIT:
	case RUXNWDDM_ESCAPE_KOSM_EVENT_BIND:
	case RUXNWDDM_ESCAPE_KOSM_CLOSE:
	case RUXNWDDM_ESCAPE_KOSM_DOORBELL:
		status = kosm_escape(a, args->hDevice, header, size);
		break;
	default:
		return STATUS_INVALID_PARAMETER;
	}
	header->status = (unsigned int)status;
	return STATUS_SUCCESS;
}
