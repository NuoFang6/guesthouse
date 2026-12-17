// SPDX-License-Identifier: GPL-2.0
//
// wddmtool: talks to ruxnwddm through the graphics kernel's escapes.
//
//   wddmtool adapters   lists every WDDM adapter with its PCI ids and
//                       number of sources, so a run can see which driver
//                       owns which display
//   wddmtool info       prints ruxnwddm's counters (no device access)
//   wddmtool pvg        prints the counters of the clients, the surfaces
//                       and the flips (no device access)
//   wddmtool allocs     lists the live allocations, made and opened, with the
//                       process of each and whether it still runs;
//                       administrators only
//   wddmtool klog FILE  writes the lines that processes which cannot write a
//                       log sent to the driver (Parameters\SandboxLog 1);
//                       administrators only
//   wddmtool klogfollow FILE  the same, and goes on adding what comes, five
//                       times a second, each write through to the disk, so
//                       that a guest ended at once (a GPU fault) keeps it
//
// Built without a C runtime: its own entry point, kernel32
// and gdi32 only. Exit status 0 when all went well, 1 when not, 2 for a
// usage error.

#include <windows.h>

typedef LONG NTSTATUS;
#include <d3dkmthk.h>

#include "ruxnwddm_escape.h"

#define MOST_ADAPTERS	16

static char out_buf[1024];
static unsigned int out_len;

static void flush(void)
{
	DWORD written;

	if (out_len)
		WriteFile(GetStdHandle(STD_OUTPUT_HANDLE), out_buf, out_len, &written, NULL);
	out_len = 0;
}

static void put_char(char c)
{
	if (out_len == sizeof(out_buf))
		flush();
	out_buf[out_len++] = c;
}

static void put_str(const char *s)
{
	while (*s)
		put_char(*s++);
}

static void put_dec(ULONG64 value)
{
	char digits[20];
	int n = 0;

	do {
		digits[n++] = (char)('0' + value % 10);
		value /= 10;
	} while (value);
	while (n)
		put_char(digits[--n]);
}

static void put_hex(ULONG64 value, int digits)
{
	static const char hex[] = "0123456789abcdef";
	int shift;

	put_str("0x");
	for (shift = (digits - 1) * 4; shift >= 0; shift -= 4)
		put_char(hex[(value >> shift) & 0xf]);
}

static void put_line(const char *name, ULONG64 value)
{
	put_str(name);
	put_char(' ');
	put_dec(value);
	put_str("\r\n");
}

static void put_line_hex(const char *name, ULONG64 value)
{
	put_str(name);
	put_char(' ');
	put_hex(value, value >> 32 ? 16 : 8);
	put_str("\r\n");
}

static void *zero(void *p, SIZE_T n)
{
	volatile UCHAR *b = p;

	while (n--)
		*b++ = 0;
	return p;
}

// The vendor and device ids of an adapter, or FALSE if Windows will not say.
static BOOL adapter_ids(D3DKMT_HANDLE adapter, UINT *vendor, UINT *device)
{
	D3DKMT_QUERY_DEVICE_IDS ids;
	D3DKMT_QUERYADAPTERINFO query;

	zero(&ids, sizeof(ids));
	zero(&query, sizeof(query));
	query.hAdapter = adapter;
	query.Type = KMTQAITYPE_PHYSICALADAPTERDEVICEIDS;
	query.pPrivateDriverData = &ids;
	query.PrivateDriverDataSize = sizeof(ids);
	if (D3DKMTQueryAdapterInfo(&query) < 0)
		return FALSE;
	*vendor = ids.DeviceIds.VendorID;
	*device = ids.DeviceIds.DeviceID;
	return TRUE;
}

static D3DKMT_ADAPTERINFO adapters[MOST_ADAPTERS];

// Opens every adapter; the caller closes them.
static ULONG enum_adapters(void)
{
	D3DKMT_ENUMADAPTERS2 en;

	zero(&en, sizeof(en));
	en.NumAdapters = MOST_ADAPTERS;
	en.pAdapters = adapters;
	if (D3DKMTEnumAdapters2(&en) < 0)
		return 0;
	return en.NumAdapters;
}

static void close_adapters(ULONG count)
{
	ULONG i;

	for (i = 0; i < count; i++) {
		D3DKMT_CLOSEADAPTER close = { adapters[i].hAdapter };

		D3DKMTCloseAdapter(&close);
	}
}

