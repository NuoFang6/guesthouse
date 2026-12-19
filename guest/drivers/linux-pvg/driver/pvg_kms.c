// SPDX-License-Identifier: GPL-2.0
/*
 * The DRM side: one plane, one CRTC, one connector.
 *
 * A frame reaches the device in one of two ways. A buffer that is a surface
 * (pvg_gem.c) and fills the screen is shown from its own memory. Any other,
 * the kernel's console among them, is a GEM buffer of ordinary pages, and
 * what changed in it is copied into memory the scanout owns. This file
 * knows nothing of how either reaches the device: that is behind struct
 * pvg_scanout_ops (pvg_kosm_scanout.c).
 */

#include <linux/dma-fence.h>
#include <linux/dma-resv.h>
#include <linux/iosys-map.h>
#include <linux/moduleparam.h>
#include <linux/slab.h>

#include <drm/clients/drm_client_setup.h>
#include <drm/drm_atomic.h>
#include <drm/drm_atomic_helper.h>
#include <drm/drm_atomic_state_helper.h>
#include <drm/drm_blend.h>
#include <drm/drm_connector.h>
#include <drm/drm_crtc_helper.h>
#include <drm/drm_damage_helper.h>
#include <drm/drm_drv.h>
#include <drm/drm_encoder.h>
#include <drm/drm_fbdev_shmem.h>
#include <drm/drm_format_helper.h>
#include <drm/drm_fourcc.h>
#include <drm/drm_framebuffer.h>
#include <drm/drm_gem_atomic_helper.h>
#include <drm/drm_gem_framebuffer_helper.h>
#include <drm/drm_gem_shmem_helper.h>
#include <drm/drm_managed.h>
#include <drm/drm_modes.h>
#include <drm/drm_modeset_helper_vtables.h>
#include <drm/drm_print.h>
#include <drm/drm_probe_helper.h>
#include <drm/drm_property.h>
#include <drm/drm_vblank.h>
#include <drm/drm_vblank_helper.h>

#include "pvg.h"

/*
 * DRM's atomic state is struct drm_atomic_commit in newer kernels (7.2 and
 * Debian's 7.3 have it) and struct drm_atomic_state before (7.0). The
 * Makefile looks at the headers the module is built against.
 */
#ifdef PVG_DRM_ATOMIC_COMMIT
#define pvg_atomic_state drm_atomic_commit
#else
#define pvg_atomic_state drm_atomic_state
#endif

/*
 * The device shows four bytes a pixel: blue, green, red, and a fourth it
 * calls alpha. Buffers are taken with alpha or without, and the fourth byte
 * is not shown, since nothing lies behind the plane. A picture that is
 * copied gets the fourth byte set on the way; a buffer shown from its own
 * memory has there what its owner wrote, which was not seen to change the
 * picture.
 */
#define PVG_SCANOUT_FORMAT	DRM_FORMAT_ARGB8888

static const u32 pvg_plane_formats[] = {
	DRM_FORMAT_XRGB8888,
	/* What a compositor's clients draw. */
	DRM_FORMAT_ARGB8888,
	/*
	 * Where the helper shows RGBA16Float surfaces (protocol 1.11,
	 * pvg_kosm_fp16_pitch_align()): half floats, red first, linear scRGB,
	 * shown from the buffer's own surface only. The plane is made with
	 * the first two otherwise.
	 */
	DRM_FORMAT_XBGR16161616F,
	DRM_FORMAT_ABGR16161616F,
};
#define PVG_PLANE_FORMATS_8BIT	2

/* Whether the framebuffer's pixels are half floats (pvg_plane_formats). */
static bool pvg_fb_fp16(const struct drm_framebuffer *fb)
{
	return fb->format->format == DRM_FORMAT_XBGR16161616F ||
	       fb->format->format == DRM_FORMAT_ABGR16161616F;
}

static struct pvg_surface *pvg_plane_surface(struct pvg_device *pvg,
					     const struct drm_plane_state *plane_state);

static int pvg_plane_atomic_check(struct drm_plane *plane,
				  struct pvg_atomic_state *state)
{
	struct drm_plane_state *plane_state =
		drm_atomic_get_new_plane_state(state, plane);
	struct drm_crtc_state *crtc_state = NULL;

	if (plane_state->crtc)
		crtc_state = drm_atomic_get_new_crtc_state(state, plane_state->crtc);

	/*
	 * Half floats are not copied: such a frame is shown from its buffer's
	 * own surface, whole, or not at all. A surface of the other size of
	 * pixel than its framebuffer is neither.
	 */
	if (plane_state->fb && plane_state->crtc) {
		struct drm_framebuffer *fb = plane_state->fb;
		struct pvg_surface *surface = pvg_gem_surface(fb->obj[0]);

		if (surface && surface->cpp != fb->format->cpp[0])
			return -EINVAL;
		if (pvg_fb_fp16(fb) &&
		    !pvg_plane_surface(to_pvg(plane->dev), plane_state))
			return -EINVAL;
	}

