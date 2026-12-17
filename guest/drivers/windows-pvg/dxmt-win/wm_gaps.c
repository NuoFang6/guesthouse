// SPDX-License-Identifier: MIT
//
// RUXN_WM_COMPLETED_GAPS=FILE, a diagnostic: where a finished commit is held
// up on its way to the program. Every 2 s it writes to FILE
//
// - the times between two changes of queue 0's completed counter, by
//   length. The host writes that counter into shared memory the moment the
//   device tells it, and a thread here watches it without any interrupt,
//   wait or wake of the guest; beside the user-mode driver's "signal to
//   signal" line (RUXNUMD_FRAME_STATS) it tells a late host from a late
//   guest. The thread spins: it takes one of the guest's processors.
// - how long the calls that carry a completion to the program waited for
//   winemetal's one lock (wm_gaps_lock).
// - in a build with -DWM_LOCK_TIMES (no script here passes it), the
//   functions that held the lock for 2 ms or more.
//
// Without the variable nothing here runs but one test of a flag.

#include "wm_internal.h"

static bool gaps_on;
static char gaps_path[MAX_PATH];
static const unsigned lock_edges_us[8] = { 100, 250, 500, 1000, 2000, 4000, 8000, 16000 };
static volatile LONG lock_waits[3][9];

static unsigned us_between(LARGE_INTEGER from, LARGE_INTEGER to)
{
	LARGE_INTEGER f;

	QueryPerformanceFrequency(&f);
	return (unsigned)((to.QuadPart - from.QuadPart) * 1000000 / f.QuadPart);
}

void wm_gaps_lock(unsigned kind)
{
	LARGE_INTEGER start, now;
	unsigned us, b = 0;

	if (!gaps_on) {
		EnterCriticalSection(&lock);
		return;
	}
	QueryPerformanceCounter(&start);
	EnterCriticalSection(&lock);
	QueryPerformanceCounter(&now);
	us = us_between(start, now);
	while (b < 8 && us >= lock_edges_us[b])
		b++;
	InterlockedIncrement(&lock_waits[kind][b]);
}

#ifdef WM_LOCK_TIMES
// The lock's long holders by the function that let it go: times, ms in all,
// longest. Written under the lock; the sampler reads and clears it without,
// which a diagnostic can bear.
static struct holder { const char *who; unsigned times, us, most_us; } holders[24];
static LARGE_INTEGER held_since;

void wm_lock_enter(CRITICAL_SECTION *l)
{
	(EnterCriticalSection)(l);
	if (gaps_on && l == &lock && l->RecursionCount == 1)
		QueryPerformanceCounter(&held_since);
}

void wm_lock_leave(CRITICAL_SECTION *l, const char *who)
{
	if (gaps_on && l == &lock && l->RecursionCount == 1) {
		LARGE_INTEGER now;
		unsigned us;

		QueryPerformanceCounter(&now);
		us = us_between(held_since, now);
		for (unsigned i = 0; us >= 2000 && i < 24; i++) {
			if (holders[i].who && holders[i].who != who)
				continue;
			holders[i].who = who;
			holders[i].times++;
			holders[i].us += us;
			if (us > holders[i].most_us)
				holders[i].most_us = us;
			break;
		}
	}
	(LeaveCriticalSection)(l);
}
#endif

static void say(HANDLE file, const char *line, int n)
{
	DWORD wrote;

	if (n > 0)
		WriteFile(file, line, (DWORD)n, &wrote, NULL);
}

static DWORD WINAPI gaps_thread(void *arg)
{
	static const unsigned edges_100us[8] = { 20, 40, 60, 80, 100, 120, 160, 240 };
	static const char *const what[3] = { "a fence's value read", "an event bound",
					     "a command buffer waited for or asked" };
	unsigned long counts[9] = {0}, changes = 0, commits = 0;
	LARGE_INTEGER last = {0}, said, now;
	uint64_t seen = 0;
	char line[240];
	HANDLE file = CreateFileA(gaps_path, FILE_APPEND_DATA, FILE_SHARE_READ, NULL, OPEN_ALWAYS,
				  FILE_ATTRIBUTE_NORMAL, NULL);

	(void)arg;
	if (file == INVALID_HANDLE_VALUE)
		return 0;
	QueryPerformanceCounter(&said);
	for (;;) {
		uint64_t v = wm_kosm_completed();

		QueryPerformanceCounter(&now);
		if (v != seen) {
			if (seen) {
				unsigned us = us_between(last, now), b = 0;

				while (b < 8 && us >= edges_100us[b] * 100)
					b++;
				counts[b]++;
				changes++;
				commits += (unsigned long)(v - seen);
			}
			seen = v;
			last = now;
		}
		if (us_between(said, now) < 2000000) {
			YieldProcessor();
			continue;
		}
		said = now;
		if (!changes)
			continue;
		say(file, line, snprintf(line, sizeof(line),
					 "completed %llu: %lu changes for %lu commits in 2 s; ms between changes "
					 "<2 <4 <6 <8 <10 <12 <16 <24 more: %lu %lu %lu %lu %lu %lu %lu %lu %lu\r\n",
					 (unsigned long long)seen, changes, commits, counts[0], counts[1], counts[2],
					 counts[3], counts[4], counts[5], counts[6], counts[7], counts[8]));
		for (unsigned k = 0; k < 3; k++) {
			long c[9];

			for (unsigned b = 0; b < 9; b++)
				c[b] = InterlockedExchange(&lock_waits[k][b], 0);
			say(file, line, snprintf(line, sizeof(line),
						 "  the lock taken for %s; ms <0.1 <0.25 <0.5 <1 <2 <4 <8 <16 more: "
						 "%ld %ld %ld %ld %ld %ld %ld %ld %ld\r\n",
						 what[k], c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7], c[8]));
		}
#ifdef WM_LOCK_TIMES
		for (unsigned i = 0; i < 24 && holders[i].who; i++) {
			if (holders[i].times)
				say(file, line, snprintf(line, sizeof(line),
							 "  lock held 2 ms or more by %s: %u times, %u ms, most %u ms\r\n",
							 holders[i].who, holders[i].times, holders[i].us / 1000,
							 holders[i].most_us / 1000));
			holders[i].times = holders[i].us = holders[i].most_us = 0;
		}
#endif
		memset(counts, 0, sizeof(counts));
		changes = commits = 0;
	}
}

// From DllMain, after the lock is made.
void wm_gaps_start(void)
{
	DWORD n = GetEnvironmentVariableA("RUXN_WM_COMPLETED_GAPS", gaps_path, sizeof(gaps_path));
	HANDLE t;

	if (!n || n >= sizeof(gaps_path))
		return;
	gaps_on = true;
	t = CreateThread(NULL, 0, gaps_thread, NULL, 0, NULL);
	if (t)
		CloseHandle(t);
}
