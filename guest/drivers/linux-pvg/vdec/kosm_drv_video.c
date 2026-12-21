/* SPDX-License-Identifier: MIT */
/*
 * kosm_drv_video.c — Linux VA-API hardware video decode driver for Kosmodrom
 * (kosm_drv_video.so).
 *
 * Zero-copy pipeline:
 *   VA-API app (mpv / FFmpeg / Firefox / Chromium / GStreamer)
 *     -> VAPictureParameterBuffer* + VASliceDataBuffer*
 *     -> Annex-B bitstream reconstruction (SPS/PPS/VPS + slice NALs)
 *     -> /dev/virtio-ports/com.ruxn.guesthouse.vdec (VDEC_OPEN_IOSURFACE)
 *     -> Mac guesthouse-vdec (VideoToolbox -> IOSurface -> Mach port)
 *     -> Mac guesthouse-pvg-host (vdec_import -> libkosm_host MTLTexture)
 *     -> 64-byte vdec_surface_meta reply (0 bytes of raw YUV over QEMU)
 *     -> vaExportSurfaceHandle (VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2)
 *        with pvg GEM/dma-buf handle + DRM_FORMAT_MOD_KOSM_VDEC(surface_handle)
 *     -> Fallback vaDeriveImage / vaGetImage via VDEC_CMD_READ_SURFACE on demand.
 */
#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

#ifdef KOSM_VDEC_USE_STUB_VA
#include "va_compat.h"
#else
#include <drm/drm.h>
#include <drm/drm_fourcc.h>
#include <va/va.h>
#include <va/va_backend.h>
#include <va/va_drmcommon.h>
#include <va/va_version.h>
#include "../uapi/pvg_drm.h"
#endif

#include "kosm_vdec_proto.h"

#ifndef VA_FOURCC_P010
#define VA_FOURCC_P010 0x30313050u
#endif
#ifndef DRM_FORMAT_GR1616
#define DRM_FORMAT_GR1616 0x32335247u
#endif
#ifndef DRM_FORMAT_R16
#define DRM_FORMAT_R16 0x20363152u
#endif

#define KOSM_VA_VENDOR "Kosmodrom VideoToolbox Zero-Copy VA-API Driver 0.1"

#include "kosm_vdec_bitstream.h"
#include "kosm_vdec_io.h"

/* =========================================================================
 * VA-API VTable implementation
 * ========================================================================= */

static const VAProfile kSupportedProfiles[] = {
	VAProfileH264ConstrainedBaseline,
	VAProfileH264Main,
	VAProfileH264High,
	VAProfileHEVCMain,
	VAProfileHEVCMain10,
};

static bool profile_supported(VAProfile p) {
	for (size_t i = 0; i < sizeof(kSupportedProfiles) / sizeof(kSupportedProfiles[0]); i++) {
		if (kSupportedProfiles[i] == p) return true;
	}
	return false;
}

