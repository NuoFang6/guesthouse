// SPDX-License-Identifier: MIT
//
// The "nothing" entries of the Direct3D 12 tables. Every slot of a table
// the driver does not implement gets a function of its own, which logs the
// table, the slot and the slot's field name the first time the runtime
// calls it, tells the monitor the same (umd_monitor.c), and returns zero
// (S_OK, FALSE or nothing). The D3D11 tables keep
// their own stubs (umd_stubs.c), so a process with both devices logs each
// under its own name.

#include "umd12.h"
#include "umd12_ddi_names.h"
#include "umd_monitor.h"

#define MOST_SLOTS	512

// Where each table's stubs start; a table gets at most the slots up to the
// next one.
static const struct {
	const char *table;
	ULONG first;
	ULONG count;
} regions[] = {
	[UMD12_STUBS_CORE] = { "CORE", 0, 256 },
	[UMD12_STUBS_CL3D] = { "CL3D", 256, 128 },
	[UMD12_STUBS_QUEUE] = { "QUEUE", 384, 64 },
	[UMD12_STUBS_OTHER] = { "OTHER", 448, 64 },
};

// The field names of the table versions the driver fills (FillDDITable).
static const char *const *names[ARRAYSIZE(regions)];
static ULONG name_count[ARRAYSIZE(regions)];

static volatile LONG called[MOST_SLOTS];

static ULONG_PTR slot_called(ULONG slot)
{
	char note[56];
	ULONG r, index;

	if (slot >= MOST_SLOTS || InterlockedExchange(&called[slot], 1))
		return 0;
	for (r = 0; r + 1 < ARRAYSIZE(regions) && slot >= regions[r + 1].first; r++)
		;
	index = slot - regions[r].first;
	umd_logf("umd12 STUB first called: %s[%u] %s", UMD_S(regions[r].table), (ULONG64)index,
		 UMD_S(names[r] && index < name_count[r] ? names[r][index] : "(no name)"));
	if (names[r] && index < name_count[r])
		umd_sformat(note, sizeof(note), "%s", UMD_S(names[r][index]));
	else
		umd_sformat(note, sizeof(note), "%s[%u]", UMD_S(regions[r].table), (ULONG64)index);
	umd_monitor_note(KOSM_FEED_API_D3D12, KOSM_FEED_NOTE_UNIMPLEMENTED, note);
	return 0;
}

// A stub's number as three octal digits: slot a*64 + b*8 + c.
#define STUB(a, b, c) \
	static ULONG_PTR APIENTRY stub_##a##b##c(void) { return slot_called(a * 64 + b * 8 + c); }
#define STUB8(a, b) STUB(a, b, 0) STUB(a, b, 1) STUB(a, b, 2) STUB(a, b, 3) \
	STUB(a, b, 4) STUB(a, b, 5) STUB(a, b, 6) STUB(a, b, 7)
#define STUB64(a) STUB8(a, 0) STUB8(a, 1) STUB8(a, 2) STUB8(a, 3) \
	STUB8(a, 4) STUB8(a, 5) STUB8(a, 6) STUB8(a, 7)

STUB64(0) STUB64(1) STUB64(2) STUB64(3) STUB64(4) STUB64(5) STUB64(6) STUB64(7)

#define REF(a, b, c) (void *)stub_##a##b##c,
#define REF8(a, b) REF(a, b, 0) REF(a, b, 1) REF(a, b, 2) REF(a, b, 3) \
	REF(a, b, 4) REF(a, b, 5) REF(a, b, 6) REF(a, b, 7)
#define REF64(a) REF8(a, 0) REF8(a, 1) REF8(a, 2) REF8(a, 3) \
	REF8(a, 4) REF8(a, 5) REF8(a, 6) REF8(a, 7)

static void *const stubs[MOST_SLOTS] = {
	REF64(0) REF64(1) REF64(2) REF64(3) REF64(4) REF64(5) REF64(6) REF64(7)
};

_Static_assert(ARRAYSIZE(core_0022_names) ==
	       sizeof(D3D12DDI_DEVICE_FUNCS_CORE_0022) / sizeof(void *), "core names");
_Static_assert(ARRAYSIZE(cl3d_0022_names) ==
	       sizeof(D3D12DDI_COMMAND_LIST_FUNCS_3D_0022) / sizeof(void *), "cl3d names");
_Static_assert(ARRAYSIZE(queue_0001_names) ==
	       sizeof(D3D12DDI_COMMAND_QUEUE_FUNCS_CORE_0001) / sizeof(void *), "queue names");

_Static_assert(ARRAYSIZE(core_0080_names) ==
	       sizeof(D3D12DDI_DEVICE_FUNCS_CORE_0080) / sizeof(void *), "core 0080 names");
_Static_assert(ARRAYSIZE(cl3d_0074_names) ==
	       sizeof(D3D12DDI_COMMAND_LIST_FUNCS_3D_0074) / sizeof(void *), "cl3d 0074 names");

// The names of the table version the runtime asked for, told by its size.
static void set_names(enum umd12_stub_table t, SIZE_T bytes)
{
	switch (t) {
	case UMD12_STUBS_CORE:
		names[t] = bytes >= sizeof(D3D12DDI_DEVICE_FUNCS_CORE_0080) ? core_0080_names : core_0022_names;
		name_count[t] = bytes >= sizeof(D3D12DDI_DEVICE_FUNCS_CORE_0080) ? ARRAYSIZE(core_0080_names)
										  : ARRAYSIZE(core_0022_names);
		break;
	case UMD12_STUBS_CL3D:
		names[t] = bytes >= sizeof(D3D12DDI_COMMAND_LIST_FUNCS_3D_0074) ? cl3d_0074_names : cl3d_0022_names;
		name_count[t] = bytes >= sizeof(D3D12DDI_COMMAND_LIST_FUNCS_3D_0074) ? ARRAYSIZE(cl3d_0074_names)
										    : ARRAYSIZE(cl3d_0022_names);
		break;
	case UMD12_STUBS_QUEUE:
		names[t] = queue_0001_names;
		name_count[t] = ARRAYSIZE(queue_0001_names);
		break;
	default:
		break;
	}
}

// Fills a whole table with stubs before the driver puts its own entries in.
void umd12_fill_stubs(void *table, SIZE_T bytes, enum umd12_stub_table t)
{
	void **slot = table;
	SIZE_T i, count = bytes / sizeof(void *);

	set_names(t, bytes);
	if (count > regions[t].count) {
		umd_logf("umd12 table %s has %u slots, stubs for %u", UMD_S(regions[t].table),
			 (ULONG64)count, (ULONG64)regions[t].count);
		count = regions[t].count;
	}
	for (i = 0; i < count; i++)
		slot[i] = stubs[regions[t].first + i];
	// Past the region (a newer table than this file knows): still stubs,
	// logged under OTHER.
	for (; i < bytes / sizeof(void *); i++)
		slot[i] = stubs[regions[UMD12_STUBS_OTHER].first + i % regions[UMD12_STUBS_OTHER].count];
}

// The name of a GetCaps type, for the log.
const char *umd12_caps_name(UINT type)
{
	UINT i;

	for (i = 0; i < ARRAYSIZE(caps_names); i++)
		if (caps_names[i].type == type)
			return caps_names[i].name;
	return "(unknown)";
}