	return drm_atomic_helper_check_plane_state(plane_state, crtc_state,
						   DRM_PLANE_NO_SCALING,
						   DRM_PLANE_NO_SCALING,
						   false, false);
}

/*
 * The buffer's surface, if the frame can be shown from it as it is: the
 * display takes a surface's size and shows all of it, so the framebuffer
 * has to be the whole surface and the plane the whole framebuffer.
 */
static struct pvg_surface *pvg_plane_surface(struct pvg_device *pvg,
					     const struct drm_plane_state *plane_state)
{
	const struct drm_framebuffer *fb = plane_state->fb;
	struct pvg_surface *surface;

	if (!fb)
		return NULL;
	surface = pvg_gem_surface(fb->obj[0]);
	if (!surface)
		return NULL;
	if (fb->offsets[0] || fb->pitches[0] != surface->pitch ||
	    fb->format->cpp[0] != surface->cpp ||
	    fb->width != surface->width || fb->height != surface->height ||
	    plane_state->src_x || plane_state->src_y ||
	    plane_state->src_w >> 16 != fb->width ||
	    plane_state->src_h >> 16 != fb->height)
		return NULL;
	return surface;
}

struct pvg_plane_state {
	struct drm_shadow_plane_state base;
	struct pvg_show_wait wait;
};

static inline struct pvg_plane_state *
to_pvg_plane_state(struct drm_plane_state *state)
{
	return container_of(state, struct pvg_plane_state, base.base);
}

static void pvg_plane_destroy_state(struct drm_plane *plane,
				    struct drm_plane_state *state)
{
	struct pvg_plane_state *pstate = to_pvg_plane_state(state);

	__drm_gem_destroy_shadow_plane_state(&pstate->base);
	kfree(pstate);
}

static void pvg_plane_reset(struct drm_plane *plane)
{
	struct pvg_plane_state *pstate;

	if (plane->state) {
		pvg_plane_destroy_state(plane, plane->state);
		plane->state = NULL;
	}
	pstate = kzalloc(sizeof(*pstate), GFP_KERNEL);
	if (!pstate)
		return;
	__drm_gem_reset_shadow_plane(plane, &pstate->base);
}

static struct drm_plane_state *
pvg_plane_duplicate_state(struct drm_plane *plane)
{
	struct pvg_plane_state *pstate;

	if (WARN_ON(!plane->state))
		return NULL;
	pstate = kzalloc(sizeof(*pstate), GFP_KERNEL);
	if (!pstate)
		return NULL;
	__drm_gem_duplicate_shadow_plane_state(plane, &pstate->base);
	/* A wait belongs to one commit's fence; the next commit starts clear. */
	return &pstate->base.base;
}

/*
 * A buffer's surface is told to the helper when it is first to be shown,
 * and keeps its id until the buffer is freed. When the helper supports
 * KOSM_FEATURE_SHOW_WAIT and the direct-scanout plane's in-fence is an
 * unsignaled Kosmodrom BYPASS_FENCE, hand the dependency to K_SHOW and clear
 * plane_state->fence so drm_atomic_helper_wait_for_fences() does not stall
 * the guest CPU on the render completion IRQ.
 */
static int pvg_plane_prepare_fb(struct drm_plane *plane,
				struct drm_plane_state *plane_state)
{
	struct pvg_device *pvg = to_pvg(plane->dev);
	struct pvg_plane_state *pstate = to_pvg_plane_state(plane_state);
	struct pvg_surface *surface;
	int idx, ret;

	memset(&pstate->wait, 0, sizeof(pstate->wait));
	ret = drm_gem_plane_helper_prepare_fb(plane, plane_state);
	if (ret)
		return ret;
	surface = pvg_plane_surface(pvg, plane_state);
	if (!surface)
		return 0;
	if (!drm_dev_enter(plane->dev, &idx))
		return -ENODEV;
	ret = pvg_surface_map(pvg, surface);
	drm_dev_exit(idx);
	if (ret)
		return ret;
	if (plane_state->fence &&
	    pvg_kosm_fence_extract(pvg, plane_state->fence, &pstate->wait)) {
		dma_fence_put(plane_state->fence);
		plane_state->fence = NULL;
	}
	return 0;
}

/*
 * Direct scanout buffers are read by the Mac's helper from guest physical
 * pages and never touched by the guest CPU during a flip, so skip the shadow
 * plane's vmap() for them.
 */
static int pvg_plane_begin_fb_access(struct drm_plane *plane,
				     struct drm_plane_state *plane_state)
{
	struct pvg_device *pvg = to_pvg(plane->dev);
	struct pvg_surface *surface = pvg_plane_surface(pvg, plane_state);

	if (surface && READ_ONCE(surface->id))
		return 0;
	return drm_gem_begin_shadow_fb_access(plane, plane_state);
}

static void pvg_plane_end_fb_access(struct drm_plane *plane,
				    struct drm_plane_state *plane_state)
{
	struct drm_shadow_plane_state *shadow =
		to_drm_shadow_plane_state(plane_state);