static VAStatus kosm_QueryConfigProfiles(VADriverContextP ctx, VAProfile *profile_list, int *num_profiles) {
	(void)ctx;
	if (!profile_list || !num_profiles) return VA_STATUS_ERROR_INVALID_PARAMETER;
	int n = (int)(sizeof(kSupportedProfiles) / sizeof(kSupportedProfiles[0]));
	for (int i = 0; i < n; i++) profile_list[i] = kSupportedProfiles[i];
	*num_profiles = n;
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_QueryConfigEntrypoints(VADriverContextP ctx, VAProfile profile,
					    VAEntrypoint *entrypoint_list, int *num_entrypoints) {
	(void)ctx;
	if (!entrypoint_list || !num_entrypoints) return VA_STATUS_ERROR_INVALID_PARAMETER;
	if (!profile_supported(profile)) return VA_STATUS_ERROR_UNSUPPORTED_PROFILE;
	entrypoint_list[0] = VAEntrypointVLD;
	*num_entrypoints = 1;
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_GetConfigAttributes(VADriverContextP ctx, VAProfile profile, VAEntrypoint entrypoint,
					 VAConfigAttrib *attrib_list, int num_attribs) {
	(void)ctx;
	if (!profile_supported(profile)) return VA_STATUS_ERROR_UNSUPPORTED_PROFILE;
	if (entrypoint != VAEntrypointVLD) return VA_STATUS_ERROR_UNSUPPORTED_ENTRYPOINT;
	for (int i = 0; i < num_attribs; i++) {
		switch (attrib_list[i].type) {
		case VAConfigAttribRTFormat:
			attrib_list[i].value = (profile == VAProfileHEVCMain10)
				? (VA_RT_FORMAT_YUV420 | VA_RT_FORMAT_YUV420_10)
				: VA_RT_FORMAT_YUV420;
			break;
		case VAConfigAttribDecSliceMode:
			attrib_list[i].value = VA_DEC_SLICE_MODE_NORMAL;
			break;
		case VAConfigAttribMaxPictureWidth:
			attrib_list[i].value = VDEC_MAX_SIDE;
			break;
		case VAConfigAttribMaxPictureHeight:
			attrib_list[i].value = VDEC_MAX_SIDE;
			break;
		default:
			attrib_list[i].value = VA_ATTRIB_NOT_SUPPORTED;
			break;
		}
	}
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_CreateConfig(VADriverContextP ctx, VAProfile profile, VAEntrypoint entrypoint,
				  VAConfigAttrib *attrib_list, int num_attribs, VAConfigID *config_id) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !config_id) return VA_STATUS_ERROR_INVALID_PARAMETER;
	if (!profile_supported(profile)) return VA_STATUS_ERROR_UNSUPPORTED_PROFILE;
	if (entrypoint != VAEntrypointVLD) return VA_STATUS_ERROR_UNSUPPORTED_ENTRYPOINT;

	uint32_t rt_format = (profile == VAProfileHEVCMain10) ? VA_RT_FORMAT_YUV420_10 : VA_RT_FORMAT_YUV420;
	for (int i = 0; i < num_attribs; i++) {
		if (attrib_list[i].type == VAConfigAttribRTFormat) {
			uint32_t v = attrib_list[i].value;
			if ((v & (VA_RT_FORMAT_YUV420 | VA_RT_FORMAT_YUV420_10)) == 0)
				return VA_STATUS_ERROR_UNSUPPORTED_RT_FORMAT;
			rt_format = v;
		}
	}

	pthread_mutex_lock(&d->lock);
	for (int i = 0; i < KOSM_VA_MAX_CONFIGS; i++) {
		if (!d->configs[i].used) {
			d->configs[i].used = true;
			d->configs[i].profile = profile;
			d->configs[i].entrypoint = entrypoint;
			d->configs[i].rt_format = rt_format;
			*config_id = KOSM_VA_CONFIG_BASE + (uint32_t)i;
			pthread_mutex_unlock(&d->lock);
			return VA_STATUS_SUCCESS;
		}
	}
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_ERROR_MAX_NUM_EXCEEDED;
}

static VAStatus kosm_DestroyConfig(VADriverContextP ctx, VAConfigID config_id) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_config *c = get_config(d, config_id);
	if (!c) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_CONFIG;
	}
	memset(c, 0, sizeof(*c));
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_QueryConfigAttributes(VADriverContextP ctx, VAConfigID config_id, VAProfile *profile,
					   VAEntrypoint *entrypoint, VAConfigAttrib *attrib_list,
					   int *num_attribs) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_config *c = get_config(d, config_id);
	if (!c) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_CONFIG;
	}
	if (profile) *profile = c->profile;
	if (entrypoint) *entrypoint = c->entrypoint;
	if (attrib_list && num_attribs) {
		attrib_list[0].type = VAConfigAttribRTFormat;
		attrib_list[0].value = c->rt_format;
		*num_attribs = 1;
	}
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_CreateSurfaces2(VADriverContextP ctx, unsigned int format, unsigned int width,
				     unsigned int height, VASurfaceID *surfaces, unsigned int num_surfaces,
				     VASurfaceAttrib *attrib_list, unsigned int num_attribs) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !surfaces || num_surfaces == 0) return VA_STATUS_ERROR_INVALID_PARAMETER;
	if (width == 0 || height == 0 || width > VDEC_MAX_SIDE || height > VDEC_MAX_SIDE)
		return VA_STATUS_ERROR_RESOLUTION_NOT_SUPPORTED;
	if (format != VA_RT_FORMAT_YUV420 && format != VA_RT_FORMAT_YUV420_10)
		return VA_STATUS_ERROR_UNSUPPORTED_RT_FORMAT;

	uint32_t fourcc = (format == VA_RT_FORMAT_YUV420_10) ? VA_FOURCC_P010 : VA_FOURCC_NV12;
	for (unsigned i = 0; i < num_attribs; i++) {
		if (attrib_list[i].type == VASurfaceAttribPixelFormat) {
			uint32_t pf = (uint32_t)attrib_list[i].value.value.i;
			if (pf == VA_FOURCC_NV12 || pf == VA_FOURCC_P010) fourcc = pf;
		}
	}

	pthread_mutex_lock(&d->lock);
	unsigned allocated = 0;
	for (int i = 0; i < KOSM_VA_MAX_SURFACES && allocated < num_surfaces; i++) {
		if (!d->surfaces[i].used) {
			struct kosm_va_surface *s = &d->surfaces[i];
			memset(s, 0, sizeof(*s));
			s->used = true;
			s->width = width;
			s->height = height;
			s->rt_format = format;
			s->fourcc = fourcc;
			s->y_stride = (fourcc == VA_FOURCC_P010) ? width * 2u : width;
			s->uv_stride = s->y_stride;
			s->dmabuf_fd = -1;
			surfaces[allocated++] = KOSM_VA_SURFACE_BASE + (uint32_t)i;
		}
	}
	if (allocated < num_surfaces) {
		for (unsigned j = 0; j < allocated; j++) {
			struct kosm_va_surface *s = get_surface(d, surfaces[j]);
			if (s) memset(s, 0, sizeof(*s));
		}
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_ALLOCATION_FAILED;
	}
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_CreateSurfaces(VADriverContextP ctx, int width, int height, int format,
				    int num_surfaces, VASurfaceID *surfaces) {
	if (width <= 0 || height <= 0 || num_surfaces <= 0) return VA_STATUS_ERROR_INVALID_PARAMETER;
	return kosm_CreateSurfaces2(ctx, (unsigned int)format, (unsigned int)width, (unsigned int)height,
				    surfaces, (unsigned int)num_surfaces, NULL, 0);
}

