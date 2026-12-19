// SPDX-License-Identifier: MIT
//
// Cross-process per-surface reader-writer lock backed by Local\RuxnSurfSync
// (umd_surfsync.h). Opt out with RUXNUMD_SURFSYNC=0 for A/B diagnostics.

#include "umd.h"
#include "umd_surfsync.h"
#include <sddl.h>
#include <stddef.h>

#define SURFSYNC_MAGIC		0x53465352u	// "RSFS"
#define SURFSYNC_VERSION	1u
#define SURFSYNC_SLOTS		128u
#define SURFSYNC_READ_MASK	0x0000FFFFL
#define SURFSYNC_WRITE_MASK	0x7FFF0000L
#define SURFSYNC_WRITE_ONE	0x00010000L
#define SURFSYNC_RECLAIM_MS	2000u

struct surfsync_slot {
	volatile LONG64 token;		//  0: surface_token (0 = unused)
	volatile LONG state;		//  8: bits 0..15 readers, bits 16..30 writers
	volatile LONG read_pid;		// 12: last reader PID
	volatile LONG write_pid;	// 16: last writer PID
	volatile ULONG read_ms;		// 20: GetTickCount() of last read_begin
	volatile ULONG write_ms;	// 24: GetTickCount() of last write_begin
	volatile ULONG last_ms;		// 28: GetTickCount() of last release
	ULONG reserved[8];		// 32..63: cache-line pad
};

struct surfsync_table {
	volatile ULONG magic;		//  0
	ULONG version;			//  4
	volatile LONG read_begins;	//  8
	volatile LONG read_waits;	// 12
	volatile LONG write_begins;	// 16
	volatile LONG write_waits;	// 20
	volatile LONG timeouts;		// 24
	volatile LONG stale_clears;	// 28
	ULONG reserved[8];		// 32..63
	struct surfsync_slot slots[SURFSYNC_SLOTS];
};

_Static_assert(sizeof(struct surfsync_slot) == 64, "surfsync_slot size");
_Static_assert(offsetof(struct surfsync_table, slots) == 64, "surfsync_table layout");

static INIT_ONCE sync_once = INIT_ONCE_STATIC_INIT;
static struct surfsync_table *sync_table;
static LONG sync_ready;
static LONG64 sync_spin_ticks;		// ~1 ms of Yield/SwitchToThread
static LONG64 sync_timeout_ticks;	// ~62 ms bounded wait
static LONG sync_my_pid;

static HANDLE open_or_create_section(const WCHAR *name, BOOL *created)
{
	// Allow Everyone and AppContainer (UWP/Edge) full access, and set a Low
	// Mandatory Integrity Label so Medium/Low-IL apps can map a section
	// created by High/System-IL dwm.exe.
	static const WCHAR sddl[] = L"D:(A;;GA;;;WD)(A;;GA;;;AC)S:(ML;;NW;;;LW)";
	PSECURITY_DESCRIPTOR sd = NULL;
	SECURITY_ATTRIBUTES sa;
	HANDLE h = NULL;
	DWORD err = 0;

	*created = FALSE;
	if (ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl, SDDL_REVISION_1, &sd, NULL)) {
		sa.nLength = sizeof(sa);
		sa.lpSecurityDescriptor = sd;
		sa.bInheritHandle = FALSE;
		h = CreateFileMappingW(INVALID_HANDLE_VALUE, &sa, PAGE_READWRITE, 0,
				       (DWORD)sizeof(struct surfsync_table), name);
		err = GetLastError();
		LocalFree(sd);
	}
	if (!h) {
		h = OpenFileMappingW(FILE_MAP_ALL_ACCESS, FALSE, name);
		err = h ? ERROR_ALREADY_EXISTS : GetLastError();
	}
	if (!h) {
		SECURITY_DESCRIPTOR fallback;

		if (InitializeSecurityDescriptor(&fallback, SECURITY_DESCRIPTOR_REVISION) &&
		    SetSecurityDescriptorDacl(&fallback, TRUE, NULL, FALSE)) {
			sa.nLength = sizeof(sa);
			sa.lpSecurityDescriptor = &fallback;
			sa.bInheritHandle = FALSE;
			h = CreateFileMappingW(INVALID_HANDLE_VALUE, &sa, PAGE_READWRITE, 0,
					       (DWORD)sizeof(struct surfsync_table), name);
			err = GetLastError();
		}
	}
	if (!h) {
		umd_logf("umd surfsync: section open/create failed err=%u pid=%u",
			 (ULONG64)err, (ULONG64)GetCurrentProcessId());
		return NULL;
	}
	*created = (err != ERROR_ALREADY_EXISTS);
	return h;
}