static int list_adapters(void)
{
	ULONG count = enum_adapters(), i;

	put_line("adapters", count);
	for (i = 0; i < count; i++) {
		UINT vendor = 0, device = 0;

		put_str("adapter ");
		put_dec(i);
		put_str(" luid ");
		put_hex(((ULONG64)(ULONG)adapters[i].AdapterLuid.HighPart << 32) |
			adapters[i].AdapterLuid.LowPart, 16);
		put_str(" sources ");
		put_dec(adapters[i].NumOfSources);
		if (adapter_ids(adapters[i].hAdapter, &vendor, &device)) {
			put_str(" pci ");
			put_hex(vendor, 4);
			put_char(':');
			put_hex(device, 4);
		}
		put_str("\r\n");
	}
	close_adapters(count);
	return count ? 0 : 1;
}

// Sends one escape to our adapter. A display-only adapter is reported with
// the ids of the render adapter Windows pairs it with (Microsoft's basic
// render driver), so ours is found by asking: every adapter with a display
// source gets the escape, and the one that answers with our magic is ours.
// Others refuse a private escape they do not know. Returns the escape's own
// status, or a negative value if no adapter answered.
static LONG escape(void *data, UINT size)
{
	struct ruxnwddm_escape_header *h = data;
	ULONG count = enum_adapters(), i;
	LONG status = -1;

	// From the helper's session (session 0, nt authority\system) no adapter
	// has a source, and the counters are for administrators: a second pass
	// asks the adapters without one too.
	for (i = 0; i < 2 * count; i++) {
		D3DKMT_ESCAPE esc;
		ULONG n = i % count;

		if ((adapters[n].NumOfSources == 0) != (i >= count))
			continue;
		h->magic = RUXNWDDM_ESCAPE_MAGIC;
		zero(&esc, sizeof(esc));
		esc.hAdapter = adapters[n].hAdapter;
		esc.Type = D3DKMT_ESCAPE_DRIVERPRIVATE;
		esc.pPrivateDriverData = data;
		esc.PrivateDriverDataSize = size;
		if (D3DKMTEscape(&esc) < 0 || h->magic != RUXNWDDM_ESCAPE_MAGIC)
			continue;
		put_str("adapter ");
		put_dec(n);
		put_str(" answered\r\n");
		status = (LONG)h->status;
		break;
	}
	if (i == 2 * count)
		put_str("no adapter of ours\r\n");
	close_adapters(count);
	return status;
}

static void header(struct ruxnwddm_escape_header *h, unsigned int command)
{
	h->magic = RUXNWDDM_ESCAPE_MAGIC;
	h->version = RUXNWDDM_ESCAPE_VERSION;
	h->command = command;
	h->status = 0;
}

static int info(void)
{
	struct ruxnwddm_escape_info in;
	LONG status;

	zero(&in, sizeof(in));
	header(&in.header, RUXNWDDM_ESCAPE_INFO);
	status = escape(&in, sizeof(in));
	if (status != 0)
		return 1;
	put_line_hex("driver_version", in.driver_version);
	put_line("scanout", in.scanout);
	put_line_hex("post_status", in.post_status);
	put_line("post_width", in.post_width);
	put_line("post_height", in.post_height);
	put_line("post_pitch", in.post_pitch);
	put_line("post_format", in.post_format);
	put_line_hex("post_address", in.post_address);
	put_line("width", in.width);
	put_line("height", in.height);
	put_line("pitch", in.pitch);
	put_line_hex("efb_page", in.efb_page);
	put_line("efb_bytes", in.efb_bytes);
	put_line("efb_depth", in.efb_depth);
	put_line_hex("efb_mode", in.efb_mode);
	put_line("interrupt_messages", in.interrupt_messages);
	put_line("source_visible", in.source_visible);
	put_line("commits", in.commits);
	put_line("power_state", in.power_state);
	put_line("irqs", in.irqs);
	put_line("model", in.model);
	put_line("vsync_enabled", in.vsync_enabled);
	put_line("devices", in.devices);
	put_line("contexts", in.contexts);
	put_line("processes", in.processes);
	put_line("allocations", in.allocations);
	put_line("allocations_freed", in.allocations_freed);
	put_line("primaries", in.primaries);
	put_line("submits", in.submits);
	put_line("paging_submits", in.paging_submits);
	put_line("paging_ops", in.paging_ops);
	put_line("paging_skipped", in.paging_skipped);
	put_line("fences_written", in.fences_written);
	put_line("fences_lost", in.fences_lost);
	put_line("kernel_presents", in.kernel_presents);
	put_line("flips", in.flips);
	put_line("vsyncs", in.vsyncs);
	{
		static const char *names[RUXNWDDM_UMD_NOTES] = {
			"umd_note0", "umd_open_adapter", "umd_create_device", "umd_create_resource",
			"umd_present", "umd_draws", "umd_failed", "umd_note7",
		};
		UINT i;

		for (i = 1; i < RUXNWDDM_UMD_NOTES; i++) {
			put_str(names[i]);
			put_str(" count ");
			put_dec(in.umd_count[i]);
			put_str(" last ");
			put_hex(in.umd_value[i], 8);
			put_str(" process ");
			put_dec(in.umd_process[i]);
			put_str("\r\n");
		}
	}
	return 0;
}