static VAStatus kosm_DestroySurfaces(VADriverContextP ctx, VASurfaceID *surface_list, int num_surfaces) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !surface_list || num_surfaces < 0) return VA_STATUS_ERROR_INVALID_PARAMETER;
	pthread_mutex_lock(&d->lock);
	for (int i = 0; i < num_surfaces; i++) {
		struct kosm_va_surface *s = get_surface(d, surface_list[i]);
		if (!s) continue;
		vdec_surface_release_host(d, s);
		vdec_surface_release_drm(d, s);
		memset(s, 0, sizeof(*s));
	}
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_CreateContext(VADriverContextP ctx, VAConfigID config_id, int picture_width,
				   int picture_height, int flag, VASurfaceID *render_targets,
				   int num_render_targets, VAContextID *context) {
	(void)flag;
	(void)render_targets;
	(void)num_render_targets;
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !context || picture_width <= 0 || picture_height <= 0)
		return VA_STATUS_ERROR_INVALID_PARAMETER;

	pthread_mutex_lock(&d->lock);
	struct kosm_va_config *cfg = get_config(d, config_id);
	if (!cfg) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_CONFIG;
	}
	for (int i = 0; i < KOSM_VA_MAX_CONTEXTS; i++) {
		if (!d->contexts[i].used) {
			struct kosm_va_context *c = &d->contexts[i];
			memset(c, 0, sizeof(*c));
			c->used = true;
			c->config_id = config_id;
			c->profile = cfg->profile;
			c->width = (uint32_t)picture_width;
			c->height = (uint32_t)picture_height;
			c->codec = (cfg->profile == VAProfileHEVCMain || cfg->profile == VAProfileHEVCMain10)
				? VDEC_CODEC_HEVC
				: VDEC_CODEC_H264;
			c->ten_bit = (cfg->profile == VAProfileHEVCMain10);
			c->cur_target = VA_INVALID_SURFACE;
			*context = KOSM_VA_CONTEXT_BASE + (uint32_t)i;
			pthread_mutex_unlock(&d->lock);
			return VA_STATUS_SUCCESS;
		}
	}
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_ERROR_MAX_NUM_EXCEEDED;
}

