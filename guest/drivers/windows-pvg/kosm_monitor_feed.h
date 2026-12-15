/* SPDX-License-Identifier: MIT */
/*
 * What a drawing process tells Kosmodrom's monitor (the Monitor page of
 * guest/linux/kosm-panel): one small record a process and API, written by the
 * guest's user-mode driver except for overlay_ms (the monitor's). No call
 * leaves the process for it: the record is shared memory, and a shown picture
 * costs one read of the clock and two stores.
 *
 *   Linux:   the file $XDG_RUNTIME_DIR/kosmodrom/feed-PID-API (tmpfs), 0600
 *   Windows: the section Local\KosmodromFeed-PID-API of the session
 *
 * A process whose environment has KOSM_MONITOR=0 writes none.
 *
 * The layout is little-endian and fixed; `version` grows when a field is
 * added in the reserved words, and a reader takes the fields of the versions
 * it knows. The same header is copied into Mesa (src/kosmickrisp/vulkan);
 * guest/linux/kosm-panel/src/monitor/feed.rs reads it by these offsets.
 *
 * How a picture is recorded: the time goes into ring[frames % ring_len], then
 * `frames` grows by one. A reader reads `frames` (f1), copies the ring, reads
 * `frames` again (f2): the pictures n with f2 + 1 - ring_len <= n < f1 are
 * whole in its copy.
 */
#ifndef KOSM_MONITOR_FEED_H
#define KOSM_MONITOR_FEED_H

#include <stddef.h>
#include <stdint.h>

#define KOSM_FEED_MAGIC   0x4445464bu /* "KFED" */
#define KOSM_FEED_VERSION 1u
#define KOSM_FEED_RING    1024u
#define KOSM_FEED_NOTES   32u

/* kosm_feed.api */
#define KOSM_FEED_API_VULKAN 1u
#define KOSM_FEED_API_D3D11  2u /* Direct3D 10 and 11 */
#define KOSM_FEED_API_D3D12  3u
#define KOSM_FEED_API_OPENGL 4u
#define KOSM_FEED_API_D3D9   5u
#define KOSM_FEED_API_LAST   5u

/* kosm_feed.arch: what the driver in this process was built for */
#define KOSM_FEED_ARCH_ARM64   1u
#define KOSM_FEED_ARCH_X86_64  2u
#define KOSM_FEED_ARCH_X86     3u
#define KOSM_FEED_ARCH_ARM64EC 4u

/* kosm_feed_note.kind */
#define KOSM_FEED_NOTE_UNIMPLEMENTED 1u /* a call the driver has no code for */
#define KOSM_FEED_NOTE_REFUSED       2u /* a capability asked for and answered with no */
#define KOSM_FEED_NOTE_FALLBACK      3u /* done another, slower or lesser way */

struct kosm_feed_note {
	uint32_t kind;
	uint32_t count;   /* times seen */
	char name[56];    /* ASCII, ends with a 0 */
};

struct kosm_feed {
	uint32_t magic;          /*   0: KOSM_FEED_MAGIC, stored last */
	uint32_t version;        /*   4 */
	uint32_t size;           /*   8: bytes of the whole record */
	uint32_t ring_len;       /*  12 */
	uint32_t pid;            /*  16 */
	uint32_t api;            /*  20: KOSM_FEED_API_* */
	uint32_t arch;           /*  24: KOSM_FEED_ARCH_* */
	uint32_t notes_len;      /*  28 */
	uint64_t clock_hz;       /*  32: ticks a second of the times here */
	uint64_t opened;         /*  40: the clock when the record was made */
	char driver[32];         /*  48: the driver's name and version, as it calls itself */
	char api_detail[32];     /*  80: e.g. "feature level 12_1", "Vulkan 1.4" */
	uint32_t width, height;  /* 112: the last shown picture's size, 0 unknown */
	uint32_t present_mode;   /* 120: sync interval + 1 (Direct3D), VkPresentModeKHR + 1 (Vulkan), 0 unknown */
	uint32_t notes_used;     /* 124: notes[0 .. notes_used) are whole */
	uint64_t frames;         /* 128: pictures shown so far */
	uint32_t writer_lock;    /* 136: the writing process's own */
	uint32_t overlay_ms;     /* 140: optional overlay heartbeat, 0 off (kosm_monitor_overlay.h) */
	uint64_t reserved[14];   /* 144 */
	struct kosm_feed_note notes[KOSM_FEED_NOTES]; /* 256 */
	uint64_t ring[KOSM_FEED_RING];                /* 2304 */
};

