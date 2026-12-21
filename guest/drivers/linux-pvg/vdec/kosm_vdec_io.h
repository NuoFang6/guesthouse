/* SPDX-License-Identifier: MIT */
/*
 * Driver internal state tables, ID lookups, and host vdec.sock wire I/O
 * helpers. Included by kosm_drv_video.c after kosm_vdec_proto.h.
 */
#ifndef KOSM_VDEC_IO_H
#define KOSM_VDEC_IO_H

#define KOSM_VA_MAX_CONFIGS   16
#define KOSM_VA_MAX_CONTEXTS  16
#define KOSM_VA_MAX_SURFACES  64
#define KOSM_VA_MAX_BUFFERS   256
#define KOSM_VA_MAX_IMAGES    32
#define KOSM_VA_MAX_SLICES    64

#define KOSM_VA_CONFIG_BASE   0x01000000u
#define KOSM_VA_CONTEXT_BASE  0x02000000u
#define KOSM_VA_SURFACE_BASE  0x04000000u
#define KOSM_VA_BUFFER_BASE   0x08000000u
#define KOSM_VA_IMAGE_BASE    0x0a000000u

/* =========================================================================
 * Driver internal state
 * ========================================================================= */

struct kosm_va_config {
	bool used;
	VAProfile profile;
	VAEntrypoint entrypoint;
	uint32_t rt_format;
};

struct kosm_va_surface {
	bool used;
	uint32_t width;
	uint32_t height;
	uint32_t rt_format;
	uint32_t fourcc;
	/* Zero-copy host IOSurface metadata (from 64-byte VDEC_RSP_SURFACE). */
	bool has_host_frame;
	uint32_t host_session_id;
	uint32_t host_surface_handle;
	uint32_t host_iosurface_id;
	uint32_t y_stride;
	uint32_t uv_stride;
	uint64_t frame_id;
	uint64_t pts;
	/* Guest pvg DRM GEM / PRIME handle referencing the host surface. */
	uint32_t gem_handle;
	int dmabuf_fd;
	uint32_t drm_size;
};

struct kosm_va_buffer {
	bool used;
	VABufferType type;
	uint32_t size;
	uint32_t num_elements;
	uint8_t *data;
	size_t alloc_bytes;
	bool mapped;
};

struct kosm_va_image {
	bool used;
	VAImageFormat format;
	uint16_t width;
	uint16_t height;
	VABufferID buf_id;
	VASurfaceID derived_surface;
};

struct kosm_va_context {
	bool used;
	VAConfigID config_id;
	VAProfile profile;
	uint32_t width;
	uint32_t height;
	uint32_t codec;          /* VDEC_CODEC_H264 or VDEC_CODEC_HEVC */
	bool ten_bit;
	uint32_t host_session;   /* session_id on /dev/virtio-ports/com.ruxn.guesthouse.vdec */
	uint32_t host_features;  /* granted VDEC_FEAT_* */
	uint64_t next_pts;
	bool sent_params;
	/* In-progress picture assembly (vaBeginPicture .. vaEndPicture) */
	VASurfaceID cur_target;
	bool has_h264_pic;
	VAPictureParameterBufferH264 h264_pic;
	bool has_h264_slice;
	VASliceParameterBufferH264 h264_slice;
	bool has_hevc_pic;
	VAPictureParameterBufferHEVC hevc_pic;
	bool has_hevc_slice;
	VASliceParameterBufferHEVC hevc_slice;
	uint32_t slice_offsets[KOSM_VA_MAX_SLICES];
	uint32_t slice_sizes[KOSM_VA_MAX_SLICES];
	uint32_t num_slice_params;
	VABufferID slice_data_bufs[KOSM_VA_MAX_SLICES];
	uint32_t num_slice_data;
};