static VAStatus kosm_DestroyContext(VADriverContextP ctx, VAContextID context) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_context *c = get_context(d, context);
	if (!c) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_CONTEXT;
	}
	if (c->host_session != 0 && d->vdec_fd >= 0) {
		if (kosm_vdec_send_hdr(d->vdec_fd, VDEC_CMD_CLOSE, c->host_session, 0, 0, 0, 0, 0)) {
			struct vdec_msg_hdr rsp;
			(void)kosm_vdec_read_all(d->vdec_fd, &rsp, sizeof(rsp));
		}
	}
	memset(c, 0, sizeof(*c));
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_CreateBuffer(VADriverContextP ctx, VAContextID context, VABufferType type,
				  unsigned int size, unsigned int num_elements, void *data,
				  VABufferID *buf_id) {
	(void)context;
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !buf_id || size == 0 || num_elements == 0) return VA_STATUS_ERROR_INVALID_PARAMETER;
	size_t total = (size_t)size * (size_t)num_elements;
	if (total > VDEC_MAX_AU) return VA_STATUS_ERROR_ALLOCATION_FAILED;

	uint8_t *mem = calloc(1, total);
	if (!mem) return VA_STATUS_ERROR_ALLOCATION_FAILED;
	if (data) memcpy(mem, data, total);

	pthread_mutex_lock(&d->lock);
	for (int i = 0; i < KOSM_VA_MAX_BUFFERS; i++) {
		if (!d->buffers[i].used) {
			struct kosm_va_buffer *b = &d->buffers[i];
			b->used = true;
			b->type = type;
			b->size = size;
			b->num_elements = num_elements;
			b->data = mem;
			b->alloc_bytes = total;
			b->mapped = false;
			*buf_id = KOSM_VA_BUFFER_BASE + (uint32_t)i;
			pthread_mutex_unlock(&d->lock);
			return VA_STATUS_SUCCESS;
		}
	}
	pthread_mutex_unlock(&d->lock);
	free(mem);
	return VA_STATUS_ERROR_MAX_NUM_EXCEEDED;
}

static VAStatus kosm_BufferSetNumElements(VADriverContextP ctx, VABufferID buf_id, unsigned int num_elements) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || num_elements == 0) return VA_STATUS_ERROR_INVALID_PARAMETER;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_buffer *b = get_buffer(d, buf_id);
	if (!b) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_BUFFER;
	}
	if ((size_t)b->size * (size_t)num_elements > b->alloc_bytes) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_PARAMETER;
	}
	b->num_elements = num_elements;
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_MapBuffer(VADriverContextP ctx, VABufferID buf_id, void **pbuf) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !pbuf) return VA_STATUS_ERROR_INVALID_PARAMETER;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_buffer *b = get_buffer(d, buf_id);
	if (!b) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_BUFFER;
	}
	b->mapped = true;
	*pbuf = b->data;
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_UnmapBuffer(VADriverContextP ctx, VABufferID buf_id) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_buffer *b = get_buffer(d, buf_id);
	if (!b) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_BUFFER;
	}
	b->mapped = false;
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_DestroyBuffer(VADriverContextP ctx, VABufferID buffer_id) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_buffer *b = get_buffer(d, buffer_id);
	if (!b) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_BUFFER;
	}
	free(b->data);
	memset(b, 0, sizeof(*b));
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_BufferInfo(VADriverContextP ctx, VABufferID buf_id, VABufferType *type,
				unsigned int *size, unsigned int *num_elements) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_buffer *b = get_buffer(d, buf_id);
	if (!b) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_BUFFER;
	}
	if (type) *type = b->type;
	if (size) *size = b->size;
	if (num_elements) *num_elements = b->num_elements;
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_AcquireBufferHandle(VADriverContextP ctx, VABufferID buf_id, VABufferInfo *buf_info) {
	(void)ctx; (void)buf_id; (void)buf_info;
	return VA_STATUS_ERROR_UNIMPLEMENTED;
}