#define PUT(s, field) put_line(#field, (s).field)

static int pvg(void)
{
	static struct ruxnwddm_escape_pvg_info in;
	LONG status;

	zero(&in, sizeof(in));
	header(&in.header, RUXNWDDM_ESCAPE_PVG_INFO);
	// Older drivers only copy the prefix they know.
	in.vsync_reports = ~0ULL;
	status = escape(&in, sizeof(in));
	if (status != 0)
		return 1;
	PUT(in, open_clients);
	PUT(in, surfaces);
	PUT(in, surfaces_freed);
	PUT(in, surfaces_kept);
	PUT(in, surface_bytes);
	PUT(in, exports);
	PUT(in, imports);
	PUT(in, imports_refused);
	PUT(in, import_releases);
	PUT(in, exported_now);
	PUT(in, holders_now);
	PUT(in, outlived_maker);
	PUT(in, flips_shown);
	PUT(in, standard_shows);
	PUT(in, mapping_count);
	for (UINT i = 0; i < RUXNWDDM_MAPPING_SAMPLES && i < in.mapping_count; ++i) {
		const struct ruxnwddm_mapping_sample *s = &in.mappings[i];

		put_str("surface pid ");
		put_dec(s->process);
		put_str(" ctx ");
		put_dec(s->context);
		put_str(" mapping ");
		put_hex(s->mapping, 8);
		put_str(" token_low ");
		put_hex(s->token_low, 8);
		put_str(" size ");
		put_dec(s->width);
		put_char('x');
		put_dec(s->height);
		put_str("\r\n");
	}
	PUT(in, flips_copied);
	PUT(in, flip_failures);
	PUT(in, surface_allocations);
	PUT(in, surface_imports_failed);
	PUT(in, present_flips);
	PUT(in, present_blts);
	PUT(in, present_to_primary);
	PUT(in, shown_surface_pid);
	PUT(in, high_res_vsync);
	PUT(in, power_downs);
	PUT(in, power_ups);
	PUT(in, flip_failures_before_power_up);
	PUT(in, vsyncs);
	if (in.vsync_reports != ~0ULL) {
		PUT(in, vsync_reports);
		PUT(in, vsync_parks);
		PUT(in, vsync_parked_100ns);
	}
	PUT(in, flips);
	PUT(in, superseded);
	PUT(in, swap_most_us);
	put_line("qpc_frequency", (unsigned long long)in.qpc_frequency);
	put_line("first_vsync", (unsigned long long)in.first_vsync);
	put_line("last_vsync", (unsigned long long)in.last_vsync);
	put_line("first_swap", (unsigned long long)in.first_swap);
	put_line("last_swap", (unsigned long long)in.last_swap);
	for (UINT i = 0; i < 4; i++) {
		put_str("vsync_gap_bucket ");
		put_dec(i);
		put_char(' ');
		put_dec(in.vsync_gaps[i]);
		put_str("\r\n");
	}
	for (UINT i = 0; i < 5; i++) {
		put_str("swap_time_bucket ");
		put_dec(i);
		put_char(' ');
		put_dec(in.swap_times[i]);
		put_str("\r\n");
	}
	return 0;
}

static BOOL same(const WCHAR *a, const WCHAR *b)
{
	while (*a && *a == *b)
		a++, b++;
	return *a == *b;
}