	if (!iosys_map_is_null(&shadow->map[0]))
		drm_gem_end_shadow_fb_access(plane, plane_state);
}

static void pvg_plane_atomic_update(struct drm_plane *plane,
				    struct pvg_atomic_state *state)
{
	struct pvg_device *pvg = to_pvg(plane->dev);
	struct pvg_scanout *scanout = &pvg->scanout;
	struct drm_plane_state *plane_state =
		drm_atomic_get_new_plane_state(state, plane);
	struct drm_plane_state *old_plane_state =
		drm_atomic_get_old_plane_state(state, plane);
	struct pvg_plane_state *pstate = to_pvg_plane_state(plane_state);
	struct drm_shadow_plane_state *shadow = &pstate->base;
	struct drm_framebuffer *fb = plane_state->fb;
	struct pvg_surface *surface;
	struct drm_atomic_helper_damage_iter iter;
	struct drm_rect damage, shown;
	int idx;

	if (!fb || !plane_state->visible)
		return;
	if (!drm_dev_enter(plane->dev, &idx))
		return;

	/* The part of the framebuffer that is the picture. */
	drm_rect_fp_to_int(&shown, &plane_state->src);
	surface = pvg_plane_surface(pvg, plane_state);
	if (surface && !surface->id)
		surface = NULL;
	if (!surface && scanout->ops->pixels(pvg))
		pvg_report(pvg, PVG_PICTURE_MEMORY, 0, -ENOMEM, 0,
			   "no memory to copy the picture into\n");

	drm_atomic_helper_damage_iter_init(&iter, old_plane_state, plane_state);
	drm_atomic_for_each_plane_damage(&iter, &damage) {
		struct iosys_map dst = IOSYS_MAP_INIT_VADDR(scanout->pixels);
		struct drm_rect at;

		pvg->frame_dirty = true;
		/* Half floats are never copied (atomic_check). */
		if (surface || !scanout->pixels || fb->format->cpp[0] != 4 ||
		    iosys_map_is_null(&shadow->data[0]))
			continue;
		/* Memory that holds nothing of the picture yet takes all of it. */
		if (scanout->pixels_fresh)
			damage = shown;
		at = damage;
		drm_rect_translate(&at, -shown.x1, -shown.y1);
		iosys_map_incr(&dst,
			       drm_fb_clip_offset(scanout->pitch,
						  drm_format_info(PVG_SCANOUT_FORMAT),
						  &at));
		/*
		 * Both formats of the plane are copied as XRGB: the fourth byte
		 * set. That is what drm_fb_blit() did for XRGB, which kernels
		 * from 7.0 on no longer have.
		 */
		drm_fb_xrgb8888_to_argb8888(&dst, &scanout->pitch, shadow->data, fb,
					    &damage, &shadow->fmtcnv_state);
		if (scanout->pixels_fresh) {
			scanout->pixels_fresh = false;
			break;
		}
	}
	/*
	 * The commit waited for the fences of the buffer's memory before it
	 * came here (or pipelined a BYPASS_FENCE wait onto K_SHOW), so a
	 * queued draw into it is ordered before display scanout. Count what
	 * would go out undrawn otherwise.
	 */
	if (surface && !pstate->wait.commit_no &&
	    !dma_resv_test_signaled(fb->obj[0]->resv, DMA_RESV_USAGE_WRITE))
		pvg->frames.undrawn++;
	pvg->frame_surface = surface;
	if (surface)
		pvg->frame_wait = pstate->wait;
	else
		memset(&pvg->frame_wait, 0, sizeof(pvg->frame_wait));
	drm_dev_exit(idx);
}

static const struct drm_plane_helper_funcs pvg_plane_helper_funcs = {
	.prepare_fb = pvg_plane_prepare_fb,
	.begin_fb_access = pvg_plane_begin_fb_access,
	.end_fb_access = pvg_plane_end_fb_access,
	.atomic_check = pvg_plane_atomic_check,
	.atomic_update = pvg_plane_atomic_update,
};

static const struct drm_plane_funcs pvg_plane_funcs = {
	.update_plane = drm_atomic_helper_update_plane,
	.disable_plane = drm_atomic_helper_disable_plane,
	.destroy = drm_plane_cleanup,
	.reset = pvg_plane_reset,
	.atomic_duplicate_state = pvg_plane_duplicate_state,
	.atomic_destroy_state = pvg_plane_destroy_state,
};

static const struct drm_plane_funcs pvg_cursor_funcs = {
	.update_plane = drm_atomic_helper_update_plane,
	.disable_plane = drm_atomic_helper_disable_plane,
	.destroy = drm_plane_cleanup,
	DRM_GEM_SHADOW_PLANE_FUNCS,
};

/*
 * The cursor plane. The helper is handed the cursor's picture and is told
 * where the cursor is and whether it shows; it is the host that draws it.
 */
static const u32 pvg_cursor_formats[] = {
	DRM_FORMAT_ARGB8888,
};