static VAStatus kosm_ReleaseBufferHandle(VADriverContextP ctx, VABufferID buf_id) {
	(void)ctx; (void)buf_id;
	return VA_STATUS_ERROR_UNIMPLEMENTED;
}

static VAStatus kosm_BeginPicture(VADriverContextP ctx, VAContextID context, VASurfaceID render_target) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_context *c = get_context(d, context);
	struct kosm_va_surface *s = get_surface(d, render_target);
	if (!c || !s) {
		pthread_mutex_unlock(&d->lock);
		return !c ? VA_STATUS_ERROR_INVALID_CONTEXT : VA_STATUS_ERROR_INVALID_SURFACE;
	}
	c->cur_target = render_target;
	c->has_h264_pic = false;
	c->has_h264_slice = false;
	c->has_hevc_pic = false;
	c->has_hevc_slice = false;
	c->num_slice_params = 0;
	c->num_slice_data = 0;
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_RenderPicture(VADriverContextP ctx, VAContextID context, VABufferID *buffers,
				   int num_buffers) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d || !buffers || num_buffers < 0) return VA_STATUS_ERROR_INVALID_PARAMETER;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_context *c = get_context(d, context);
	if (!c) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_CONTEXT;
	}
	for (int i = 0; i < num_buffers; i++) {
		struct kosm_va_buffer *b = get_buffer(d, buffers[i]);
		if (!b) {
			pthread_mutex_unlock(&d->lock);
			return VA_STATUS_ERROR_INVALID_BUFFER;
		}
		switch (b->type) {
		case VAPictureParameterBufferType:
			if (c->codec == VDEC_CODEC_H264 &&
			    b->alloc_bytes >= sizeof(VAPictureParameterBufferH264)) {
				memcpy(&c->h264_pic, b->data, sizeof(c->h264_pic));
				c->has_h264_pic = true;
			} else if (c->codec == VDEC_CODEC_HEVC &&
				   b->alloc_bytes >= sizeof(VAPictureParameterBufferHEVC)) {
				memcpy(&c->hevc_pic, b->data, sizeof(c->hevc_pic));
				c->has_hevc_pic = true;
			}
			break;
		case VASliceParameterBufferType:
			if (c->codec == VDEC_CODEC_H264 &&
			    b->size >= sizeof(VASliceParameterBufferH264)) {
				const VASliceParameterBufferH264 *sp =
					(const VASliceParameterBufferH264 *)b->data;
				c->h264_slice = sp[0];
				c->has_h264_slice = true;
				for (uint32_t k = 0; k < b->num_elements && c->num_slice_params < KOSM_VA_MAX_SLICES;
				     k++) {
					c->slice_offsets[c->num_slice_params] = sp[k].slice_data_offset;
					c->slice_sizes[c->num_slice_params] = sp[k].slice_data_size;
					c->num_slice_params++;
				}
			} else if (c->codec == VDEC_CODEC_HEVC &&
				   b->size >= sizeof(VASliceParameterBufferHEVC)) {
				const VASliceParameterBufferHEVC *sp =
					(const VASliceParameterBufferHEVC *)b->data;
				c->hevc_slice = sp[0];
				c->has_hevc_slice = true;
				for (uint32_t k = 0; k < b->num_elements && c->num_slice_params < KOSM_VA_MAX_SLICES;
				     k++) {
					c->slice_offsets[c->num_slice_params] = sp[k].slice_data_offset;
					c->slice_sizes[c->num_slice_params] = sp[k].slice_data_size;
					c->num_slice_params++;
				}
			}
			break;
		case VASliceDataBufferType:
			if (c->num_slice_data < KOSM_VA_MAX_SLICES)
				c->slice_data_bufs[c->num_slice_data++] = buffers[i];
			break;
		default:
			break;
		}
	}
	pthread_mutex_unlock(&d->lock);
	return VA_STATUS_SUCCESS;
}

