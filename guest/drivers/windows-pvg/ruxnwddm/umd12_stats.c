// SPDX-License-Identifier: MIT
//
// What a Direct3D 12 frame asks of the driver, for the first real frames
// of a game: counts per frame under RUXNUMD_FRAME_STATS=1 (a line at each
// of the first 30 presents, then every 120th), and a line the first time
// each kind of call is seen, under RUXNUMD_LOG. Counting is one interlocked
// add behind a flag that is off by default; nothing changes behaviour.

#include "umd12.h"

#define FIRST_FRAMES	30
#define FRAME_EVERY	120

BOOL umd12_stats_on;
BOOL umd12_profile_on;
BOOL umd12_timeline_on;
volatile LONG umd12_stat_counts[UMD12_STATS];
static volatile LONG firsts[UMD12_STATS];
static volatile LONG frames;
static LARGE_INTEGER last_present, frequency;

static const char *const names[UMD12_STATS] = {
	[UMD12_ST_EXECUTE] = "execute",
	[UMD12_ST_LISTS] = "lists",
	[UMD12_ST_DRAW] = "draws",
	[UMD12_ST_DRAW_INDEXED] = "indexed draws",
	[UMD12_ST_DISPATCH] = "dispatches",
	[UMD12_ST_INDIRECT] = "indirect",
	[UMD12_ST_RT_SETS] = "target sets",
	[UMD12_ST_RT_MOST] = "most targets",
	[UMD12_ST_CLEAR_RTV] = "colour clears",
	[UMD12_ST_CLEAR_DSV] = "depth clears",
	[UMD12_ST_CLEAR_UAV] = "UAV clears",
	[UMD12_ST_BARRIERS] = "barriers",
	[UMD12_ST_BARRIERS_DROPPED] = "barriers not passed on",
	[UMD12_ST_COPY_BUFFER] = "buffer copies",
	[UMD12_ST_COPY_TEXTURE] = "texture copies",
	[UMD12_ST_COPY_RESOURCE] = "resource copies",
	[UMD12_ST_RESOLVE] = "resolves",
	[UMD12_ST_SET_HEAPS] = "heap sets",
	[UMD12_ST_TABLES] = "table sets",
	[UMD12_ST_PSO_SETS] = "pipeline sets",
	[UMD12_ST_DESC_COPY_CALLS] = "descriptor copy calls",
	[UMD12_ST_DESC_COPIED] = "descriptors copied",
	[UMD12_ST_SIGNALS] = "signals",
	[UMD12_ST_WAITS] = "waits",
	[UMD12_ST_DRAIN_US] = "drain us",
	[UMD12_ST_VIEW_ONE_SLICE] = "one-slice views of arrays",
	[UMD12_ST_MARKS] = "async marks",
	[UMD12_ST_MARKS_MOST] = "marks outstanding most",
	[UMD12_ST_BOUND_WAITS] = "bound waits",
	[UMD12_ST_BOUND_US] = "bound wait us",
	[UMD12_ST_MARK_TIMEOUTS] = "marks completed by timeout",
	[UMD12_ST_PRESENT_ORDERS] = "presents ordered on the GPU",
	[UMD12_ST_BUFFER_TILES] = "CopyTiles buffer calls",
	[UMD12_ST_TEXTURE_TILES] = "CopyTiles texture calls",
};

void umd12_stats_init(void)
{
	char value[4];

	umd12_stats_on = GetEnvironmentVariableA("RUXNUMD_FRAME_STATS", value, sizeof(value)) == 1 &&
			 value[0] == '1';
	umd12_profile_on = umd12_stats_on && GetEnvironmentVariableW(L"RUXNUMD_PROFILE_DIR", NULL, 0) > 1;
	umd12_timeline_on = umd12_profile_on && GetEnvironmentVariableA("RUXNUMD_TIMELINE", value, sizeof(value)) == 1 &&
			    value[0] == '1';
	QueryPerformanceFrequency(&frequency);
}

// Keep count, accumulated call time and the first/last timestamps together
// across recording threads. Only completed calls enter a sample. The sum
// can exceed elapsed time when calls overlap. Never log under the lock.
static SRWLOCK placement_lock = SRWLOCK_INIT;
static struct placement_times {
	ULONG64 count;
	LONG64 ticks, first, last;
} placements;

void umd12_time_placement(LONG64 start, LONG64 end)
{
	AcquireSRWLockExclusive(&placement_lock);
	if (!placements.count || start < placements.first)
		placements.first = start;
	if (end > placements.last)
		placements.last = end;
	placements.count++;
	placements.ticks += end - start;
	ReleaseSRWLockExclusive(&placement_lock);
}

static LONG timeline_frame(void)
{
	struct placement_times p;
	LONG frame;
	LONG64 now;

	AcquireSRWLockExclusive(&placement_lock);
	now = umd12_now();
	frame = InterlockedIncrement(&frames);
	p = placements;
	placements = (struct placement_times){0};
	ReleaseSRWLockExclusive(&placement_lock);
	umd_logf("umd12 timing v=1 n=%u qpc=%u freq=%u count=%u ticks=%u first=%u last=%u",
		 (ULONG)frame, now, frequency.QuadPart, p.count, p.ticks, p.first, p.last);
	return frame;
}

void umd12_stat_most(enum umd12_stat s, UINT value)
{
	LONG seen;

	if (!umd12_stats_on)
		return;
	seen = umd12_stat_counts[s];
	while ((LONG)value > seen) {
		LONG was = InterlockedCompareExchange(&umd12_stat_counts[s], (LONG)value, seen);

		if (was == seen)
			break;
		seen = was;
	}
}

