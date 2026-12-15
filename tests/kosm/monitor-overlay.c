// SPDX-License-Identifier: MIT
// Shared reader contract for both drivers. Run with check-monitor-feed.sh.
#define KOSM_FEED_WRITER
#include "kosm_monitor_overlay.h"
#include <assert.h>
#include <stdio.h>
#include <wchar.h>

static struct kosm_overlay_picture picture;
static const struct kosm_overlay_header good = { 2, KOSM_OVERLAY_MAGIC, 1, 3, 288, 144, 1152, 165888 };

static void bad_layout(void)
{
	struct kosm_overlay_header h;
#define REJECT(field, value) do { h = good; h.field = value; \
	assert(!kosm_overlay_layout(&picture, &h, 1920, 1080)); } while (0)
	REJECT(sequence, 0);
	REJECT(sequence, 3);
	REJECT(magic, 0);
	REJECT(visible, 0);
	REJECT(visible, 2);
	REJECT(corner, 4);
	REJECT(corner, UINT32_MAX);
	REJECT(width, 0);
	REJECT(width, 321);
	REJECT(width, UINT32_MAX);
	REJECT(height, 0);
	REJECT(height, 161);
	REJECT(height, UINT32_MAX);
	REJECT(stride, 1151);
	REJECT(stride, 1153);
	REJECT(stride, 1284);
	REJECT(stride, UINT32_MAX);
	REJECT(bytes, good.bytes - 1);
	REJECT(bytes, good.bytes + 1);
	REJECT(bytes, UINT32_MAX);
#undef REJECT
	assert(!kosm_overlay_layout(&picture, &good, 287, 144));
	assert(!kosm_overlay_layout(&picture, &good, 288, 143));
	assert(kosm_overlay_layout(&picture, &good, 288, 144));
	assert(!picture.x && !picture.y);
	for (uint32_t corner = 0; corner < 4; ++corner) {
		h = good;
		h.corner = corner;
		assert(kosm_overlay_layout(&picture, &h, 800, 600));
		assert(picture.x == ((corner & 1) ? 500u : 12u));
		assert(picture.y == ((corner & 2) ? 444u : 12u));
	}
	h = (struct kosm_overlay_header){ 4, KOSM_OVERLAY_MAGIC, 1, 3, 320, 160, 1280, KOSM_OVERLAY_BYTES };
	assert(kosm_overlay_layout(&picture, &h, UINT32_MAX, UINT32_MAX));
	assert(picture.x + picture.width == UINT32_MAX - 12);
	assert(picture.y + picture.height == UINT32_MAX - 12);
}

#if defined(_WIN32)
// Build with the driver's aarch64-w64-mingw32-clang and run in the test session.
int main(void)
{
	struct kosm_feed *feed = kosm_feed_open(2, "overlay", "Direct3D 11");
	struct kosm_overlay_picture *copy;
	WCHAR name[80];
	DWORD size = sizeof(good) + KOSM_OVERLAY_BYTES;
	struct kosm_overlay_header *map;
	HANDLE section;

	bad_layout();
	assert(feed && !kosm_overlay_active(feed) && !kosm_overlay_active(NULL));
	feed->overlay_ms = (uint32_t)GetTickCount64();
	assert(!kosm_overlay_read(feed, 800, 600));
	swprintf(name, 80, L"Local\\KosmodromOverlay-%u-2", feed->pid);
	section = CreateFileMappingW(INVALID_HANDLE_VALUE, NULL, PAGE_READWRITE, 0, 4096, name);
	assert(section && !kosm_overlay_read(feed, 800, 600));
	CloseHandle(section);
	section = CreateFileMappingW(INVALID_HANDLE_VALUE, NULL, PAGE_READWRITE, 0, size, name);
	assert(section);
	map = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, size);
	assert(map);
	*map = good;
	map->sequence = 3;
	assert(!kosm_overlay_read(feed, 800, 600));
	map->bytes = UINT32_MAX;
	map->sequence = 4;
	assert(!kosm_overlay_read(feed, 800, 600));
	*map = good;
	((char *)(map + 1))[map->bytes - 1] = 'X';
	copy = kosm_overlay_read(feed, 800, 600);
	assert(copy && copy->pixels[good.bytes - 1] == 'X');
	UnmapViewOfFile(map);
	CloseHandle(section);
	assert(copy->pixels[good.bytes - 1] == 'X');
	kosm_overlay_free(copy);
	feed->overlay_ms -= 4000;
	assert(!kosm_overlay_active(feed));
	puts("Windows overlay: bounds, corners, missing, short, oversized, busy, stable copy, expiry ok");
	return 0;
}
#else
int main(void)
{
	struct kosm_feed *feed = kosm_feed_open(1, "overlay", "Vulkan");
	struct kosm_overlay_picture *copy;
	struct kosm_overlay_header h = good;
	char path[1024];
	int fd;

	bad_layout();
	assert(feed && !kosm_overlay_active(feed) && !kosm_overlay_active(NULL));
	feed->overlay_ms = (uint32_t)(kosm_feed_now() / 1000000);
	assert(!kosm_overlay_read(feed, 800, 600)); // no file
	snprintf(path, sizeof(path), "%s/kosmodrom/overlay-%u-1", getenv("XDG_RUNTIME_DIR"), feed->pid);
	fd = open(path, O_RDWR | O_CREAT | O_EXCL, 0600);
	assert(fd >= 0);
	assert(write(fd, &h, sizeof(h) - 1) == sizeof(h) - 1);
	assert(!kosm_overlay_read(feed, 800, 600));
	assert(pwrite(fd, &h, sizeof(h), 0) == sizeof(h));
	assert(ftruncate(fd, sizeof(h) + h.bytes - 1) == 0);
	assert(!kosm_overlay_read(feed, 800, 600));
	assert(ftruncate(fd, sizeof(h) + h.bytes + 1) == 0);
	assert(!kosm_overlay_read(feed, 800, 600));
	assert(ftruncate(fd, sizeof(h) + h.bytes) == 0);
	h.sequence++;
	assert(pwrite(fd, &h, sizeof(h), 0) == sizeof(h));
	assert(!kosm_overlay_read(feed, 800, 600)); // writer busy
	h.sequence++;
	assert(pwrite(fd, &h, sizeof(h), 0) == sizeof(h));
	assert(pwrite(fd, "X", 1, sizeof(h) + h.bytes - 1) == 1);
	copy = kosm_overlay_read(feed, 800, 600);
	assert(copy && copy->pixels[h.bytes - 1] == 'X');
	assert(ftruncate(fd, 0) == 0);
	assert(copy->pixels[h.bytes - 1] == 'X'); // stable private copy
	kosm_overlay_free(copy);
	close(fd);
	feed->overlay_ms -= 4000;
	assert(!kosm_overlay_active(feed));
	puts("overlay: bounds, corners, missing, short, oversized, busy, stable copy, expiry ok");
	return 0;
}
#endif
