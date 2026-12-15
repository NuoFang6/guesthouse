/* SPDX-License-Identifier: MIT */
/* One picture per drawing process and API, published by the guest monitor.
 * The only probe with the overlay off is a word in the feed's hot cache
 * line. A dead publisher's heartbeat expires after three seconds.
 */
#ifndef KOSM_MONITOR_OVERLAY_H
#define KOSM_MONITOR_OVERLAY_H

#include "kosm_monitor_feed.h"

#define KOSM_OVERLAY_MAGIC 0x31444c4fu /* OLD1 */
#define KOSM_OVERLAY_WIDTH 320u
#define KOSM_OVERLAY_HEIGHT 160u
#define KOSM_OVERLAY_BYTES (4u * KOSM_OVERLAY_WIDTH * KOSM_OVERLAY_HEIGHT)

struct kosm_overlay_header {
	uint32_t sequence; /* nonzero and even when complete */
	uint32_t magic, visible, corner; /* bit 0 right, bit 1 bottom */
	uint32_t width, height, stride, bytes;
};

struct kosm_overlay_picture {
	uint32_t x, y, width, height, stride;
	uint8_t pixels[KOSM_OVERLAY_BYTES]; /* opaque BGRA8 */
};

_Static_assert(sizeof(struct kosm_overlay_header) == 32, "overlay");

#ifdef KOSM_FEED_WRITER
static inline int kosm_overlay_active(const struct kosm_feed *feed)
{
	uint32_t stamp = feed ? __atomic_load_n(&feed->overlay_ms, __ATOMIC_ACQUIRE) : 0;
	uint32_t now;

	if (!stamp)
		return 0;
#if defined(_WIN32)
	now = (uint32_t)GetTickCount64();
#else
	now = (uint32_t)(kosm_feed_now() / 1000000);
#endif
	return now - stamp < 3000u;
}

/* h is a private copy. Bound every factor before multiplication, subtract
 * only after testing the extents. A small target loses the margin first. */
static inline int kosm_overlay_layout(struct kosm_overlay_picture *pic,
				     const struct kosm_overlay_header *h, uint32_t width, uint32_t height)
{
	uint32_t dx, dy;

	if (!h->sequence || (h->sequence & 1) || h->magic != KOSM_OVERLAY_MAGIC ||
	    h->visible != 1 || h->corner > 3 ||
	    !h->width || h->width > KOSM_OVERLAY_WIDTH || h->width > width ||
	    !h->height || h->height > KOSM_OVERLAY_HEIGHT || h->height > height ||
	    h->stride < h->width * 4 || h->stride > KOSM_OVERLAY_WIDTH * 4 ||
	    (h->stride & 3) || h->bytes != h->height * h->stride)
		return 0;
	dx = width - h->width;
	dy = height - h->height;
	pic->x = dx < 24 ? dx / 2 : (h->corner & 1) ? dx - 12 : 12;
	pic->y = dy < 24 ? dy / 2 : (h->corner & 2) ? dy - 12 : 12;
	pic->width = h->width;
	pic->height = h->height;
	pic->stride = h->stride;
	return 1;
}

static inline void kosm_overlay_free(struct kosm_overlay_picture *pic)
{
#if defined(_WIN32)
	if (pic)
		HeapFree(GetProcessHeap(), 0, pic);
#else
	free(pic);
#endif
}

#if defined(_WIN32)
static inline struct kosm_overlay_picture *
kosm_overlay_read(const struct kosm_feed *feed, uint32_t width, uint32_t height)
{
	static const WCHAR prefix[] = L"Local\\KosmodromOverlay-";
	WCHAR name[64], *at = name;
	HANDLE section;
	const struct kosm_overlay_header *map;
	struct kosm_overlay_header h;
	struct kosm_overlay_picture *pic = NULL;
	uint32_t i, seq;

	if (!kosm_overlay_active(feed))
		return NULL;
	for (i = 0; prefix[i]; ++i)
		*at++ = prefix[i];
	at = kosm_feed_number(at, feed->pid);
	*at++ = L'-';
	at = kosm_feed_number(at, feed->api);
	*at = 0;
	section = OpenFileMappingW(FILE_MAP_READ, FALSE, name);
	if (!section)
		return NULL;
	map = (const struct kosm_overlay_header *)MapViewOfFile(section, FILE_MAP_READ, 0, 0,
							      sizeof(h) + KOSM_OVERLAY_BYTES);
	CloseHandle(section);
	if (!map)
		return NULL;
	seq = __atomic_load_n(&map->sequence, __ATOMIC_ACQUIRE);
	if (seq && !(seq & 1)) {
		h = *map;
		pic = (struct kosm_overlay_picture *)HeapAlloc(GetProcessHeap(), 0, sizeof(*pic));
		if (pic && h.sequence == seq && kosm_overlay_layout(pic, &h, width, height)) {
			const uint8_t *src = (const uint8_t *)(map + 1);

			for (i = 0; i < h.bytes; ++i)
				pic->pixels[i] = src[i];
			__atomic_thread_fence(__ATOMIC_ACQUIRE);
			if (__atomic_load_n(&map->sequence, __ATOMIC_RELAXED) == seq) {
				UnmapViewOfFile(map);
				return pic;
			}
		}
		kosm_overlay_free(pic);
	}
	UnmapViewOfFile(map);
	return NULL;
}
#else
/* The producer publishes a fresh tmpfs inode by rename. Use bounded reads
 * even so: a file truncated under a mapped reader could deliver SIGBUS. */
static inline struct kosm_overlay_picture *
kosm_overlay_read(const struct kosm_feed *feed, uint32_t width, uint32_t height)
{
	const char *dir;
	char path[512];
	struct stat st;
	struct kosm_overlay_header h;
	struct kosm_overlay_picture *pic = NULL;
	uint32_t end;
	int fd, n;

	if (!kosm_overlay_active(feed))
		return NULL;
	dir = getenv("XDG_RUNTIME_DIR");
	if (!dir || dir[0] != '/')
		return NULL;
	n = snprintf(path, sizeof(path), "%s/kosmodrom/overlay-%u-%u", dir, feed->pid, feed->api);
	if (n < 0 || (size_t)n >= sizeof(path))
		return NULL;
	fd = open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
	if (fd < 0)
		return NULL;
	if (!fstat(fd, &st) && S_ISREG(st.st_mode) && st.st_uid == geteuid() &&
	    pread(fd, &h, sizeof(h), 0) == (ssize_t)sizeof(h) &&
	    h.bytes <= KOSM_OVERLAY_BYTES && st.st_size == (off_t)(sizeof(h) + h.bytes)) {
		pic = (struct kosm_overlay_picture *)malloc(sizeof(*pic));
		if (pic && kosm_overlay_layout(pic, &h, width, height) &&
		    pread(fd, pic->pixels, h.bytes, sizeof(h)) == (ssize_t)h.bytes &&
		    pread(fd, &end, sizeof(end), 0) == (ssize_t)sizeof(end) && end == h.sequence) {
			close(fd);
			return pic;
		}
		kosm_overlay_free(pic);
	}
	close(fd);
	return NULL;
}
#endif
#endif /* KOSM_FEED_WRITER */
#endif