void umd12_first(enum umd12_stat s, const char *what, ULONG64 a, ULONG64 b)
{
	if (firsts[s] || !umd_log_on() || InterlockedExchange(&firsts[s], 1))
		return;
	umd_logf("umd12 first %s: %s %X %X", UMD_S(names[s]), UMD_S(what), a, b);
}

// Every 60th present: winemetal's live objects by kind, as it counts them
// (its RuxnObjectCensus, where it has one).
static void say_objects(LONG frame)
{
	static unsigned(__cdecl *census)(char *, unsigned);
	static BOOL looked;
	char text[400];

	if (frame % 60 != 1)
		return;
	if (!looked) {
		HMODULE wm = GetModuleHandleA("winemetal.dll");

		if (!wm)
			wm = GetModuleHandleA("winemetal32.dll");
		if (wm)
			census = (unsigned(__cdecl *)(char *, unsigned))(void *)GetProcAddress(wm, "RuxnObjectCensus");
		looked = TRUE;
	}
	if (census && census(text, sizeof(text)))
		umd_logf("umd12 frame %u objects: %s", (ULONG64)frame, UMD_S(text));
}

// Times by bucket, over the frames one line covers: a mean hides a frame
// rhythm (BeamNG presented three at a time: two frames 4 to 8 ms after the
// one before, the third 16 ms or more).
static const USHORT gap_edges_100us[] = { 20, 40, 60, 80, 100, 120, 160, 240 };
#define GAP_BUCKETS (sizeof(gap_edges_100us) / sizeof(gap_edges_100us[0]) + 1)
static volatile LONG gap_counts[UMD12_GAPS][GAP_BUCKETS];
static const char *const gap_names[UMD12_GAPS] = {
	[UMD12_GAP_PRESENTS] = "present to present",
	[UMD12_GAP_MARK_DONE] = "a mark to its signal",
	[UMD12_GAP_SIGNALS] = "signal to signal",
	[UMD12_GAP_SIGNAL_CALL] = "inside the kernel's signal call",
	[UMD12_GAP_INNER_DONE] = "a mark to the inner fence reaching it",
};

void umd12_stats_gap(enum umd12_gap kind, UINT us)
{
	UINT b = 0;

	if (!umd12_stats_on)
		return;
	while (b < GAP_BUCKETS - 1 && us >= (UINT)gap_edges_100us[b] * 100)
		b++;
	InterlockedIncrement(&gap_counts[kind][b]);
}

static void say_gaps(LONG frame)
{
	UINT k, b;

	for (k = 0; k < UMD12_GAPS; k++) {
		ULONG64 v[GAP_BUCKETS];

		for (b = 0; b < GAP_BUCKETS; b++)
			v[b] = (ULONG)InterlockedExchange(&gap_counts[k][b], 0);
		umd_logf("umd12 frame %u, %s, ms <2 <4 <6 <8 <10 <12 <16 <24 more: %u %u %u %u %u %u %u %u %u",
			 (ULONG64)frame, UMD_S(gap_names[k]), v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7], v[8]);
	}
}

// At each present: the counts since the last one, then zero.
BOOL umd12_stats_frame(LONG *frame_out)
{
	char line[1024];
	LARGE_INTEGER now;
	LONG frame;
	UINT i, n = 0;
	ULONG64 us = 0;

	*frame_out = 0;
	if (!umd12_stats_on)
		return FALSE;
	frame = umd12_timeline_on ? timeline_frame() : InterlockedIncrement(&frames);
	*frame_out = frame;
	say_objects(frame);
	QueryPerformanceCounter(&now);
	if (last_present.QuadPart && frequency.QuadPart)
		us = (ULONG64)(UINT)MulDiv((int)(now.QuadPart - last_present.QuadPart), 1000000,
					   (int)frequency.QuadPart);
	last_present = now;
	if (us)
		umd12_stats_gap(UMD12_GAP_PRESENTS, (UINT)us);
	if (frame > FIRST_FRAMES && frame % FRAME_EVERY == 0)
		say_gaps(frame);
	if (frame > FIRST_FRAMES && frame % FRAME_EVERY) {
		for (i = 0; i < UMD12_STATS; i++)
			InterlockedExchange(&umd12_stat_counts[i], 0);
		return FALSE;
	}
	for (i = 0; i < UMD12_STATS; i++) {
		ULONG v = (ULONG)InterlockedExchange(&umd12_stat_counts[i], 0);
		const char *s = names[i];
		char digits[12];
		UINT d = 0;

		// Always reset every counter, even if a future field cannot fit.
		if (!v || n >= sizeof(line) - 48)
			continue;
		while (*s && n < sizeof(line) - 24)
			line[n++] = *s++;
		line[n++] = ' ';
		do
			digits[d++] = (char)('0' + v % 10);
		while ((v /= 10) && d < sizeof(digits));
		while (d)
			line[n++] = digits[--d];
		line[n++] = ',';
		line[n++] = ' ';
	}
	line[n] = 0;
	if (umd12_standin_count) {
		umd_logf("umd12 frame %u (%u us since the last): %sstand-in pipelines %u", (ULONG64)frame, us,
			 UMD_S(line), (ULONG64)umd12_standin_count);
		return TRUE;
	}
	umd_logf("umd12 frame %u (%u us since the last): %s", (ULONG64)frame, us, UMD_S(line));
	return TRUE;
}