static int pvg_cursor_atomic_check(struct drm_plane *plane,
				   struct pvg_atomic_state *state)
{
	struct drm_plane_state *plane_state =
		drm_atomic_get_new_plane_state(state, plane);
	struct drm_crtc_state *crtc_state = NULL;
	int ret;

	if (plane_state->crtc)
		crtc_state = drm_atomic_get_new_crtc_state(state, plane_state->crtc);
	ret = drm_atomic_helper_check_plane_state(plane_state, crtc_state,
						  DRM_PLANE_NO_SCALING,
						  DRM_PLANE_NO_SCALING,
						  true, true);
	if (ret)
		return ret;
	if (plane_state->fb && (plane_state->fb->width > PVG_CURSOR_MAX_SIDE ||
				plane_state->fb->height > PVG_CURSOR_MAX_SIDE))
		return -EINVAL;
	return 0;
}

static void pvg_cursor_hide(struct pvg_device *pvg)
{
	if (!pvg->cursor_shown)
		return;
	pvg_kosm_display_cursor(pvg, false, 0, 0, NULL, 0, 0, 0, 0, 0);
	pvg->cursor_shown = false;
}

static void pvg_cursor_apply(struct drm_plane *plane,
			     struct drm_plane_state *plane_state, bool changed)
{
	struct pvg_device *pvg = to_pvg(plane->dev);
	struct drm_shadow_plane_state *shadow =
		to_drm_shadow_plane_state(plane_state);
	struct drm_framebuffer *fb = plane_state->fb;
	bool all = pvg_kosm_display_all(pvg);
	const void *pixels;
	int idx, x, y;

	if (!drm_dev_enter(plane->dev, &idx))
		return;
	if (!fb || !plane_state->visible) {
		pvg_cursor_hide(pvg);
		drm_dev_exit(idx);
		return;
	}

	if (!pvg->cursor_told || !all) {
		pvg_cursor_hide(pvg);
		changed = true;
	}
	/* drm_gem_fb_vmap() already includes fb->offsets[0] in shadow->data[0].vaddr. */
	pixels = shadow->data[0].vaddr;
	/* The cursor's place is where its hot spot is on the screen. */
	x = max(plane_state->crtc_x + max(plane_state->hotspot_x, 0), 0);
	y = max(plane_state->crtc_y + max(plane_state->hotspot_y, 0), 0);

	/*
	 * Place, picture and show are one record. One that did not go out is
	 * followed by the next.
	 */
	if (all &&
	    !pvg_kosm_display_cursor(pvg, true, x, y, changed ? pixels : NULL,
				     fb->pitches[0], fb->width, fb->height,
				     max(plane_state->hotspot_x, 0),
				     max(plane_state->hotspot_y, 0))) {
		pvg->cursor_told = true;
		pvg->cursor_shown = true;
	}
	drm_dev_exit(idx);
}

static void pvg_cursor_atomic_update(struct drm_plane *plane,
				     struct pvg_atomic_state *state)
{
	struct drm_plane_state *plane_state =
		drm_atomic_get_new_plane_state(state, plane);
	struct drm_plane_state *old_plane_state =
		drm_atomic_get_old_plane_state(state, plane);
	bool changed;

	/*
	 * A move alone leaves the picture as it was told. A helper that was
	 * not told last has an old picture or none, and is not showing the
	 * cursor.
	 */
	changed = plane_state->fb != old_plane_state->fb ||
		  drm_plane_get_damage_clips_count(plane_state) ||
		  plane_state->hotspot_x != old_plane_state->hotspot_x ||
		  plane_state->hotspot_y != old_plane_state->hotspot_y;
	pvg_cursor_apply(plane, plane_state, changed);
}

static int pvg_cursor_atomic_async_check(struct drm_plane *plane,
					 struct pvg_atomic_state *state
#ifdef PVG_DRM_ASYNC_CHECK_FLIP
					 , bool flip
#endif
					 )
{
	struct drm_plane_state *new_state =
		drm_atomic_get_new_plane_state(state, plane);
	struct drm_plane_state *old_state =
		drm_atomic_get_old_plane_state(state, plane);
	struct drm_crtc_state *crtc_state;

#ifdef PVG_DRM_ASYNC_CHECK_FLIP
	if (flip)
		return -EINVAL;
#endif
	if (!new_state->crtc || !new_state->fb || new_state->fb != old_state->fb)
		return -EINVAL;
	if (new_state->crtc_w != old_state->crtc_w ||
	    new_state->crtc_h != old_state->crtc_h ||
	    new_state->src_x != old_state->src_x ||
	    new_state->src_y != old_state->src_y ||
	    new_state->src_w != old_state->src_w ||
	    new_state->src_h != old_state->src_h)
		return -EINVAL;
	if (new_state->fb->width > PVG_CURSOR_MAX_SIDE ||
	    new_state->fb->height > PVG_CURSOR_MAX_SIDE)
		return -EINVAL;
	crtc_state = drm_atomic_get_new_crtc_state(state, new_state->crtc);
	if (!crtc_state)
		return -EINVAL;
	return drm_atomic_helper_check_plane_state(new_state, crtc_state,
						   DRM_PLANE_NO_SCALING,
						   DRM_PLANE_NO_SCALING,
						   true, true);
}