struct kosm_va_driver {
	pthread_mutex_t lock;
	int vdec_fd;
	int drm_fd;
	struct kosm_va_config configs[KOSM_VA_MAX_CONFIGS];
	struct kosm_va_context contexts[KOSM_VA_MAX_CONTEXTS];
	struct kosm_va_surface surfaces[KOSM_VA_MAX_SURFACES];
	struct kosm_va_buffer buffers[KOSM_VA_MAX_BUFFERS];
	struct kosm_va_image images[KOSM_VA_MAX_IMAGES];
};

static struct kosm_va_driver *drv_of(VADriverContextP ctx) {
	return ctx ? (struct kosm_va_driver *)ctx->pDriverData : NULL;
}

static struct kosm_va_config *get_config(struct kosm_va_driver *d, VAConfigID id) {
	if (id < KOSM_VA_CONFIG_BASE || id >= KOSM_VA_CONFIG_BASE + KOSM_VA_MAX_CONFIGS) return NULL;
	struct kosm_va_config *c = &d->configs[id - KOSM_VA_CONFIG_BASE];
	return c->used ? c : NULL;
}

static struct kosm_va_context *get_context(struct kosm_va_driver *d, VAContextID id) {
	if (id < KOSM_VA_CONTEXT_BASE || id >= KOSM_VA_CONTEXT_BASE + KOSM_VA_MAX_CONTEXTS) return NULL;
	struct kosm_va_context *c = &d->contexts[id - KOSM_VA_CONTEXT_BASE];
	return c->used ? c : NULL;
}

static struct kosm_va_surface *get_surface(struct kosm_va_driver *d, VASurfaceID id) {
	if (id < KOSM_VA_SURFACE_BASE || id >= KOSM_VA_SURFACE_BASE + KOSM_VA_MAX_SURFACES) return NULL;
	struct kosm_va_surface *s = &d->surfaces[id - KOSM_VA_SURFACE_BASE];
	return s->used ? s : NULL;
}

static struct kosm_va_buffer *get_buffer(struct kosm_va_driver *d, VABufferID id) {
	if (id < KOSM_VA_BUFFER_BASE || id >= KOSM_VA_BUFFER_BASE + KOSM_VA_MAX_BUFFERS) return NULL;
	struct kosm_va_buffer *b = &d->buffers[id - KOSM_VA_BUFFER_BASE];
	return b->used ? b : NULL;
}

static struct kosm_va_image *get_image(struct kosm_va_driver *d, VAImageID id) {
	if (id < KOSM_VA_IMAGE_BASE || id >= KOSM_VA_IMAGE_BASE + KOSM_VA_MAX_IMAGES) return NULL;
	struct kosm_va_image *im = &d->images[id - KOSM_VA_IMAGE_BASE];
	return im->used ? im : NULL;
}

/* =========================================================================
 * Host vdec.sock transport helpers
 * ========================================================================= */

static bool vdec_ensure_fd(struct kosm_va_driver *d) {
	if (d->vdec_fd >= 0) return true;
	const char *path = getenv(KOSM_VDEC_ENV_DEV);
	d->vdec_fd = kosm_vdec_open_dev(path);
	return d->vdec_fd >= 0;
}

static void vdec_close_fd(struct kosm_va_driver *d) {
	if (d->vdec_fd >= 0) {
		close(d->vdec_fd);
		d->vdec_fd = -1;
	}
}

static bool vdec_session_open(struct kosm_va_driver *d, struct kosm_va_context *c) {
	if (c->host_session != 0 && d->vdec_fd >= 0) return true;
	if (!vdec_ensure_fd(d)) return false;

	uint32_t flags = VDEC_OPEN_IOSURFACE | VDEC_OPEN_RESET;
	if (c->ten_bit) flags |= VDEC_OPEN_10BIT;
	if (!kosm_vdec_send_hdr(d->vdec_fd, VDEC_CMD_OPEN, flags, 0, 1, c->width, c->height, c->codec)) {
		vdec_close_fd(d);
		return false;
	}
	struct vdec_msg_hdr rsp;
	if (!kosm_vdec_read_all(d->vdec_fd, &rsp, sizeof(rsp)) || rsp.magic != VDEC_MAGIC ||
	    rsp.cmd != VDEC_RSP_OK || rsp.session_id == 0) {
		vdec_close_fd(d);
		return false;
	}
	c->host_session = rsp.session_id;
	c->host_features = rsp.extra;
	return true;
}