// The words after the program's name, split at spaces; no quoting needed.
static int split(WCHAR *line, WCHAR **words, int most)
{
	int n = 0;
	BOOL quoted = FALSE;

	// Skip the program's own name, which may be quoted.
	while (*line && (quoted || *line != L' ')) {
		if (*line == L'"')
			quoted = !quoted;
		line++;
	}
	while (n < most) {
		while (*line == L' ')
			line++;
		if (!*line)
			break;
		words[n++] = line;
		while (*line && *line != L' ')
			line++;
		if (*line)
			*line++ = 0;
	}
	return n;
}

// A process's image name, or "ended" when it no longer runs.
static void put_process(ULONG pid)
{
	HANDLE p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
	char name[MAX_PATH];
	DWORD length = sizeof(name), code = 0;
	const char *base = name;
	DWORD i;

	if (!p || !GetExitCodeProcess(p, &code) || code != STILL_ACTIVE ||
	    !QueryFullProcessImageNameA(p, 0, name, &length)) {
		put_str(p && code != STILL_ACTIVE ? "ended" : "unknown");
	} else {
		for (i = 0; i < length; i++)
			if (name[i] == '\\')
				base = name + i + 1;
		put_str(base);
	}
	if (p)
		CloseHandle(p);
}

static int allocs(void)
{
	static struct ruxnwddm_escape_allocations in;
	unsigned int i;

	zero(&in, sizeof(in));
	header(&in.header, RUXNWDDM_ESCAPE_ALLOCATIONS);
	if (escape(&in, sizeof(in)) != 0)
		return 1;
	put_line("live", in.live);
	put_line("returned", in.returned);
	for (i = 0; i < in.returned; i++) {
		const struct ruxnwddm_escape_allocation *e = &in.list[i];

		put_str(e->opened ? "opened by " : "made by ");
		put_dec(e->process);
		put_str(" ");
		put_process(e->process);
		put_str(" format ");
		put_dec(e->format);
		put_str(" ");
		put_dec(e->width);
		put_str("x");
		put_dec(e->height);
		put_str(" flags ");
		put_hex(e->flags, 2);
		put_str(" holders ");
		put_dec(e->surface_holders);
		put_str(" token ");
		put_hex(e->surface_token, 16);
		put_str("\r\n");
	}
	return 0;
}

// Writes the driver's kept log to path from its start; with follow, goes on
// adding what comes, written through to the disk, until it is stopped.
static int klog(const WCHAR *path, BOOL follow)
{
	static struct ruxnwddm_escape_log_read in;
	HANDLE file = CreateFileW(path, GENERIC_WRITE, FILE_SHARE_READ, NULL, CREATE_ALWAYS,
				  FILE_ATTRIBUTE_NORMAL | (follow ? FILE_FLAG_WRITE_THROUGH : 0), NULL);
	ULONG64 from = 0, bytes = 0;
	DWORD written;

	if (file == INVALID_HANDLE_VALUE) {
		put_str("cannot write the file\r\n");
		return 1;
	}
	for (;;) {
		zero(&in, sizeof(in));
		header(&in.header, RUXNWDDM_ESCAPE_LOG_READ);
		in.from = from;
		if (escape(&in, sizeof(in)) != 0) {
			CloseHandle(file);
			put_str("the driver keeps no such log (SandboxLog is not 1, or not an administrator)\r\n");
			return 1;
		}
		if (in.length) {
			WriteFile(file, in.text, in.length, &written, NULL);
			bytes += in.length;
			from = in.from + in.length;
			continue;
		}
		if (!follow)
			break;
		out_len = 0;	// escape()'s "answered" lines are not kept while following
		Sleep(200);
	}
	CloseHandle(file);
	put_line("bytes", bytes);
	put_line("written_ever", in.total);
	return 0;
}