static void pvg_cursor_atomic_async_update(struct drm_plane *plane,
					   struct pvg_atomic_state *state)
{
	struct drm_plane_state *new_state =
		drm_atomic_get_new_plane_state(state, plane);
	struct drm_plane_state *old_state = plane->state;
	bool changed;

	changed = drm_plane_get_damage_clips_count(new_state) ||
		  new_state->hotspot_x != old_state->hotspot_x ||
		  new_state->hotspot_y != old_state->hotspot_y;

	old_state->src_x = new_state->src_x;
	old_state->src_y = new_state->src_y;
	old_state->src_w = new_state->src_w;
	old_state->src_h = new_state->src_h;
	old_state->crtc_x = new_state->crtc_x;
	old_state->crtc_y = new_state->crtc_y;
	old_state->crtc_w = new_state->crtc_w;
	old_state->crtc_h = new_state->crtc_h;
	old_state->src = new_state->src;
	old_state->dst = new_state->dst;
	old_state->hotspot_x = new_state->hotspot_x;
	old_state->hotspot_y = new_state->hotspot_y;
	old_state->visible = new_state->visible;

	pvg_cursor_apply(plane, new_state, changed);
}

static void pvg_cursor_atomic_disable(struct drm_plane *plane,
				      struct pvg_atomic_state *state)
{
	struct pvg_device *pvg = to_pvg(plane->dev);
	int idx;

	if (!drm_dev_enter(plane->dev, &idx))
		return;
	pvg_cursor_hide(pvg);
	drm_dev_exit(idx);
}

static const struct drm_plane_helper_funcs pvg_cursor_helper_funcs = {
	DRM_GEM_SHADOW_PLANE_HELPER_FUNCS,
	.atomic_check = pvg_cursor_atomic_check,
	.atomic_update = pvg_cursor_atomic_update,
	.atomic_disable = pvg_cursor_atomic_disable,
	.atomic_async_check = pvg_cursor_atomic_async_check,
	.atomic_async_update = pvg_cursor_atomic_async_update,
};

static enum drm_mode_status
pvg_crtc_mode_valid(struct drm_crtc *crtc, const struct drm_display_mode *mode)
{
	/* The display shows a picture of any size that is not too large. */
	return (u64)pvg_surface_pitch(mode->hdisplay) * mode->vdisplay > PVG_SURFACE_MAX_BYTES ?
	       MODE_MEM : MODE_OK;
}

static void pvg_crtc_atomic_enable(struct drm_crtc *crtc,
				   struct pvg_atomic_state *state)
{
	struct pvg_device *pvg = to_pvg(crtc->dev);
	struct drm_crtc_state *crtc_state =
		drm_atomic_get_new_crtc_state(state, crtc);
	const struct pvg_mode mode = {
		.width = crtc_state->mode.hdisplay,
		.height = crtc_state->mode.vdisplay,
	};
	int idx, ret;

	if (!drm_dev_enter(crtc->dev, &idx))
		return;
	ret = pvg_hotplug_enable(pvg, &mode);
	if (ret) {
		pvg_report(pvg, PVG_MODE_NOT_SET, mode.width, mode.height, ret,
			   "mode %ux%u not set: %d\n", mode.width, mode.height, ret);
	} else {
		drm_info(crtc->dev, "showing %ux%u\n", mode.width, mode.height);
		pvg->shown = mode;
		pvg_event(pvg, PVG_MODE_SET, mode.width, mode.height, 0);
	}
	drm_dev_exit(idx);

	drm_crtc_vblank_atomic_enable(crtc, state);
}

/*
 * Has the device show the commit's frame, and sees to the commit's event.
 * The device says when it has shown the frame, and the event waits for that
 * word; for a commit that changed no pixel it is left to the vblank timer.
 */
static void pvg_crtc_atomic_flush(struct drm_crtc *crtc,
				  struct pvg_atomic_state *state)
{
	struct pvg_device *pvg = to_pvg(crtc->dev);
	struct pvg_scanout *scanout = &pvg->scanout;
	struct pvg_surface *surface = pvg->frame_surface;
	struct pvg_show_wait wait = pvg->frame_wait;
	bool dirty = pvg->frame_dirty && (surface || scanout->pixels);
	int idx;

	pvg->frame_dirty = false;
	pvg->frame_surface = NULL;
	memset(&pvg->frame_wait, 0, sizeof(pvg->frame_wait));
	if (dirty && drm_dev_enter(crtc->dev, &idx)) {
		pvg_flip_take(pvg, crtc->state);
		if (scanout->ops->flush(pvg, surface, wait.commit_no ? &wait : NULL)) {
			/* No frame went out, so no word will come for it. */
			pvg_flip_cancel(pvg);
		} else if (surface) {
			pvg->frames.direct++;
		} else {
			pvg->frames.copied++;
		}
		drm_dev_exit(idx);
	}
	if (crtc->state->event) {
		if (crtc->state->async_flip) {
			spin_lock_irq(&crtc->dev->event_lock);
			if (crtc->state->event) {
				drm_crtc_send_vblank_event(crtc, crtc->state->event);
				crtc->state->event = NULL;
			}
			spin_unlock_irq(&crtc->dev->event_lock);
		} else {
			pvg->flips.by_timer++;
		}
	}
	drm_crtc_vblank_atomic_flush(crtc, state);
}