static BOOL CALLBACK init_table(INIT_ONCE *once, void *arg, void **context)
{
	char env[4];
	LARGE_INTEGER freq;
	HANDLE section;
	struct surfsync_table *t;
	BOOL created = FALSE;

	UNREFERENCED_PARAMETER(once);
	UNREFERENCED_PARAMETER(arg);
	UNREFERENCED_PARAMETER(context);
	if (GetEnvironmentVariableA("RUXNUMD_SURFSYNC", env, sizeof(env)) == 1 && env[0] == '0') {
		__atomic_store_n(&sync_ready, 1, __ATOMIC_RELEASE);
		return TRUE;
	}
	sync_my_pid = (LONG)GetCurrentProcessId();
	QueryPerformanceFrequency(&freq);
	// Bit shifts keep 32-bit x86 free of 64-bit CRT division helpers.
	sync_spin_ticks = freq.QuadPart >> 10;		// ~0.98 ms
	sync_timeout_ticks = freq.QuadPart >> 4;	// ~62.5 ms
	if (sync_spin_ticks < 1)
		sync_spin_ticks = 1;
	if (sync_timeout_ticks < 1)
		sync_timeout_ticks = 1;

	section = open_or_create_section(L"Local\\RuxnSurfSync", &created);
	if (!section) {
		__atomic_store_n(&sync_ready, 1, __ATOMIC_RELEASE);
		return TRUE;
	}
	t = (struct surfsync_table *)MapViewOfFile(section, FILE_MAP_ALL_ACCESS, 0, 0,
						   sizeof(struct surfsync_table));
	if (!t) {
		umd_logf("umd surfsync: MapViewOfFile failed err=%u pid=%u",
			 (ULONG64)GetLastError(), (ULONG64)(ULONG)sync_my_pid);
		CloseHandle(section);
		__atomic_store_n(&sync_ready, 1, __ATOMIC_RELEASE);
		return TRUE;
	}
	// Keep the section handle open for the lifetime of the process so the
	// named object stays alive while any process maps it.
	if (__atomic_load_n(&t->magic, __ATOMIC_ACQUIRE) != SURFSYNC_MAGIC) {
		t->version = SURFSYNC_VERSION;
		__atomic_store_n(&t->magic, SURFSYNC_MAGIC, __ATOMIC_RELEASE);
	}
	sync_table = t;
	umd_logf("umd surfsync: active pid=%u created=%u reads=%u writes=%u rwait=%u wwait=%u",
		 (ULONG64)(ULONG)sync_my_pid, (ULONG64)created,
		 (ULONG64)(ULONG)t->read_begins, (ULONG64)(ULONG)t->write_begins,
		 (ULONG64)(ULONG)t->read_waits, (ULONG64)(ULONG)t->write_waits);
	__atomic_store_n(&sync_ready, 1, __ATOMIC_RELEASE);
	return TRUE;
}

static struct surfsync_table *table_get(void)
{
	if (!__atomic_load_n(&sync_ready, __ATOMIC_ACQUIRE))
		InitOnceExecuteOnce(&sync_once, init_table, NULL, NULL);
	return sync_table;
}

static UINT hash_token(ULONG64 token)
{
	return (UINT)((token ^ (token >> 16) ^ (token >> 32)) & (SURFSYNC_SLOTS - 1));
}

static struct surfsync_slot *find_slot(struct surfsync_table *t, ULONG64 token, BOOL create)
{
	UINT start = hash_token(token), i;
	DWORD now;

