// SPDX-License-Identifier: MIT
//
// The "nothing" entries of ruxnumd.dll's tables, one function per slot, so
// that the lab log (umd_log.c) can say which entry the runtime called, the
// first time it calls each: a table slot's number is its place among the
// table's function pointers. Each returns zero (S_OK, FALSE or nothing).
// A device table's first call of a slot is told to the monitor too
// (umd_monitor.c), by its number; the DXGI table's are not, as Direct3D 12
// devices share them.

#include "umd.h"
#include "umd_monitor.h"

#define MOST_SLOTS	256

static volatile LONG called[MOST_SLOTS];

static ULONG_PTR slot_called(ULONG slot)
{
	char note[32];

	if (slot < MOST_SLOTS && !InterlockedExchange(&called[slot], 1)) {
		umd_log("first call of table slot", slot);
		umd_sformat(note, sizeof(note), "table slot %u", (ULONG64)slot);
		umd_monitor_note(KOSM_FEED_API_D3D11, KOSM_FEED_NOTE_UNIMPLEMENTED, note);
	}
	return 0;
}

// A stub's number is written as three octal digits a, b, c (slot a*64 +
// b*8 + c), so each function knows its own slot. (Until 0.3.120 the digits
// were pasted into one octal literal, which skipped 32 to 63 in every 64:
// the slot logged for table entry i was (i / 32) * 64 + i % 32.)
#define STUB(a, b, c) \
	static ULONG_PTR APIENTRY stub_##a##b##c(void) { return slot_called(a * 64 + b * 8 + c); }
#define STUB8(a, b) STUB(a, b, 0) STUB(a, b, 1) STUB(a, b, 2) STUB(a, b, 3) \
	STUB(a, b, 4) STUB(a, b, 5) STUB(a, b, 6) STUB(a, b, 7)
#define STUB64(a) STUB8(a, 0) STUB8(a, 1) STUB8(a, 2) STUB8(a, 3) \
	STUB8(a, 4) STUB8(a, 5) STUB8(a, 6) STUB8(a, 7)

STUB64(0) STUB64(1) STUB64(2) STUB64(3)

#define REF(a, b, c) (void *)stub_##a##b##c,
#define REF8(a, b) REF(a, b, 0) REF(a, b, 1) REF(a, b, 2) REF(a, b, 3) \
	REF(a, b, 4) REF(a, b, 5) REF(a, b, 6) REF(a, b, 7)
#define REF64(a) REF8(a, 0) REF8(a, 1) REF8(a, 2) REF8(a, 3) \
	REF8(a, 4) REF8(a, 5) REF8(a, 6) REF8(a, 7)

static void *const stubs[MOST_SLOTS] = { REF64(0) REF64(1) REF64(2) REF64(3) };

// Fills a table of function pointers with the stubs; first is the slot
// number the table's first entry gets in the log.
void umd_fill_stubs(void *table, SIZE_T bytes, ULONG first)
{
	void **slot = table;
	SIZE_T i;

	for (i = 0; i < bytes / sizeof(void *); i++)
		slot[i] = stubs[(first + i) % MOST_SLOTS];
}

// The DXGI table's own: its entries share no log number with the device
// table's (item B's probe: which DXGI entries the runtime calls that we
// leave as "nothing"). Logged as the entry's place in the DXGI table.
#define DXGI_SLOTS	32

static volatile LONG dxgi_called[DXGI_SLOTS];

static ULONG_PTR dxgi_slot_called(ULONG slot)
{
	if (slot < DXGI_SLOTS && !InterlockedExchange(&dxgi_called[slot], 1))
		umd_log("first call of DXGI table entry (left as nothing)", slot);
	return 0;
}

#define DSTUB(n) static ULONG_PTR APIENTRY dxgi_stub_##n(void) { return dxgi_slot_called(n); }
#define DSTUB8(n) DSTUB(n##0) DSTUB(n##1) DSTUB(n##2) DSTUB(n##3) DSTUB(n##4) DSTUB(n##5) DSTUB(n##6) DSTUB(n##7)
// Slots 000 to 037 in octal (a leading 0), 32 in all: until 0.3.68 these
// were written 0 to 37 without it, so slots 8 to 31 were logged as 10 to 37.
DSTUB8(00) DSTUB8(01) DSTUB8(02) DSTUB8(03)

#define DREF(n) (void *)dxgi_stub_##n,
#define DREF8(n) DREF(n##0) DREF(n##1) DREF(n##2) DREF(n##3) DREF(n##4) DREF(n##5) DREF(n##6) DREF(n##7)

static void *const dxgi_stubs[DXGI_SLOTS] = { DREF8(00) DREF8(01) DREF8(02) DREF8(03) };

void umd_fill_dxgi_stubs(void *table, SIZE_T bytes)
{
	void **slot = table;
	SIZE_T i;

	for (i = 0; i < bytes / sizeof(void *) && i < DXGI_SLOTS; i++)
		slot[i] = dxgi_stubs[i];
}