_Static_assert(offsetof(struct kosm_feed, clock_hz) == 32, "feed");
_Static_assert(offsetof(struct kosm_feed, driver) == 48, "feed");
_Static_assert(offsetof(struct kosm_feed, width) == 112, "feed");
_Static_assert(offsetof(struct kosm_feed, frames) == 128, "feed");
_Static_assert(offsetof(struct kosm_feed, overlay_ms) == 140, "feed");
_Static_assert(offsetof(struct kosm_feed, notes) == 256, "feed");
_Static_assert(offsetof(struct kosm_feed, ring) == 2304, "feed");
_Static_assert(sizeof(struct kosm_feed) == 10496, "feed");

/*
 * The writer, for the drivers: kosm_feed_open once a process and API (NULL
 * when there is none to write; every call below takes NULL), kosm_feed_shown
 * at each present, kosm_feed_note where a call is not there or a query is
 * refused. Define KOSM_FEED_WRITER before including this in the one file of a
 * driver that writes.
 */
#ifdef KOSM_FEED_WRITER

#if defined(_WIN32)
#include <windows.h>
#else
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#endif

static inline uint32_t kosm_feed_arch(void)
{
#if defined(_M_ARM64EC) || defined(__arm64ec__)
	return KOSM_FEED_ARCH_ARM64EC;
#elif defined(__aarch64__) || defined(_M_ARM64)
	return KOSM_FEED_ARCH_ARM64;
#elif defined(__x86_64__) || defined(_M_X64)
	return KOSM_FEED_ARCH_X86_64;
#elif defined(__i386__) || defined(_M_IX86)
	return KOSM_FEED_ARCH_X86;
#else
	return 0;
#endif
}

static inline void kosm_feed_text(char *to, size_t room, const char *from)
{
	size_t i = 0;

	for (; from && from[i] && i + 1 < room; ++i)
		to[i] = from[i] >= 0x20 && from[i] < 0x7f ? from[i] : '?';
	for (; i < room; ++i)
		to[i] = 0;
}

static inline uint64_t kosm_feed_now(void)
{
#if defined(_WIN32)
	LARGE_INTEGER now;

	QueryPerformanceCounter(&now);
	return (uint64_t)now.QuadPart;
#else
	struct timespec now;

	clock_gettime(CLOCK_MONOTONIC, &now);
	return (uint64_t)now.tv_sec * 1000000000ull + (uint64_t)now.tv_nsec;
#endif
}

static inline void kosm_feed_lock(struct kosm_feed *feed)
{
	while (__atomic_exchange_n(&feed->writer_lock, 1u, __ATOMIC_ACQUIRE)) {
#if defined(_WIN32)
		YieldProcessor();
#endif
	}
}

static inline void kosm_feed_unlock(struct kosm_feed *feed)
{
	__atomic_store_n(&feed->writer_lock, 0u, __ATOMIC_RELEASE);
}

#if defined(_WIN32)
static inline WCHAR *kosm_feed_number(WCHAR *at, uint32_t value)
{
	WCHAR digits[10];
	int n = 0;

	do {
		digits[n++] = (WCHAR)(L'0' + value % 10);
		value /= 10;
	} while (value);
	while (n)
		*at++ = digits[--n];
	return at;
}