static void vdec_surface_release_host(struct kosm_va_driver *d, struct kosm_va_surface *s) {
	if (!s->has_host_frame || !s->host_surface_handle) return;
	if (d->vdec_fd >= 0 && s->host_session_id != 0) {
		if (kosm_vdec_send_hdr(d->vdec_fd, VDEC_CMD_FREE_SURFACE, s->host_session_id, 0, 0, 0, 0,
				       s->host_surface_handle)) {
			struct vdec_msg_hdr rsp;
			if (!kosm_vdec_read_all(d->vdec_fd, &rsp, sizeof(rsp)) || rsp.magic != VDEC_MAGIC)
				vdec_close_fd(d);
		} else {
			vdec_close_fd(d);
		}
	}
	s->has_host_frame = false;
	s->host_surface_handle = 0;
	s->host_iosurface_id = 0;
}

static void vdec_surface_release_drm(struct kosm_va_driver *d, struct kosm_va_surface *s) {
	if (s->dmabuf_fd >= 0) {
		close(s->dmabuf_fd);
		s->dmabuf_fd = -1;
	}
#ifndef KOSM_VDEC_USE_STUB_VA
	if (s->gem_handle && d->drm_fd >= 0) {
		struct drm_gem_close gc = { .handle = s->gem_handle };
		(void)ioctl(d->drm_fd, DRM_IOCTL_GEM_CLOSE, &gc);
	}
#else
	(void)d;
#endif
	s->gem_handle = 0;
	s->drm_size = 0;
}

/* Fallback CPU readback via VDEC_CMD_READ_SURFACE, used ONLY if a software consumer
 * calls vaDeriveImage or vaGetImage. Zero bytes cross QEMU in the normal PRIME path. */
static bool vdec_surface_read_cpu(struct kosm_va_driver *d, struct kosm_va_surface *s,
				  uint8_t *dst, size_t dst_cap, size_t *out_len) {
	if (!s->has_host_frame || !s->host_surface_handle || d->vdec_fd < 0) return false;
	if (!kosm_vdec_send_hdr(d->vdec_fd, VDEC_CMD_READ_SURFACE, s->host_session_id, 0, 0, 0, 0,
				s->host_surface_handle)) {
		vdec_close_fd(d);
		return false;
	}
	bool got_frame = false;
	for (;;) {
		struct vdec_msg_hdr rsp;
		if (!kosm_vdec_read_all(d->vdec_fd, &rsp, sizeof(rsp)) || rsp.magic != VDEC_MAGIC) {
			vdec_close_fd(d);
			return false;
		}
		if (rsp.cmd == VDEC_RSP_FRAME) {
			if (rsp.payload_len > dst_cap) {
				/* Drain unread bytes cleanly to keep protocol framed. */
				uint8_t scratch[4096];
				size_t rem = rsp.payload_len;
				while (rem > 0) {
					size_t chunk = rem > sizeof(scratch) ? sizeof(scratch) : rem;
					if (!kosm_vdec_read_all(d->vdec_fd, scratch, chunk)) {
						vdec_close_fd(d);
						return false;
					}
					rem -= chunk;
				}
				return false;
			}
			if (!kosm_vdec_read_all(d->vdec_fd, dst, rsp.payload_len)) {
				vdec_close_fd(d);
				return false;
			}
			if (out_len) *out_len = rsp.payload_len;
			got_frame = true;
		} else if (rsp.cmd == VDEC_RSP_DONE) {
			return got_frame;
		} else {
			return false;
		}
	}
}

#endif /* KOSM_VDEC_IO_H */