	for (i = 0; i < SURFSYNC_SLOTS; i++) {
		struct surfsync_slot *s = &t->slots[(start + i) & (SURFSYNC_SLOTS - 1)];

		if ((ULONG64)InterlockedCompareExchange64(&s->token, 0, 0) == token)
			return s;
	}
	if (!create)
		return NULL;
	now = GetTickCount();
	for (i = 0; i < SURFSYNC_SLOTS; i++) {
		struct surfsync_slot *s = &t->slots[(start + i) & (SURFSYNC_SLOTS - 1)];
		LONG64 cur = InterlockedCompareExchange64(&s->token, 0, 0);

		if (cur == (LONG64)token)
			return s;
		if (cur == 0) {
			if (InterlockedCompareExchange64(&s->token, (LONG64)token, 0) == 0) {
				s->last_ms = now ? now : 1;
				return s;
			}
			if ((ULONG64)InterlockedCompareExchange64(&s->token, 0, 0) == token)
				return s;
		} else if (InterlockedCompareExchange(&s->state, 0, 0) == 0 &&
			   s->last_ms != 0 && (DWORD)(now - s->last_ms) >= SURFSYNC_RECLAIM_MS) {
			if (InterlockedCompareExchange64(&s->token, (LONG64)token, cur) == cur) {
				s->last_ms = now ? now : 1;
				return s;
			}
		}
	}
	return NULL;
}

// Returns TRUE only when the process is known to have exited. ACCESS_DENIED
// (e.g. a Medium-IL game probing High-IL dwm.exe) means the process is alive.
static BOOL process_dead(LONG pid)
{
	HANDLE h;
	DWORD code = 0;
	BOOL dead = FALSE;

	if (pid <= 0)
		return TRUE;
	h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, (DWORD)pid);
	if (!h)
		return GetLastError() == ERROR_INVALID_PARAMETER;
	if (GetExitCodeProcess(h, &code) && code != STILL_ACTIVE)
		dead = TRUE;
	CloseHandle(h);
	return dead;
}

static LONG64 qpc_now(void)
{
	LARGE_INTEGER q;

	QueryPerformanceCounter(&q);
	return q.QuadPart;
}

static void wait_pause(LONG64 start, UINT *spins)
{
	if (*spins < 64) {
		(*spins)++;
		YieldProcessor();
	} else if (qpc_now() - start < sync_spin_ticks) {
		SwitchToThread();
	} else {
		Sleep(1);
	}
}

static void dec_readers(struct surfsync_slot *s)
{
	for (;;) {
		LONG cur = InterlockedCompareExchange(&s->state, 0, 0);

		if ((cur & SURFSYNC_READ_MASK) == 0)
			return;
		if (InterlockedCompareExchange(&s->state, cur - 1, cur) == cur) {
			DWORD now = GetTickCount();

			s->last_ms = now ? now : 1;
			return;
		}
	}
}

static void dec_writers(struct surfsync_slot *s)
{
	for (;;) {
		LONG cur = InterlockedCompareExchange(&s->state, 0, 0);

		if ((cur & SURFSYNC_WRITE_MASK) == 0)
			return;
		if (InterlockedCompareExchange(&s->state, cur - SURFSYNC_WRITE_ONE, cur) == cur) {
			DWORD now = GetTickCount();

			s->last_ms = now ? now : 1;
			return;
		}
	}
}

void umd_surfsync_read_begin(ULONG64 token)
{
	struct surfsync_table *t;
	struct surfsync_slot *s;
	LONG64 start = 0;
	UINT spins = 0;
	BOOL waited = FALSE;

	if (!token)
		return;
	t = table_get();
	if (!t)
		return;
retry_slot:
	s = find_slot(t, token, TRUE);
	if (!s)
		return;
	if (!waited)
		InterlockedIncrement(&t->read_begins);
	for (;;) {
		LONG cur = InterlockedCompareExchange(&s->state, 0, 0);
		LONG writers = cur & SURFSYNC_WRITE_MASK;
		LONG readers = cur & SURFSYNC_READ_MASK;

		if (writers == 0 || s->write_pid == sync_my_pid) {
			LONG next = readers < SURFSYNC_READ_MASK ? cur + 1 : cur;

			if (InterlockedCompareExchange(&s->state, next, cur) == cur) {
				if ((ULONG64)InterlockedCompareExchange64(&s->token, 0, 0) != token) {
					dec_readers(s);
					goto retry_slot;
				}
				s->read_pid = sync_my_pid;
				s->read_ms = GetTickCount();
				return;
			}
			continue;
		}
		if (!waited) {
			waited = TRUE;
			start = qpc_now();
			InterlockedIncrement(&t->read_waits);
		}
		if (qpc_now() - start >= sync_timeout_ticks) {
			LONG wpid = s->write_pid;

			if (process_dead(wpid)) {
				LONG cleared = cur & ~SURFSYNC_WRITE_MASK;

				if (InterlockedCompareExchange(&s->state, cleared, cur) == cur) {
					InterlockedIncrement(&t->stale_clears);
					continue;
				}
			}
			// Bounded wait: proceed without altering the live writer's bits.
			if (InterlockedCompareExchange(&s->state,
						       readers < SURFSYNC_READ_MASK ? cur + 1 : cur, cur) == cur) {
				InterlockedIncrement(&t->timeouts);
				s->read_pid = sync_my_pid;
				s->read_ms = GetTickCount();
				return;
			}
			continue;
		}
		wait_pause(start, &spins);
	}
}