static inline struct kosm_feed *kosm_feed_map(uint32_t pid, uint32_t api)
{
	static const WCHAR prefix[] = L"Local\\KosmodromFeed-";
	WCHAR name[64], off[4], *at = name;
	HANDLE section;
	size_t i;

	if (GetEnvironmentVariableW(L"KOSM_MONITOR", off, 4) == 1 && off[0] == L'0')
		return NULL;
	for (i = 0; prefix[i]; ++i)
		*at++ = prefix[i];
	at = kosm_feed_number(at, pid);
	*at++ = L'-';
	at = kosm_feed_number(at, api);
	*at = 0;
	/* The section lives as long as this process holds it: the handle is never closed. */
	section = CreateFileMappingW(INVALID_HANDLE_VALUE, NULL, PAGE_READWRITE, 0, sizeof(struct kosm_feed), name);
	if (!section)
		return NULL;
	return (struct kosm_feed *)MapViewOfFile(section, FILE_MAP_ALL_ACCESS, 0, 0, sizeof(struct kosm_feed));
}
#else
static inline struct kosm_feed *kosm_feed_map(uint32_t pid, uint32_t api)
{
	const char *dir = getenv("XDG_RUNTIME_DIR"), *off = getenv("KOSM_MONITOR");
	char path[512];
	void *map;
	int fd;

	if (!dir || dir[0] != '/' || (off && off[0] == '0' && !off[1]))
		return NULL;
	if (snprintf(path, sizeof(path), "%s/kosmodrom", dir) >= (int)sizeof(path))
		return NULL;
	mkdir(path, 0700);
	if (snprintf(path, sizeof(path), "%s/kosmodrom/feed-%u-%u", dir, pid, api) >= (int)sizeof(path))
		return NULL;
	/* The file may be this process's own, made by an earlier open: then that record goes on. */
	fd = open(path, O_RDWR | O_CLOEXEC | O_NOFOLLOW);
	if (fd >= 0) {
		struct stat is;
		const struct kosm_feed *own;

		map = MAP_FAILED;
		if (!fstat(fd, &is) && is.st_size == (off_t)sizeof(struct kosm_feed))
			map = mmap(NULL, sizeof(struct kosm_feed), PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
		close(fd);
		own = (const struct kosm_feed *)map;
		if (map != MAP_FAILED && own->magic == KOSM_FEED_MAGIC && own->pid == pid && own->api == api)
			return (struct kosm_feed *)map;
		if (map != MAP_FAILED)
			munmap(map, sizeof(struct kosm_feed));
		/* A process of this number left it behind: a new record in its place. */
		unlink(path);
	}
	fd = open(path, O_RDWR | O_CREAT | O_EXCL | O_CLOEXEC | O_NOFOLLOW, 0600);
	if (fd < 0)
		return NULL;
	if (ftruncate(fd, sizeof(struct kosm_feed))) {
		close(fd);
		unlink(path);
		return NULL;
	}
	map = mmap(NULL, sizeof(struct kosm_feed), PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
	close(fd);
	return map == MAP_FAILED ? NULL : (struct kosm_feed *)map;
}
#endif

static inline struct kosm_feed *kosm_feed_open(uint32_t api, const char *driver, const char *api_detail)
{
#if defined(_WIN32)
	uint32_t pid = GetCurrentProcessId();
	LARGE_INTEGER hz;
#else
	uint32_t pid = (uint32_t)getpid();
#endif
	struct kosm_feed *feed = kosm_feed_map(pid, api);

	if (!feed)
		return NULL;
	if (__atomic_load_n(&feed->magic, __ATOMIC_ACQUIRE) == KOSM_FEED_MAGIC && feed->pid == pid)
		return feed; /* this process's own, opened before (a second device) */
	feed->version = KOSM_FEED_VERSION;
	feed->size = sizeof(*feed);
	feed->ring_len = KOSM_FEED_RING;
	feed->pid = pid;
	feed->api = api;
	feed->arch = kosm_feed_arch();
	feed->notes_len = KOSM_FEED_NOTES;
#if defined(_WIN32)
	QueryPerformanceFrequency(&hz);
	feed->clock_hz = (uint64_t)hz.QuadPart;
#else
	feed->clock_hz = 1000000000ull;
#endif
	feed->opened = kosm_feed_now();
	kosm_feed_text(feed->driver, sizeof(feed->driver), driver);
	kosm_feed_text(feed->api_detail, sizeof(feed->api_detail), api_detail);
	__atomic_store_n(&feed->magic, KOSM_FEED_MAGIC, __ATOMIC_RELEASE);
	return feed;
}

/* A picture was handed over to be shown. width and height 0: not known here. */
static inline void kosm_feed_shown(struct kosm_feed *feed, uint32_t width, uint32_t height, uint32_t present_mode)
{
	uint64_t now, n;

	if (!feed)
		return;
	now = kosm_feed_now();
	kosm_feed_lock(feed);
	n = feed->frames;
	feed->ring[n % KOSM_FEED_RING] = now;
	if (width && height) {
		feed->width = width;
		feed->height = height;
	}
	feed->present_mode = present_mode;
	__atomic_store_n(&feed->frames, n + 1, __ATOMIC_RELEASE);
	kosm_feed_unlock(feed);
}

/* Something the program asked for that the driver does not do, by its name. */
static inline void kosm_feed_note(struct kosm_feed *feed, uint32_t kind, const char *name)
{
	char text[sizeof(feed->notes[0].name)];
	uint32_t i, used;

	if (!feed)
		return;
	kosm_feed_text(text, sizeof(text), name);
	kosm_feed_lock(feed);
	used = feed->notes_used;
	for (i = 0; i < used; ++i) {
		struct kosm_feed_note *note = &feed->notes[i];
		size_t k = 0;

		while (k < sizeof(text) && note->name[k] == text[k] && text[k])
			++k;
		if (note->kind == kind && k < sizeof(text) && note->name[k] == text[k]) {
			__atomic_store_n(&note->count, note->count + 1, __ATOMIC_RELAXED);
			kosm_feed_unlock(feed);
			return;
		}
	}
	if (used < KOSM_FEED_NOTES) {
		struct kosm_feed_note *note = &feed->notes[used];
		size_t k;

		note->kind = kind;
		note->count = 1;
		for (k = 0; k < sizeof(text); ++k)
			note->name[k] = text[k];
		__atomic_store_n(&feed->notes_used, used + 1, __ATOMIC_RELEASE);
	}
	kosm_feed_unlock(feed);
}

#endif /* KOSM_FEED_WRITER */
#endif /* KOSM_MONITOR_FEED_H */