static void pvg_crtc_atomic_disable(struct drm_crtc *crtc,
				    struct pvg_atomic_state *state)
{
	struct pvg_device *pvg = to_pvg(crtc->dev);
	struct drm_crtc_state *next = drm_atomic_get_new_crtc_state(state, crtc);
	int idx;

	drm_crtc_vblank_atomic_disable(crtc, state);

	/*
	 * With the CRTC off there is no flush that would send the commit's
	 * event, so it goes out here.
	 */
	spin_lock_irq(&crtc->dev->event_lock);
	if (next->event && !next->active) {
		drm_crtc_send_vblank_event(crtc, next->event);
		next->event = NULL;
	}
	spin_unlock_irq(&crtc->dev->event_lock);

	/* A new surface of the new size is the modeset. Keep the current
	 * picture until the commit flushes that surface. */
	if (next->active || pvg_hotplug_defer_blank(pvg, next->enable))
		return;
	if (!drm_dev_enter(crtc->dev, &idx))
		return;
	pvg->scanout.ops->disable(pvg);
	drm_dev_exit(idx);
}

static const struct drm_crtc_helper_funcs pvg_crtc_helper_funcs = {
	.mode_valid = pvg_crtc_mode_valid,
	.atomic_check = drm_crtc_helper_atomic_check,
	.atomic_flush = pvg_crtc_atomic_flush,
	.atomic_enable = pvg_crtc_atomic_enable,
	.atomic_disable = pvg_crtc_atomic_disable,
};

static const struct drm_crtc_funcs pvg_crtc_funcs = {
	.reset = drm_atomic_helper_crtc_reset,
	.destroy = drm_crtc_cleanup,
	.set_config = drm_atomic_helper_set_config,
	.page_flip = drm_atomic_helper_page_flip,
	.atomic_duplicate_state = drm_atomic_helper_crtc_duplicate_state,
	.atomic_destroy_state = drm_atomic_helper_crtc_destroy_state,
	/*
	 * The device has no vblank. A timer at the mode's rate stands in for
	 * one: it gives the counts and times, and ends the page flips that
	 * the device's own word does not end.
	 */
	DRM_CRTC_VBLANK_TIMER_FUNCS,
};

static const struct drm_encoder_funcs pvg_encoder_funcs = {
	.destroy = drm_encoder_cleanup,
};

static int pvg_connector_get_modes(struct drm_connector *connector)
{
	struct pvg_device *pvg = to_pvg(connector->dev);
	struct pvg_scanout *scanout = &pvg->scanout;
	struct pvg_mode modes[PVG_MAX_MODES];
	unsigned int i, mode_count, count = 0;

	mutex_lock(&scanout->modes_lock);
	mode_count = scanout->mode_count;
	memcpy(modes, scanout->modes, sizeof(modes));
	mutex_unlock(&scanout->modes_lock);

	for (i = 0; i < mode_count; i++) {
		/* The device has sizes and a rate; the timings are made up. */
		const struct drm_display_mode timing = {
			DRM_MODE_INIT(modes[i].refresh ?: 60, modes[i].width,
				      modes[i].height, 0, 0)
		};
		struct drm_display_mode *mode;

		mode = drm_mode_duplicate(connector->dev, &timing);
		if (!mode)
			continue;
		/* The host lists the size of its window first. */
		if (i == 0)
			mode->type |= DRM_MODE_TYPE_PREFERRED;
		drm_mode_set_name(mode);
		drm_mode_probed_add(connector, mode);
		count++;
	}
	return count;
}

static const struct drm_connector_helper_funcs pvg_connector_helper_funcs = {
	.get_modes = pvg_connector_get_modes,
};

static const struct drm_connector_funcs pvg_connector_funcs = {
	.reset = drm_atomic_helper_connector_reset,
	.detect = pvg_hotplug_detect,
	.fill_modes = drm_helper_probe_single_connector_modes,
	.destroy = drm_connector_cleanup,
	.atomic_duplicate_state = drm_atomic_helper_connector_duplicate_state,
	.atomic_destroy_state = drm_atomic_helper_connector_destroy_state,
};

/*
 * What a compositor reads of a virtual display: that the modes change with
 * the host's window, so it reads them again at a hotplug event, and where
 * the output lies, which is at 0, 0. As qxl and vmwgfx have them.
 */