static VAStatus kosm_EndPicture(VADriverContextP ctx, VAContextID context) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_ERROR_INVALID_DISPLAY;
	pthread_mutex_lock(&d->lock);
	struct kosm_va_context *c = get_context(d, context);
	if (!c) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_CONTEXT;
	}
	struct kosm_va_surface *target = get_surface(d, c->cur_target);
	if (!target) {
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_INVALID_SURFACE;
	}

	/* Reconstruct Annex-B access unit from VA-API picture + slice buffers. */
	struct bs_writer au;
	bs_init(&au);
	if (c->codec == VDEC_CODEC_H264 && c->has_h264_pic) {
		if (!c->sent_params || c->h264_pic.frame_num == 0) {
			synth_h264_sps_pps(&au, c->profile, &c->h264_pic,
					   c->has_h264_slice ? &c->h264_slice : NULL);
			c->sent_params = true;
		}
	} else if (c->codec == VDEC_CODEC_HEVC && c->has_hevc_pic) {
		if (!c->sent_params || c->hevc_pic.slice_parsing_fields.bits.IdrPicFlag ||
		    c->hevc_pic.slice_parsing_fields.bits.RapPicFlag) {
			synth_hevc_vps_sps_pps(&au, c->profile, &c->hevc_pic);
			c->sent_params = true;
		}
	}

	for (uint32_t i = 0; i < c->num_slice_data; i++) {
		struct kosm_va_buffer *sb = get_buffer(d, c->slice_data_bufs[i]);
		if (!sb || !sb->data) continue;
		size_t total = (size_t)sb->size * (size_t)sb->num_elements;
		if (i < c->num_slice_params &&
		    (size_t)c->slice_offsets[i] + (size_t)c->slice_sizes[i] <= total &&
		    c->slice_sizes[i] > 0) {
			bs_emit_slice(&au, sb->data + c->slice_offsets[i], c->slice_sizes[i]);
		} else {
			bs_emit_slice(&au, sb->data, total);
		}
	}

	if (au.oom || au.len == 0 || au.len > VDEC_MAX_AU) {
		bs_free(&au);
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_DECODING_ERROR;
	}

	/* Release previous host frame bound to this VA surface before decoding anew. */
	vdec_surface_release_host(d, target);

	if (!vdec_session_open(d, c)) {
		bs_free(&au);
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_OPERATION_FAILED;
	}

	uint64_t pts = c->next_pts++;
	bool ok = kosm_vdec_send_hdr(d->vdec_fd, VDEC_CMD_DECODE, c->host_session,
				     (uint32_t)au.len, pts, 0, 0, 0) &&
		  kosm_vdec_write_all(d->vdec_fd, au.buf, au.len);
	bs_free(&au);
	if (!ok) {
		vdec_close_fd(d);
		c->host_session = 0;
		pthread_mutex_unlock(&d->lock);
		return VA_STATUS_ERROR_DECODING_ERROR;
	}

	/* Receive ONLY the 64-byte vdec_surface_meta reply (0 bytes of raw YUV!). */
	VAStatus st = VA_STATUS_SUCCESS;
	for (;;) {
		struct vdec_msg_hdr rsp;
		if (!kosm_vdec_read_all(d->vdec_fd, &rsp, sizeof(rsp)) || rsp.magic != VDEC_MAGIC) {
			vdec_close_fd(d);
			c->host_session = 0;
			st = VA_STATUS_ERROR_DECODING_ERROR;
			break;
		}
		if (rsp.cmd == VDEC_RSP_SURFACE && rsp.payload_len == sizeof(struct vdec_surface_meta)) {
			struct vdec_surface_meta meta;
			if (!kosm_vdec_read_all(d->vdec_fd, &meta, sizeof(meta))) {
				vdec_close_fd(d);
				c->host_session = 0;
				st = VA_STATUS_ERROR_DECODING_ERROR;
				break;
			}
			target->has_host_frame = (meta.status == 0 && meta.surface_handle != 0);
			target->host_session_id = c->host_session;
			target->host_surface_handle = meta.surface_handle;
			target->host_iosurface_id = meta.iosurface_id;
			target->width = meta.width ? meta.width : target->width;
			target->height = meta.height ? meta.height : target->height;
			target->fourcc = meta.fourcc ? meta.fourcc : target->fourcc;
			target->y_stride = meta.y_stride ? meta.y_stride : target->y_stride;
			target->uv_stride = meta.uv_stride ? meta.uv_stride : target->uv_stride;
			target->frame_id = meta.frame_id;
			target->pts = meta.pts;
		} else if (rsp.cmd == VDEC_RSP_DONE) {
			break;
		} else if (rsp.cmd == VDEC_RSP_ERR) {
			st = (rsp.extra == VDEC_ERR_BACKPRESSURE)
				? VA_STATUS_ERROR_SURFACE_BUSY
				: VA_STATUS_ERROR_DECODING_ERROR;
			break;
		} else {
			/* Unexpected non-zero payload: drain to preserve framing. */
			uint8_t discard[4096];
			size_t rem = rsp.payload_len;
			while (rem > 0) {
				size_t chunk = rem > sizeof(discard) ? sizeof(discard) : rem;
				if (!kosm_vdec_read_all(d->vdec_fd, discard, chunk)) {
					vdec_close_fd(d);
					c->host_session = 0;
					st = VA_STATUS_ERROR_DECODING_ERROR;
					break;
				}
				rem -= chunk;
			}
			if (st != VA_STATUS_SUCCESS) break;
		}
	}

	c->cur_target = VA_INVALID_SURFACE;
	pthread_mutex_unlock(&d->lock);
	return st;
}

