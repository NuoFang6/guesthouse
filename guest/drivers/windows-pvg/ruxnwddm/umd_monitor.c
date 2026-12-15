// SPDX-License-Identifier: MIT
//
// The monitor feed of ruxnumd.dll: one record a process and API, the
// section Local\KosmodromFeed-PID-API, which the driver alone writes and
// Kosmodrom's Monitor page reads (guest/drivers/windows-pvg/kosm_monitor_feed.h). It is
// opened at the first picture shown or the first note, so a process that
// only asks the adapter makes none. A record that cannot be opened, or a
// process with KOSM_MONITOR=0, is no record: every call after is a load
// and a return. Nothing here logs, touches a file or waits on anything but
// the record's own lock.

#define KOSM_FEED_WRITER
#include "umd.h"
#include "umd_monitor.h"

#ifndef RUXNUMD_VERSION
#define RUXNUMD_VERSION	""
#endif

static struct monitor {
	INIT_ONCE once;
	struct kosm_feed *feed;
	LONG ready;
	UINT interface_version;
} monitors[KOSM_FEED_API_LAST + 1];

static BOOL CALLBACK open_feed(INIT_ONCE *once, void *arg, void **context)
{
	UINT api = (UINT)(ULONG_PTR)arg;
	struct monitor *m = &monitors[api];
	UINT version = __atomic_load_n(&m->interface_version, __ATOMIC_RELAXED);
	char driver[32], detail[32];

	UNREFERENCED_PARAMETER(once);
	UNREFERENCED_PARAMETER(context);
	umd_sformat(driver, sizeof(driver), "ruxnumd %s", UMD_S(RUXNUMD_VERSION));
	detail[0] = 0;
	if (version)
		umd_sformat(detail, sizeof(detail), "DDI %u.%u", (ULONG64)(version >> 16),
			    (ULONG64)(version & 0xffff));
	m->feed = kosm_feed_open(api, driver, detail);
	__atomic_store_n(&m->ready, 1, __ATOMIC_RELEASE);
	return TRUE;
}

static struct kosm_feed *feed_of(UINT api)
{
	struct monitor *m;

	if (!api || api > KOSM_FEED_API_LAST)
		return NULL;
	m = &monitors[api];
	if (!__atomic_load_n(&m->ready, __ATOMIC_ACQUIRE))
		InitOnceExecuteOnce(&m->once, open_feed, (void *)(ULONG_PTR)api, NULL);
	return m->feed;
}

void umd_monitor_device(UINT api, UINT interface_version)
{
	if (api && api <= KOSM_FEED_API_LAST)
		__atomic_store_n(&monitors[api].interface_version, interface_version, __ATOMIC_RELAXED);
}

void umd_monitor_shown(UINT api, UINT width, UINT height, UINT flip_interval)
{
	// The record keeps the sync interval + 1; a tearing present is one
	// at interval 0.
	UINT interval = flip_interval == DXGI_DDI_FLIP_INTERVAL_IMMEDIATE_ALLOW_TEARING ? 0 : flip_interval;

	kosm_feed_shown(feed_of(api), width, height, interval + 1);
}

void umd_monitor_note(UINT api, UINT kind, const char *name)
{
	kosm_feed_note(feed_of(api), kind, name);
}

// Do not open a feed or a mapping here. The first submitted picture
// creates the feed in umd_monitor_shown, as it does without a monitor.
BOOL umd_monitor_active(UINT api)
{
	return __atomic_load_n(&monitors[api].ready, __ATOMIC_ACQUIRE) &&
	       kosm_overlay_active(monitors[api].feed);
}

// Non-zero 8-bit values divided by 255 are normal in both binary32
// and binary16. Rebase the exponent and round the significand.
static USHORT half_channel(BYTE value)
{
	union { float f; UINT bits; } u = { (float)value / 255.0f };

	return value ? (USHORT)((u.bits - (112u << 23) + 4096u) >> 13) : 0;
}

static UINT ten_channel(BYTE value)
{
	return (UINT)value << 2 | value >> 6;
}

void umd_monitor_drop(struct umd_overlay *overlay)
{
	if (overlay->data != overlay->picture->pixels)
		umd_free(overlay->data);
	kosm_overlay_free(overlay->picture);
}

BOOL umd_monitor_read(UINT api, UINT width, UINT height, DXGI_FORMAT fmt, struct umd_overlay *out)
{
	struct kosm_overlay_picture *pic = kosm_overlay_read(monitors[api].feed, width, height);
	BOOL ten = FALSE, half = FALSE;
	UINT x, y;

	if (!pic)
		return FALSE;
	out->picture = pic;
	out->data = pic->pixels;
	out->row_bytes = pic->width * 4;
	out->stride = pic->stride;
	switch (fmt) {
	case DXGI_FORMAT_B8G8R8A8_UNORM:
	case DXGI_FORMAT_B8G8R8A8_UNORM_SRGB:
	case DXGI_FORMAT_B8G8R8A8_TYPELESS:
	case DXGI_FORMAT_B8G8R8X8_UNORM:
	case DXGI_FORMAT_B8G8R8X8_UNORM_SRGB:
	case DXGI_FORMAT_B8G8R8X8_TYPELESS:
		return TRUE;
	case DXGI_FORMAT_R8G8B8A8_UNORM:
	case DXGI_FORMAT_R8G8B8A8_UNORM_SRGB:
	case DXGI_FORMAT_R8G8B8A8_TYPELESS:
		break;
	case DXGI_FORMAT_R10G10B10A2_TYPELESS:
	case DXGI_FORMAT_R10G10B10A2_UNORM:
		ten = TRUE;
		break;
	case DXGI_FORMAT_R16G16B16A16_FLOAT:
	case DXGI_FORMAT_R16G16B16A16_TYPELESS:
		half = TRUE;
		out->stride = out->row_bytes = pic->width * 8;
		out->data = umd_alloc((SIZE_T)out->stride * pic->height);
		if (!out->data) {
			kosm_overlay_free(pic);
			return FALSE;
		}
		break;
	default:
		kosm_overlay_free(pic);
		return FALSE;
	}
	for (y = 0; y < pic->height; y++) {
		BYTE *s = pic->pixels + y * pic->stride;
		USHORT *d = (USHORT *)(out->data + y * out->stride);

		for (x = 0; x < pic->width; x++, s += 4) {
			if (half) {
				*d++ = half_channel(s[2]);
				*d++ = half_channel(s[1]);
				*d++ = half_channel(s[0]);
				*d++ = 0x3c00;
			} else if (ten) {
				UINT pixel = ten_channel(s[2]) | (ten_channel(s[1]) << 10) |
					     (ten_channel(s[0]) << 20) | 0xc0000000u;

				__builtin_memcpy(s, &pixel, sizeof(pixel));
			} else {
				BYTE blue = s[0];

				s[0] = s[2];
				s[2] = blue;
			}
		}
	}
	return TRUE;
}