static int pvg_connector_properties(struct pvg_device *pvg)
{
	struct drm_device *drm = &pvg->drm;
	struct drm_property *hotplug;
	int ret;

	ret = drm_mode_create_suggested_offset_properties(drm);
	if (ret)
		return ret;
	hotplug = drm_property_create_range(drm, DRM_MODE_PROP_IMMUTABLE,
					    "hotplug_mode_update", 0, 1);
	if (!hotplug)
		return -ENOMEM;
	drm_object_attach_property(&pvg->connector.base, hotplug, 1);
	drm_object_attach_property(&pvg->connector.base,
				   drm->mode_config.suggested_x_property, 0);
	drm_object_attach_property(&pvg->connector.base,
				   drm->mode_config.suggested_y_property, 0);
	return 0;
}

static const struct drm_mode_config_funcs pvg_mode_config_funcs = {
	.fb_create = drm_gem_fb_create_with_dirty,
	.atomic_check = drm_atomic_helper_check,
	.atomic_commit = drm_atomic_helper_commit,
};

/*
 * The CRTC is enabled before the planes are updated, so that the first
 * picture of a mode is copied into the memory that mode is shown from.
 *
 * A commit then waits for the vblank timer's next tick before it is cleaned
 * up, which is what keeps commits to the timer's pace. Where flips are to
 * end by the device's word alone, or adaptive sync is on, it waits for the
 * flip's end and no longer.
 */
static void pvg_atomic_commit_tail(struct pvg_atomic_state *state)
{
	struct drm_device *drm = state->dev;
	struct pvg_device *pvg = to_pvg(drm);
	struct drm_crtc_state *new_crtc = drm_atomic_get_new_crtc_state(state, &pvg->crtc);
	bool wait_flip;

	drm_atomic_helper_commit_modeset_disables(drm, state);
	drm_atomic_helper_commit_modeset_enables(drm, state);
	drm_atomic_helper_commit_planes(drm, state, DRM_PLANE_COMMIT_ACTIVE_ONLY);
	drm_atomic_helper_fake_vblank(state);
	/* Read the commit's CRTC state before hw_done() allows a later commit
	 * to replace and free it. */
	wait_flip = pvg_flip_commit_waits(pvg, new_crtc ? new_crtc : pvg->crtc.state);
	drm_atomic_helper_commit_hw_done(state);
	if (wait_flip)
		drm_atomic_helper_wait_for_flip_done(drm, state);
	else
		drm_atomic_helper_wait_for_vblanks(drm, state);
	drm_atomic_helper_cleanup_planes(drm, state);
}

static const struct drm_mode_config_helper_funcs pvg_mode_config_helper_funcs = {
	.atomic_commit_tail = pvg_atomic_commit_tail,
};

/*
 * The file's Kosmodrom context ends while the file's handles are still
 * there: DRM closes the handles before it calls the driver, so the driver's
 * part comes first.
 */
static int pvg_drm_release(struct inode *inode, struct file *filp)
{
	pvg_kosm_file_close(filp->private_data);
	return drm_release(inode, filp);
}

/* Kosmodrom's mappings lie above all of GEM's offsets (pvg_kosm.c). */
static int pvg_drm_mmap(struct file *filp, struct vm_area_struct *vma)
{
	if (pvg_kosm_owns_mmap(vma))
		return pvg_kosm_mmap(filp, vma);
	return drm_gem_mmap(filp, vma);
}

static const struct file_operations pvg_drm_fops = {
	.owner = THIS_MODULE,
	.open = drm_open,
	.release = pvg_drm_release,
	.unlocked_ioctl = drm_ioctl,
	.compat_ioctl = drm_compat_ioctl,
	.poll = drm_poll,
	.read = drm_read,
	.llseek = noop_llseek,
	.mmap = pvg_drm_mmap,
	.fop_flags = FOP_UNSIGNED_OFFSET,
};

const struct drm_driver pvg_drm_driver = {
	/*
	 * The cursor is drawn by the host where the host's pointer is, so a
	 * program that uses the cursor plane has to say where the hot spot is.
	 * DRM's sync objects, binary and timeline, are for a program that
	 * keeps its fences in them.
	 */
	.driver_features = DRIVER_GEM | DRIVER_MODESET | DRIVER_ATOMIC |
			   DRIVER_CURSOR_HOTSPOT | DRIVER_RENDER |
			   DRIVER_SYNCOBJ | DRIVER_SYNCOBJ_TIMELINE,
	.fops = &pvg_drm_fops,
	.open = pvg_file_open,
	.postclose = pvg_file_postclose,
	.ioctls = pvg_ioctls,
	.num_ioctls = PVG_IOCTL_COUNT,
	.gem_prime_import = pvg_prime_import,
	.dumb_create = pvg_gem_dumb_create,
	DRM_FBDEV_SHMEM_DRIVER_OPS,
	.name = KBUILD_MODNAME,
	.desc = "Guesthouse graphics on a Mac host",
	.major = 0,
	.minor = 3,
};