#include "kosm_vdec_surface.h"

static VAStatus kosm_Terminate(VADriverContextP ctx) {
	struct kosm_va_driver *d = drv_of(ctx);
	if (!d) return VA_STATUS_SUCCESS;

	pthread_mutex_lock(&d->lock);
	for (int i = 0; i < KOSM_VA_MAX_SURFACES; i++) {
		if (d->surfaces[i].used) {
			vdec_surface_release_host(d, &d->surfaces[i]);
			vdec_surface_release_drm(d, &d->surfaces[i]);
		}
	}
	for (int i = 0; i < KOSM_VA_MAX_CONTEXTS; i++) {
		if (d->contexts[i].used && d->contexts[i].host_session && d->vdec_fd >= 0) {
			if (kosm_vdec_send_hdr(d->vdec_fd, VDEC_CMD_CLOSE, d->contexts[i].host_session, 0, 0, 0, 0, 0)) {
				struct vdec_msg_hdr rsp;
				(void)kosm_vdec_read_all(d->vdec_fd, &rsp, sizeof(rsp));
			}
		}
	}
	for (int i = 0; i < KOSM_VA_MAX_BUFFERS; i++) {
		if (d->buffers[i].used) free(d->buffers[i].data);
	}
	vdec_close_fd(d);
	pthread_mutex_unlock(&d->lock);
	pthread_mutex_destroy(&d->lock);
	free(d);
	ctx->pDriverData = NULL;
	return VA_STATUS_SUCCESS;
}

/* =========================================================================
 * Driver entry point (exported for libva loader)
 * ========================================================================= */