void umd_surfsync_read_end(ULONG64 token)
{
	struct surfsync_table *t;
	struct surfsync_slot *s;

	if (!token)
		return;
	t = table_get();
	if (!t)
		return;
	s = find_slot(t, token, FALSE);
	if (!s)
		return;
	dec_readers(s);
}

void umd_surfsync_write_begin(ULONG64 token)
{
	struct surfsync_table *t;
	struct surfsync_slot *s;
	LONG64 start = 0;
	UINT spins = 0;
	BOOL waited = FALSE;

	if (!token)
		return;
	t = table_get();
	if (!t)
		return;
retry_slot:
	s = find_slot(t, token, TRUE);
	if (!s)
		return;
	if (!waited)
		InterlockedIncrement(&t->write_begins);
	for (;;) {
		LONG cur = InterlockedCompareExchange(&s->state, 0, 0);
		LONG readers = cur & SURFSYNC_READ_MASK;
		LONG writers = cur & SURFSYNC_WRITE_MASK;

		if (readers == 0 || s->read_pid == sync_my_pid) {
			LONG next = writers < SURFSYNC_WRITE_MASK ? cur + SURFSYNC_WRITE_ONE : cur;

			if (InterlockedCompareExchange(&s->state, next, cur) == cur) {
				if ((ULONG64)InterlockedCompareExchange64(&s->token, 0, 0) != token) {
					dec_writers(s);
					goto retry_slot;
				}
				s->write_pid = sync_my_pid;
				s->write_ms = GetTickCount();
				return;
			}
			continue;
		}
		if (!waited) {
			waited = TRUE;
			start = qpc_now();
			InterlockedIncrement(&t->write_waits);
		}
		if (qpc_now() - start >= sync_timeout_ticks) {
			LONG rpid = s->read_pid;

			if (process_dead(rpid)) {
				LONG cleared = cur & ~SURFSYNC_READ_MASK;

				if (InterlockedCompareExchange(&s->state, cleared, cur) == cur) {
					InterlockedIncrement(&t->stale_clears);
					continue;
				}
			}
			if (InterlockedCompareExchange(&s->state,
						       writers < SURFSYNC_WRITE_MASK ? cur + SURFSYNC_WRITE_ONE : cur,
						       cur) == cur) {
				InterlockedIncrement(&t->timeouts);
				s->write_pid = sync_my_pid;
				s->write_ms = GetTickCount();
				return;
			}
			continue;
		}
		wait_pause(start, &spins);
	}
}

void umd_surfsync_write_end(ULONG64 token)
{
	struct surfsync_table *t;
	struct surfsync_slot *s;

	if (!token)
		return;
	t = table_get();
	if (!t)
		return;
	s = find_slot(t, token, FALSE);
	if (!s)
		return;
	dec_writers(s);
}

void umd_surfsync_log_stats(const char *who)
{
	struct surfsync_table *t = sync_table;

	if (!t)
		return;
	umd_logf("umd surfsync %s: reads=%u rwait=%u writes=%u wwait=%u timeouts=%u stale=%u",
		 UMD_S(who ? who : ""), (ULONG64)(ULONG)t->read_begins, (ULONG64)(ULONG)t->read_waits,
		 (ULONG64)(ULONG)t->write_begins, (ULONG64)(ULONG)t->write_waits,
		 (ULONG64)(ULONG)t->timeouts, (ULONG64)(ULONG)t->stale_clears);
}