/* Sets the display up. */
int pvg_kms_init(struct pvg_device *pvg)
{
	struct pvg_scanout *scanout = &pvg->scanout;
	struct drm_device *drm = &pvg->drm;
	const struct pvg_scanout_ops *ops = &pvg_kosm_scanout_ops;
	int ret;

	mutex_init(&scanout->modes_lock);
	pvg_flip_init(pvg);
	pvg_hotplug_init(pvg);

	scanout->ops = ops;
	ret = ops->init(pvg);
	if (ret)
		return ret;

	ret = drmm_mode_config_init(drm);
	if (ret)
		goto err_scanout;

	drm->mode_config.funcs = &pvg_mode_config_funcs;
	drm->mode_config.helper_private = &pvg_mode_config_helper_funcs;
	drm->mode_config.preferred_depth = 24;
	drm->mode_config.min_width = 1;
	drm->mode_config.min_height = 1;
	drm->mode_config.max_width = PVG_MAX_SIDE;
	drm->mode_config.max_height = PVG_MAX_SIDE;
	drm->mode_config.async_page_flip = true;

	ret = drm_universal_plane_init(drm, &pvg->plane, 1, &pvg_plane_funcs,
				       pvg_plane_formats,
				       pvg_kosm_fp16_pitch_align(pvg) ?
				       ARRAY_SIZE(pvg_plane_formats) : PVG_PLANE_FORMATS_8BIT,
				       NULL, DRM_PLANE_TYPE_PRIMARY, NULL);
	if (ret)
		goto err_scanout;
	drm_plane_helper_add(&pvg->plane, &pvg_plane_helper_funcs);
	/* With black behind the primary plane, premultiplied and opaque
	 * pixels both show the stored RGB unchanged. */
	ret = drm_plane_create_blend_mode_property(&pvg->plane,
			BIT(DRM_MODE_BLEND_PREMULTI) | BIT(DRM_MODE_BLEND_PIXEL_NONE));
	if (ret)
		goto err_scanout;
	drm_plane_enable_fb_damage_clips(&pvg->plane);

	ret = drm_universal_plane_init(drm, &pvg->cursor, 1, &pvg_cursor_funcs,
				       pvg_cursor_formats,
				       ARRAY_SIZE(pvg_cursor_formats),
				       NULL, DRM_PLANE_TYPE_CURSOR, NULL);
	if (ret)
		goto err_scanout;
	drm_plane_helper_add(&pvg->cursor, &pvg_cursor_helper_funcs);
	/* The host composites the cursor as premultiplied BGRA. */
	ret = drm_plane_create_blend_mode_property(&pvg->cursor,
			BIT(DRM_MODE_BLEND_PREMULTI));
	if (ret)
		goto err_scanout;
	drm->mode_config.cursor_width = 64;
	drm->mode_config.cursor_height = 64;

	ret = drm_crtc_init_with_planes(drm, &pvg->crtc, &pvg->plane, &pvg->cursor,
					&pvg_crtc_funcs, NULL);
	if (ret)
		goto err_scanout;
	drm_crtc_helper_add(&pvg->crtc, &pvg_crtc_helper_funcs);

	ret = drm_encoder_init(drm, &pvg->encoder, &pvg_encoder_funcs,
			       DRM_MODE_ENCODER_VIRTUAL, NULL);
	if (ret)
		goto err_scanout;
	pvg->encoder.possible_crtcs = drm_crtc_mask(&pvg->crtc);

	ret = drm_connector_init(drm, &pvg->connector, &pvg_connector_funcs,
				 DRM_MODE_CONNECTOR_VIRTUAL);
	if (ret)
		goto err_scanout;
	drm_connector_helper_add(&pvg->connector, &pvg_connector_helper_funcs);
	ret = drm_connector_attach_encoder(&pvg->connector, &pvg->encoder);
	if (ret)
		goto err_scanout;
	ret = pvg_connector_properties(pvg);
	if (ret)
		goto err_scanout;
	ret = pvg_flip_offer_vrr(pvg);
	if (ret)
		goto err_scanout;

	ret = drm_vblank_init(drm, 1);
	if (ret)
		goto err_scanout;

	drm_mode_config_reset(drm);

	ret = drm_dev_register(drm, 0);
	if (ret)
		goto err_scanout;

	pvg_take_over_firmware(pvg);
	mutex_lock(&scanout->modes_lock);
	if (scanout->mode_count)
		pvg->preferred = scanout->modes[0];
	memcpy(pvg->settled, scanout->modes, sizeof(pvg->settled));
	pvg->settled_count = scanout->mode_count;
	WRITE_ONCE(pvg->kms, true);
	mutex_unlock(&scanout->modes_lock);
	pvg_kosm_display_attach(pvg);
	drm_client_setup(drm, NULL);
	return 0;

err_scanout:
	ops->fini(pvg);
	return ret;
}

void pvg_kms_exit(struct pvg_device *pvg)
{
	WRITE_ONCE(pvg->kms, false);
	pvg_hotplug_fini(pvg);
	pvg_kosm_display_detach(pvg);
	drm_dev_unplug(&pvg->drm);
	drm_atomic_helper_shutdown(&pvg->drm);

	pvg_flip_exit(pvg);

	pvg->scanout.ops->fini(pvg);
}
