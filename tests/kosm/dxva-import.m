/* SPDX-License-Identifier: MIT */
/* sh mac/build-kosm-host.sh --test-dxva */
#import <CoreVideo/CoreVideo.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <unistd.h>
#include "kosm_host_priv.h"
#include "kosm_host_vdec.h"
#include "dxva_import.h"
#include "../../guest/drivers/windows-pvg/ruxnwddm/kosm_dxva.h"

static _Atomic uint64_t *reply;

static void submit(struct kosm_host *h, unsigned context, struct kosm_dxva_import *req)
{
	req->sequence += 4;
	atomic_store(reply, req->sequence);
	kh_dxva_import(h, context, (const uint32_t *)req, KOSM_WORDS(*req));
}

static void drain(struct kh_ctx *c)
{
	for (int i = 0; i < 2000 && atomic_load(&c->dxva_pending); ++i) usleep(1000);
	assert(!atomic_load(&c->dxva_pending));
}

static void check_blit(uint32_t format)
{
	@autoreleasepool {
		struct kosm_host *h = calloc(1, sizeof(*h));
		struct kh_ctx *c = calloc(1, sizeof(*c));
		id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
		assert(h && c && dev);
		h->device = dev;
		h->kb = calloc(1, KOSM_KERNEL_BLOCK_MOST + sizeof(*reply));
		h->kring = (uint8_t *)h->kb + KOSM_KERNEL_BLOCK_MOST + sizeof(*reply);
		reply = (_Atomic uint64_t *)(h->kring - sizeof(*reply));
		h->ctx[2] = c;
		c->host = h;
		c->open_serial = 17;
		c->regions_count = 3;
		c->regions = calloc(c->regions_count, sizeof(*c->regions));
		pthread_mutex_init(&c->compl_lock, NULL);

		const bool p010 = format == KOSM_DXVA_P010;
		const uint32_t fourcc = p010 ? KOSM_VDEC_FMT_P010 : KOSM_VDEC_FMT_NV12;
		const OSType pixel = p010 ? kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
		                          : kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
		CVPixelBufferRef pb = NULL;
		NSDictionary *opts = @{ (id)kCVPixelBufferIOSurfacePropertiesKey: @{},
					   (id)kCVPixelBufferMetalCompatibilityKey: @YES };
		assert(!CVPixelBufferCreate(NULL, 64, 32, pixel, (CFDictionaryRef)opts, &pb));
		assert(!CVPixelBufferLockBaseAddress(pb, 0));
		id<MTLBuffer> buffer[2];
		struct kh_region region[2];
		uint8_t expected[2][8192] = {0};
		for (unsigned i = 0; i < 2; ++i) {
			uint8_t *base = CVPixelBufferGetBaseAddressOfPlane(pb, i);
			for (unsigned row = 0; row < (32 >> i); ++row) {
				uint8_t *src = base + row * CVPixelBufferGetBytesPerRowOfPlane(pb, i);
				for (unsigned x = 0; x < 64; ++x) {
					unsigned value = 73 + i + 13 * x + 7 * row;
					if (p010) ((uint16_t *)src)[x] = (uint16_t)(value << 6);
					else src[x] = (uint8_t)value;
				}
				memcpy(expected[i] + 256 + 192 * row, src, p010 ? 128 : 64);
			}
			buffer[i] = [dev newBufferWithLength:4 << 20 options:MTLResourceStorageModeShared];
			assert(buffer[i]);
			memset(buffer[i].contents, 0, 8192);
			region[i] = (struct kh_region){ .id = i + 1, .serial = i + 3, .refs = 1, .size = 8192,
							   .kind = KOSM_REGION_GUEST, .buffer = buffer[i] };
			atomic_store(&c->regions[i + 1], &region[i]);
		}
		assert(!CVPixelBufferUnlockBaseAddress(pb, 0));
		IOSurfaceRef surf = CVPixelBufferGetIOSurface(pb);
		unsigned id = KOSM_SURFACE_OWN | KOSM_VDEC_SURFACE_BASE;
		assert(!kosm_host_vdec_bind_iosurface(h, id, surf, 64, 32, fourcc, 57));
		if (!p010) {
			assert(kh_vdec_shows(id, 64, 32));
			void *plane = kosm_host_vdec_plane_texture(h, id, KOSM_VDEC_PLANE_Y);
			assert(plane);
			[(NSObject *)plane release];
		}

		struct kosm_dxva_import req = { .version = 0x32585644u, .open_serial = 17, .stamp = 57,
			.iosurface_id = IOSurfaceGetID(surf), .width = 64, .height = 32,
			.format = format, .plane = {{1, 3, 256, 192}, {2, 4, 256, 192}} };
		submit(h, 0, &req);
		assert(atomic_load(reply) == req.sequence); // DVX2
		req.version = KOSM_DXVA_VERSION;
		submit(h, 0, &req);
		assert(atomic_load(reply) == (req.sequence | KOSM_DXVA_DONE));
		assert(!kh_vdec_shows(id, 64, 32));
		assert(!kh_vdec_retain_iosurface(id, NULL, NULL, NULL));
		assert(!kosm_host_vdec_plane_texture(h, id, KOSM_VDEC_PLANE_Y));
		req.surface = id;
		for (int i = 0; i < 11; ++i) {
			struct kosm_dxva_import bad = req;
			if (i == 0) bad.stamp++;
			if (i == 1) bad.iosurface_id++;
			if (i == 2) bad.open_serial++;
			if (i == 3) bad.plane[0].serial++;
			if (i == 4) bad.plane[1].offset = 8192;
			if (i == 6 || i == 7) {
				// Enough storage for the rows, but too wide for Metal.
				region[0].size = buffer[0].length;
				bad.plane[0].pitch = i == 6 ? (16384u << p010) + 4 : 65536;
			}
			if (i == 8) bad.format ^= 1;
			if (i == 9) bad.format = 2;
			if (i == 10) bad.plane[1].pitch = p010 ? 124 : 60;
			submit(h, i == 5 ? 3 : 2, &bad);
			region[0].size = 8192;
			assert(atomic_load(reply) == (bad.sequence | KOSM_DXVA_REFUSED));
			req.sequence = bad.sequence;
		}

		// A failed picture can outlive its decoder. A new probe must not
		// authorize recycling a staging suballocation until the blit retires.
		pthread_mutex_lock(&c->compl_lock);
		submit(h, 2, &req);
		assert(atomic_load(&c->dxva_pending) == 1);
		assert(!kosm_host_vdec_unbind_iosurface(h, id));
		assert(atomic_load(&region[0].refs) == 2 && atomic_load(&region[1].refs) == 2);
		req.surface = 0;
		submit(h, 0, &req);
		assert(atomic_load(reply) == (req.sequence | KOSM_DXVA_REFUSED));
		pthread_mutex_unlock(&c->compl_lock);
		drain(c);
		assert(atomic_load(reply) == (req.sequence | KOSM_DXVA_REFUSED));
		for (unsigned i = 0; i < 2; ++i) {
			assert(atomic_load(&region[i].refs) == 1);
			assert(!memcmp(buffer[i].contents, expected[i], sizeof(expected[i])));
			memset(buffer[i].contents, 0, sizeof(expected[i]));
		}
		submit(h, 0, &req);
		assert(atomic_load(reply) == (req.sequence | KOSM_DXVA_DONE));
		req.surface = id;
		assert(!kosm_host_vdec_bind_iosurface(h, id, surf, 64, 32, fourcc, 58));
		submit(h, 2, &req);
		assert(atomic_load(reply) == (req.sequence | KOSM_DXVA_REFUSED));
		req.stamp = 58;
		submit(h, 2, &req);
		drain(c);
		assert(atomic_load(reply) == (req.sequence | KOSM_DXVA_DONE));
		for (unsigned i = 0; i < 2; ++i) {
			assert(atomic_load(&region[i].refs) == 1);
			assert(!memcmp(buffer[i].contents, expected[i], sizeof(expected[i])));
			[buffer[i] release];
		}
		assert(!kosm_host_vdec_unbind_iosurface(h, id));
		CVPixelBufferRelease(pb);
		pthread_mutex_destroy(&c->compl_lock);
		free(c->regions);
		free(c);
		free(h->kb);
		free(h);
	}
}

int main(void)
{
	assert(KOSM_DXVA_VERSION == 0x33585644u);
	for (unsigned plane = 0; plane < 2; ++plane) {
		uint32_t pitch = 32768u << plane;
		uint64_t size = (uint64_t)pitch * (4352u >> plane);
		assert(kosm_dxva_fits(size, 0, pitch, 8192, 4352, plane, KOSM_DXVA_P010));
		assert(!kosm_dxva_fits(size - 1, 0, pitch, 8192, 4352, plane, KOSM_DXVA_P010));
		assert(!kosm_dxva_fits(size * 2, 0, pitch + 4, 8192, 4352, plane, KOSM_DXVA_P010));
		assert(!kosm_dxva_fits(size, 0, 16386, 8192, 4352, plane, KOSM_DXVA_P010));
	}
	check_blit(KOSM_DXVA_NV12);
	check_blit(KOSM_DXVA_P010);
	puts("DXVA import isolation, stale completions and Metal blits passed for NV12 and P010");
	return 0;
}