static int run(void)
{
	WCHAR *words[3];
	int n = split(GetCommandLineW(), words, 3);

	if (n == 1 && same(words[0], L"adapters"))
		return list_adapters();
	if (n == 1 && same(words[0], L"info"))
		return info();
	if (n == 1 && same(words[0], L"pvg"))
		return pvg();
	if (n == 1 && same(words[0], L"allocs"))
		return allocs();
	if (n == 2 && same(words[0], L"klog"))
		return klog(words[1], FALSE);
	if (n == 2 && same(words[0], L"klogfollow"))
		return klog(words[1], TRUE);
	if (n >= 1 && n <= 2 && same(words[0], L"kosm")) {
		if (n == 1) {
			struct ruxnwddm_escape_kosm_info ki;

			zero(&ki, sizeof(ki));
			header(&ki.header, RUXNWDDM_ESCAPE_KOSM_INFO);
			if (escape(&ki, sizeof(ki)) != 0)
				return 1;
			put_line("kosm_ready", ki.ready);
			put_line("helper_gone", ki.helper_gone);
			put_line_hex("helper_version", ki.helper_version);
			put_line("helper_epoch", ki.helper_epoch);
			put_line_hex("bar4_length", ki.bar4_length);
			put_line("interrupt_messages", ki.interrupt_messages);
			put_line("pool_bytes", ki.pool_bytes);
			put_line("pool_used_bytes", ki.pool_used_bytes);
			put_line("contexts_open", ki.contexts_open);
			put_line("kring_head", ki.kring_head);
			put_line("kring_tail", ki.kring_tail);
			put_line("irqs", ki.irqs);
			put_line("woken", ki.woken);
			put_line("waits", ki.waits);
			put_line("slept", ki.slept);
			put_line("timeouts", ki.timeouts);
			put_line("doorbells", ki.doorbells);
			put_line("regions", ki.regions);
			put_line("region_bytes", ki.region_bytes);
			put_line("region_fails", ki.region_fails);
			put_line("kring_records", ki.kring_records);
			put_line("kring_room_waits", ki.kring_room_waits);
			put_line("event_binds", ki.event_binds);
			put_line("event_signalled", ki.event_signalled);
			put_line("surfaces_enabled", ki.surfaces_enabled);
			put_line("surfaces_made", ki.surfaces_made);
			put_line("surfaces_waiting", ki.surfaces_waiting);
			put_line("surface_frees_sent", ki.surface_frees_sent);
			put_line("surface_frees_acked", ki.surface_frees_acked);
			put_line("owned_shows", ki.owned_shows);
			put_line("shown", ki.shown);
			put_line("show_refused", ki.show_refused);
			put_line("owned_regions", ki.owned_regions);
			put_line("fp16_scanout", ki.fp16_scanout);
			put_line("owned_fp16_regions", ki.owned_fp16_regions);
			put_line("owned_fp16_shows", ki.owned_fp16_shows);
			put_line("standard_fp16_shows", ki.standard_fp16_shows);
			return 0;
		}
		if (same(words[1], L"test")) {
			ULONG count = enum_adapters(), i;
			D3DKMT_HANDLE adapter = 0, device = 0;

			for (i = 0; i < count; i++) {
				struct ruxnwddm_escape_kosm_info ki;
				D3DKMT_ESCAPE esc;

				if (adapters[i].NumOfSources == 0)
					continue;
				zero(&ki, sizeof(ki));
				header(&ki.header, RUXNWDDM_ESCAPE_KOSM_INFO);
				zero(&esc, sizeof(esc));
				esc.hAdapter = adapters[i].hAdapter;
				esc.Type = D3DKMT_ESCAPE_DRIVERPRIVATE;
				esc.pPrivateDriverData = &ki;
				esc.PrivateDriverDataSize = sizeof(ki);
				if (D3DKMTEscape(&esc) >= 0 && ki.header.magic == RUXNWDDM_ESCAPE_MAGIC) {
					adapter = adapters[i].hAdapter;
					break;
				}
			}
			if (!adapter) {
				close_adapters(count);
				put_str("no adapter of ours\r\n");
				return 1;
			}
			{
				D3DKMT_CREATEDEVICE cd;
				struct ruxnwddm_escape_kosm_open op;
				struct ruxnwddm_escape_kosm_region rg;
				struct ruxnwddm_escape_kosm_wait wt;
				struct ruxnwddm_escape_kosm_region_free rf;
				struct ruxnwddm_escape_kosm_close cl;
				D3DKMT_ESCAPE esc;
				ULONG64 prev_vseq;
				unsigned int regions_off;
				const volatile struct {
					ULONG64 gpu_base;
					ULONG64 size;
					unsigned int serial;
					unsigned int status;
					ULONG64 pad;
				} *rslot;
				int test_rc = 0;

				zero(&cd, sizeof(cd));
				cd.hAdapter = adapter;
				if (D3DKMTCreateDevice(&cd) < 0) {
					close_adapters(count);
					put_str("CreateDevice failed\r\n");
					return 1;
				}
				device = cd.hDevice;
				zero(&op, sizeof(op));
				header(&op.header, RUXNWDDM_ESCAPE_KOSM_OPEN);
				op.version = (1u << 16) | 3u;
				zero(&esc, sizeof(esc));
				esc.hAdapter = adapter;
				esc.hDevice = device;
				esc.Type = D3DKMT_ESCAPE_DRIVERPRIVATE;
				esc.pPrivateDriverData = &op;
				esc.PrivateDriverDataSize = sizeof(op);
				if (D3DKMTEscape(&esc) < 0 || op.header.status != 0) {
					put_line_hex("kosm_open_status", op.header.status);
					D3DKMTDestroyDevice(&(D3DKMT_DESTROYDEVICE){ device });
					close_adapters(count);
					// STATUS_DEVICE_DOES_NOT_EXIST when BAR 4 Kosmodrom is absent.
					return op.header.status == 0xC00000C0u ? 0 : 1;
				}
				put_line("ctx_index", op.ctx_index);
				put_line_hex("device_magic", *(volatile unsigned int *)(ULONG_PTR)op.device_va);
				put_line_hex("doorbell_va", op.doorbell_va);
				prev_vseq = *(const volatile ULONG64 *)((const char *)(ULONG_PTR)op.block_va + 520);
				zero(&rg, sizeof(rg));
				header(&rg.header, RUXNWDDM_ESCAPE_KOSM_REGION);
				rg.size = 65536;
				rg.kind = 1; // KOSM_REGION_GUEST
				esc.pPrivateDriverData = &rg;
				esc.PrivateDriverDataSize = sizeof(rg);
				if (D3DKMTEscape(&esc) < 0 || rg.header.status != 0) {
					put_line_hex("kosm_region_status", rg.header.status);
					zero(&cl, sizeof(cl));
					header(&cl.header, RUXNWDDM_ESCAPE_KOSM_CLOSE);
					esc.pPrivateDriverData = &cl;
					esc.PrivateDriverDataSize = sizeof(cl);
					D3DKMTEscape(&esc);
					D3DKMTDestroyDevice(&(D3DKMT_DESTROYDEVICE){ device });
					close_adapters(count);
					return 1;
				}
				*(volatile unsigned int *)(ULONG_PTR)rg.user_va = 0x12345678u;
				put_line("region_id", rg.region);
				zero(&wt, sizeof(wt));
				header(&wt.header, RUXNWDDM_ESCAPE_KOSM_WAIT);
				wt.what = 8u; // KOSM_WAIT_VALUE (1u << 3)
				wt.index = 0;
				wt.value = prev_vseq;
				wt.timeout_ns = 5000000000LL;
				esc.pPrivateDriverData = &wt;
				esc.PrivateDriverDataSize = sizeof(wt);
				if (D3DKMTEscape(&esc) < 0)
					wt.header.status = 0xFFFFFFFFu;
				put_line_hex("wait_status", wt.header.status);
				regions_off = ((const volatile unsigned int *)(ULONG_PTR)op.block_va)[12];
				rslot = (const volatile void *)((const char *)(ULONG_PTR)op.block_va +
								regions_off + (SIZE_T)rg.region * 32u);
				put_line("region_serial", rslot->serial);
				put_line_hex("region_status", rslot->status);
				put_line_hex("region_gpu_base", rslot->gpu_base);
				if (wt.header.status != 0 || rslot->serial != rg.serial ||
				    rslot->status != 0 || rslot->gpu_base == 0)
					test_rc = 1;
				zero(&rf, sizeof(rf));
				header(&rf.header, RUXNWDDM_ESCAPE_KOSM_REGION_FREE);
				rf.region = rg.region;
				rf.serial = rg.serial;
				esc.pPrivateDriverData = &rf;
				esc.PrivateDriverDataSize = sizeof(rf);
				D3DKMTEscape(&esc);
				zero(&cl, sizeof(cl));
				header(&cl.header, RUXNWDDM_ESCAPE_KOSM_CLOSE);
				esc.pPrivateDriverData = &cl;
				esc.PrivateDriverDataSize = sizeof(cl);
				D3DKMTEscape(&esc);
				D3DKMTDestroyDevice(&(D3DKMT_DESTROYDEVICE){ device });
				close_adapters(count);
				return test_rc;
			}
		}
	}
	put_str("usage: wddmtool adapters | info | pvg | allocs | klog FILE | klogfollow FILE | kosm [test]\r\n");
	return 2;
}

void wddmtool_entry(void)
{
	int status = run();

	flush();
	ExitProcess((UINT)status);
}
