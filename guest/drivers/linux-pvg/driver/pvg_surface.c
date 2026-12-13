// SPDX-License-Identifier: GPL-2.0
/*
 * Surfaces: pictures in guest memory that the Mac's helper lays a texture
 * over and the display shows. The memory is pages of 16 KiB anywhere in the
 * guest, pinned from the start, since the host maps it by its physical
 * address. How the helper is told of one is pvg_kosm_surface.c.
 */

#include <linux/mm.h>
#include <linux/slab.h>
#include <linux/vmalloc.h>

#include "pvg.h"

static void pvg_surface_free_pages(struct pvg_surface *surface)
{
	unsigned int i;

	for (i = 0; i < surface->page_count; i++) {
		if (surface->pages[i])
			__free_page(surface->pages[i]);
	}
	kvfree(surface->pages);
}

/*
 * Makes a surface of zeroed memory: four bytes a pixel, or RGBA16Float,
 * eight, with rows aligned as the helper said it takes them
 * (pvg_kosm_fp16_pitch_align(), which is 0 where it cannot show them). Each
 * page of the Mac's is a block of the page allocator, which aligns a block
 * to its own size, split into the guest's pages so that each can be mapped
 * by itself.
 */
struct pvg_surface *pvg_surface_create(struct pvg_device *pvg, u32 width,
				       u32 height, u32 format)
{
	struct pvg_surface *surface;
	unsigned int blocks, i, j;
	u32 pitch, align;

	if (!width || !height || width > U16_MAX || height > U16_MAX)
		return ERR_PTR(-EINVAL);
	switch (format) {
	case PVG_SURFACE_BGRA8:
		pitch = pvg_surface_pitch(width);
		break;
	case PVG_SURFACE_RGBA16F:
		align = pvg_kosm_fp16_pitch_align(pvg);
		if (!align)
			return ERR_PTR(-EOPNOTSUPP);
		pitch = ALIGN(width * 8, align);
		break;
	default:
		return ERR_PTR(-EINVAL);
	}

	surface = kzalloc(sizeof(*surface), GFP_KERNEL);
	if (!surface)
		return ERR_PTR(-ENOMEM);
	surface->width = width;
	surface->height = height;
	surface->pitch = pitch;
	surface->format = format;
	surface->cpp = format == PVG_SURFACE_RGBA16F ? 8 : 4;
	surface->bytes = ALIGN((size_t)surface->pitch * height, PVG_PAGE_SIZE);
	if (surface->bytes > PVG_SURFACE_MAX_BYTES) {
		kfree(surface);
		return ERR_PTR(-EINVAL);
	}
	blocks = surface->bytes >> PVG_PAGE_SHIFT;
	surface->page_count = blocks * PVG_PAGE_PAGES;

	surface->pages = kvcalloc(surface->page_count, sizeof(*surface->pages),
				  GFP_KERNEL);
	if (!surface->pages)
		goto err;

	for (i = 0; i < blocks; i++) {
		struct page *block = alloc_pages(GFP_KERNEL | __GFP_ZERO,
						 PVG_PAGE_ORDER);

		if (!block)
			goto err;
		split_page(block, PVG_PAGE_ORDER);
		for (j = 0; j < PVG_PAGE_PAGES; j++)
			surface->pages[i * PVG_PAGE_PAGES + j] = block + j;
	}

	surface->vaddr = vmap(surface->pages, surface->page_count, VM_MAP,
			      PAGE_KERNEL);
	if (!surface->vaddr)
		goto err;
	INIT_LIST_HEAD(&surface->link);
	return surface;

err:
	if (surface->pages)
		pvg_surface_free_pages(surface);
	kfree(surface);
	return ERR_PTR(-ENOMEM);
}

/* Gives the memory back: for a surface the helper knows nothing of (any more). */
void pvg_surface_release(struct pvg_surface *surface)
{
	vunmap(surface->vaddr);
	pvg_surface_free_pages(surface);
	kfree(surface);
}

/*
 * Gives the surface up. One the helper was told of is the helper's to let
 * go of: its memory goes back once the helper has answered.
 */
void pvg_surface_destroy(struct pvg_device *pvg, struct pvg_surface *surface)
{
	if (!surface)
		return;
	if (!surface->id) {
		pvg_surface_release(surface);
		return;
	}
	/* The display is not shown again an id that is gone. */
	cmpxchg(&pvg->kosm_shown, surface->id, 0);
	pvg_kosm_surface_destroy(pvg, surface);
}

/*
 * Tells the helper of the surface, which gives it its id. A surface shared
 * by PRIME can be told by two files at once, so whether it has an id is
 * asked again under Kosmodrom's lock.
 */
int pvg_surface_map(struct pvg_device *pvg, struct pvg_surface *surface)
{
	if (READ_ONCE(surface->id))
		return 0;
	if (!pvg_kosm_surfaces(pvg))
		return -ENODEV;
	return pvg_kosm_surface_map(pvg, surface);
}