static VAStatus kosm_driver_init(VADriverContextP ctx) {
	if (!ctx || !ctx->vtable) return VA_STATUS_ERROR_INVALID_DISPLAY;

	struct kosm_va_driver *d = calloc(1, sizeof(*d));
	if (!d) return VA_STATUS_ERROR_ALLOCATION_FAILED;
	pthread_mutex_init(&d->lock, NULL);
	d->vdec_fd = -1;
	d->drm_fd = -1;
	if (ctx->drm_state) {
		const struct drm_state *ds = (const struct drm_state *)ctx->drm_state;
		d->drm_fd = ds->fd;
	}

	ctx->version_major = VA_MAJOR_VERSION;
	ctx->version_minor = VA_MINOR_VERSION;
	ctx->max_profiles = (int)(sizeof(kSupportedProfiles) / sizeof(kSupportedProfiles[0]));
	ctx->max_entrypoints = 1;
	ctx->max_attributes = 4;
	ctx->max_image_formats = (int)(sizeof(kImageFormats) / sizeof(kImageFormats[0]));
	ctx->max_subpic_formats = 0;
	ctx->max_display_attributes = 0;
	ctx->str_vendor = KOSM_VA_VENDOR;
	ctx->pDriverData = d;

	struct VADriverVTable *v = ctx->vtable;
	v->vaTerminate = kosm_Terminate;
	v->vaQueryConfigProfiles = kosm_QueryConfigProfiles;
	v->vaQueryConfigEntrypoints = kosm_QueryConfigEntrypoints;
	v->vaGetConfigAttributes = kosm_GetConfigAttributes;
	v->vaCreateConfig = kosm_CreateConfig;
	v->vaDestroyConfig = kosm_DestroyConfig;
	v->vaQueryConfigAttributes = kosm_QueryConfigAttributes;
	v->vaCreateSurfaces = kosm_CreateSurfaces;
	v->vaCreateSurfaces2 = kosm_CreateSurfaces2;
	v->vaDestroySurfaces = kosm_DestroySurfaces;
	v->vaCreateContext = kosm_CreateContext;
	v->vaDestroyContext = kosm_DestroyContext;
	v->vaCreateBuffer = kosm_CreateBuffer;
	v->vaBufferSetNumElements = kosm_BufferSetNumElements;
	v->vaMapBuffer = kosm_MapBuffer;
	v->vaUnmapBuffer = kosm_UnmapBuffer;
	v->vaDestroyBuffer = kosm_DestroyBuffer;
	v->vaBeginPicture = kosm_BeginPicture;
	v->vaRenderPicture = kosm_RenderPicture;
	v->vaEndPicture = kosm_EndPicture;
	v->vaSyncSurface = kosm_SyncSurface;
	v->vaQuerySurfaceStatus = kosm_QuerySurfaceStatus;
	v->vaQuerySurfaceError = kosm_QuerySurfaceError;
	v->vaPutSurface = kosm_PutSurface;
	v->vaQueryImageFormats = kosm_QueryImageFormats;
	v->vaCreateImage = kosm_CreateImage;
	v->vaDeriveImage = kosm_DeriveImage;
	v->vaDestroyImage = kosm_DestroyImage;
	v->vaSetImagePalette = kosm_SetImagePalette;
	v->vaGetImage = kosm_GetImage;
	v->vaPutImage = kosm_PutImage;
	v->vaQuerySubpictureFormats = kosm_QuerySubpictureFormats;
	v->vaCreateSubpicture = kosm_CreateSubpicture;
	v->vaDestroySubpicture = kosm_DestroySubpicture;
	v->vaSetSubpictureImage = kosm_SetSubpictureImage;
	v->vaSetSubpictureChromakey = kosm_SetSubpictureChromakey;
	v->vaSetSubpictureGlobalAlpha = kosm_SetSubpictureGlobalAlpha;
	v->vaAssociateSubpicture = kosm_AssociateSubpicture;
	v->vaDeassociateSubpicture = kosm_DeassociateSubpicture;
	v->vaQueryDisplayAttributes = kosm_QueryDisplayAttributes;
	v->vaGetDisplayAttributes = kosm_GetDisplayAttributes;
	v->vaSetDisplayAttributes = kosm_SetDisplayAttributes;
	v->vaQuerySurfaceAttributes = kosm_QuerySurfaceAttributes;
	v->vaBufferInfo = kosm_BufferInfo;
	v->vaAcquireBufferHandle = kosm_AcquireBufferHandle;
	v->vaReleaseBufferHandle = kosm_ReleaseBufferHandle;
	v->vaExportSurfaceHandle = kosm_ExportSurfaceHandle;
	return VA_STATUS_SUCCESS;
}

#define KOSM_PASTE2(a, b)    a##b
#define KOSM_PASTE(a, b)     KOSM_PASTE2(a, b)
#define KOSM_VA_INIT_SYM     KOSM_PASTE(KOSM_PASTE(KOSM_PASTE(__vaDriverInit_, VA_MAJOR_VERSION), _), VA_MINOR_VERSION)

__attribute__((visibility("default"))) VAStatus KOSM_VA_INIT_SYM(VADriverContextP ctx) {
	return kosm_driver_init(ctx);
}

#if VA_MINOR_VERSION != 0
__attribute__((visibility("default"))) VAStatus __vaDriverInit_1_0(VADriverContextP ctx) {
	return kosm_driver_init(ctx);
}
#endif
