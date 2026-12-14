// SPDX-License-Identifier: MIT
//
// Reserved resources still have committed backing. The optional mapping
// path in umd12_remap.c handles a limited set of NULL transitions.
// All other mappings retain the committed fallback. GetMipPacking uses
// the standard tile shapes for the runtime's GetResourceTiling sums.

#include "umd12.h"

#define TILE_BYTES	65536

// Bytes per element (texel, or block for block-compressed formats) and the
// block's width, enough for the standard tile shapes.
UINT umd12_element_bytes(DXGI_FORMAT f, UINT *block)
{
	*block = 1;
	if (f >= DXGI_FORMAT_R32G32B32A32_TYPELESS && f <= DXGI_FORMAT_R32G32B32A32_SINT)
		return 16;
	if (f >= DXGI_FORMAT_R32G32B32_TYPELESS && f <= DXGI_FORMAT_R32G32B32_SINT)
		return 12;
	if (f >= DXGI_FORMAT_R16G16B16A16_TYPELESS && f <= DXGI_FORMAT_X32_TYPELESS_G8X24_UINT)
		return 8;
	if (f >= DXGI_FORMAT_R10G10B10A2_TYPELESS && f <= DXGI_FORMAT_X24_TYPELESS_G8_UINT)
		return 4;
	if (f >= DXGI_FORMAT_R8G8_TYPELESS && f <= DXGI_FORMAT_R16_SINT)
		return 2;
	if (f >= DXGI_FORMAT_R8_TYPELESS && f <= DXGI_FORMAT_A8_UNORM)
		return 1;
	if ((f >= DXGI_FORMAT_BC1_TYPELESS && f <= DXGI_FORMAT_BC1_UNORM_SRGB) ||
	    (f >= DXGI_FORMAT_BC4_TYPELESS && f <= DXGI_FORMAT_BC4_SNORM)) {
		*block = 4;
		return 8;
	}
	if ((f >= DXGI_FORMAT_BC2_TYPELESS && f <= DXGI_FORMAT_BC3_UNORM_SRGB) ||
	    (f >= DXGI_FORMAT_BC5_TYPELESS && f <= DXGI_FORMAT_BC5_SNORM) ||
	    (f >= DXGI_FORMAT_BC6H_TYPELESS && f <= DXGI_FORMAT_BC7_UNORM_SRGB)) {
		*block = 4;
		return 16;
	}
	if (f == DXGI_FORMAT_B5G6R5_UNORM || f == DXGI_FORMAT_B5G5R5A1_UNORM ||
	    f == DXGI_FORMAT_B4G4R4A4_UNORM)
		return 2;
	return 4;
}

// The standard 64 KB tile of a 2D texture, in elements.
static void tile_shape(UINT bytes, UINT *w, UINT *h)
{
	switch (bytes) {
	case 1: *w = 256; *h = 256; break;
	case 2: *w = 256; *h = 128; break;
	case 8: *w = 128; *h = 64; break;
	case 16: *w = 64; *h = 64; break;
	default: *w = 128; *h = 128; break;
	}
}

// CopyTiles uses a linear 64 KiB footprint per tile in the buffer. Use
// the same shape as GetMipPacking. Only single-plane colour formats with
// known element sizes can use this path.
BOOL umd12_tile_footprint(DXGI_FORMAT format, UINT w, UINT h,
			  D3D12DDIARG_PHYSICAL_SUBRESOURCE_PITCHED_LAYOUT *layout)
{
	UINT block, bytes = umd12_element_bytes(format, &block);
	UINT tw, th;

	switch (format) {
	case DXGI_FORMAT_R8_UNORM:
	case DXGI_FORMAT_R8G8_UNORM:
	case DXGI_FORMAT_R8G8B8A8_UNORM:
	case DXGI_FORMAT_R8G8B8A8_UNORM_SRGB:
	case DXGI_FORMAT_B8G8R8A8_UNORM:
	case DXGI_FORMAT_B8G8R8A8_UNORM_SRGB:
	case DXGI_FORMAT_R16G16B16A16_FLOAT:
	case DXGI_FORMAT_R32G32B32A32_FLOAT:
		break;
	default:
		// BC1 through BC7. Both sides must end on block boundaries
		// even when the last tile of the mip is only partly filled.
		if (block != 4 || w % block || h % block)
			return FALSE;
	}
	tile_shape(bytes, &tw, &th);
	if (w < tw * block || h < th * block)
		return FALSE; // Packed mip tail.
	layout->Format = format;
	layout->PhysicalWidth = tw * block;
	layout->PhysicalHeight = th * block;
	layout->PhysicalDepth = 1;
	layout->Pitch = tw * bytes;
	layout->SlicePitch = TILE_BYTES;
	return TRUE;
}

// Mips smaller than a tile in either direction are packed together at the
// end (3D textures are taken by their width and height only).
static void APIENTRY get_mip_packing12(D3D12DDI_HDEVICE h, D3D12DDI_HRESOURCE hres,
				       UINT *packed_mips, UINT *tiles_for_packed)
{
	UMD12_RESOURCE *r = hres.pDrvPrivate;
	UINT64 packed_bytes = 0;
	UINT block, bytes, tw, th, mip, first_packed;

	UNREFERENCED_PARAMETER(h);
	if (packed_mips)
		*packed_mips = 0;
	if (tiles_for_packed)
		*tiles_for_packed = 0;
	if (!r || r->desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER)
		return;
	bytes = umd12_element_bytes(r->desc.Format, &block);
	tile_shape(bytes, &tw, &th);
	first_packed = r->desc.MipLevels;
	for (mip = 0; mip < r->desc.MipLevels; mip++) {
		UINT64 w = r->desc.Width >> mip, hh = r->desc.Height >> mip;
		UINT64 ew = ((w ? w : 1) + block - 1) / block, eh = ((hh ? hh : 1) + block - 1) / block;

		if (mip < first_packed && (ew < tw || eh < th))
			first_packed = mip;
		if (mip >= first_packed)
			packed_bytes += ew * eh * bytes;
	}
	if (packed_mips)
		*packed_mips = r->desc.MipLevels - first_packed;
	if (tiles_for_packed && first_packed < r->desc.MipLevels)
		*tiles_for_packed = (UINT)((packed_bytes + TILE_BYTES - 1) / TILE_BYTES);
}

// A reserved resource: committed in the default heap.
HRESULT umd12_create_reserved(UMD12_DEVICE *dev, UMD12_RESOURCE *r,
			      const D3D12DDIARG_CREATERESOURCE_0003 *res_args)
{
	D3D12_HEAP_PROPERTIES hp = { D3D12_HEAP_TYPE_DEFAULT, D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
				     D3D12_MEMORY_POOL_UNKNOWN, 1, 1 };
	HRESULT hr;

	r->desc.Layout = D3D12_TEXTURE_LAYOUT_UNKNOWN;
	if (r->desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER)
		r->desc.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
	hr = ID3D12Device_CreateCommittedResource(dev->inner, &hp, D3D12_HEAP_FLAG_NONE, &r->desc,
						  umd12_res_states(res_args->InitialResourceState),
						  NULL, &IID_ID3D12Resource, (void **)&r->inner);
	if (SUCCEEDED(hr)) {
		r->owns_inner = TRUE;
		umd12_tiles_init(r);
	}
	umd_logf("umd12 reserved resource %ux%ux%u format %u made committed (stand-in) hr=%x",
		 (ULONG64)r->desc.Width, (ULONG64)r->desc.Height, (ULONG64)r->desc.DepthOrArraySize,
		 (ULONG64)r->desc.Format, (ULONG64)(ULONG)hr);
	return hr;
}

static volatile LONG mappings_logged;

static void APIENTRY update_tile_mappings12(D3D12DDI_HCOMMANDQUEUE hq, D3D12DDI_HRESOURCE hres,
					    UINT regions,
					    const D3D12DDI_TILED_RESOURCE_COORDINATE *starts,
					    const D3D12DDI_TILE_REGION_SIZE *sizes,
					    D3D12DDI_HHEAP heap, UINT ranges,
					    const D3D12DDI_TILE_RANGE_FLAGS *range_flags,
					    const UINT *heap_offsets, const UINT *tile_counts,
					    D3D12DDI_TILE_MAPPING_FLAGS flags)
{
	UMD12_RESOURCE *r = hres.pDrvPrivate;

	if (r && r->tiles && hq.pDrvPrivate &&
	    umd12_tiles_update(hq.pDrvPrivate, r, regions, starts, sizes, heap.pDrvPrivate,
				ranges, range_flags, heap_offsets, tile_counts, flags))
		return;
	if (umd_log_on() && InterlockedIncrement(&mappings_logged) <= 16) {
		UINT i, mask = 0;

		// Record requested range kinds even when emulation is off.
		// A zero flag is the ordinary sequential heap mapping.
		for (i = 0; i < ranges; i++) {
			UINT kind = range_flags ? range_flags[i] : D3D12DDI_TILE_RANGE_FLAG_NONE;

			switch (kind) {
			case D3D12DDI_TILE_RANGE_FLAG_NONE: mask |= 1; break;
			case D3D12DDI_TILE_RANGE_FLAG_NULL: mask |= 2; break;
			case D3D12DDI_TILE_RANGE_FLAG_SKIP: mask |= 4; break;
			case D3D12DDI_TILE_RANGE_FLAG_REUSE_SINGLE_TILE: mask |= 8; break;
			default: mask |= 16; break;
			}
		}
		umd_logf("umd12 tile request range mask %u", (ULONG64)mask);
		umd_logf("umd12 UpdateTileMappings regions %u ranges %u (all committed, nothing to do)",
			 (ULONG64)regions, (ULONG64)ranges);
	}
}

static void APIENTRY copy_tile_mappings12(D3D12DDI_HCOMMANDQUEUE hq, D3D12DDI_HRESOURCE dst,
					  const D3D12DDI_TILED_RESOURCE_COORDINATE *dst_start,
					  D3D12DDI_HRESOURCE src,
					  const D3D12DDI_TILED_RESOURCE_COORDINATE *src_start,
					  const D3D12DDI_TILE_REGION_SIZE *size,
					  D3D12DDI_TILE_MAPPING_FLAGS flags)
{
	umd12_tiles_invalidate(hq.pDrvPrivate, dst.pDrvPrivate);
	umd12_tiles_invalidate(hq.pDrvPrivate, src.pDrvPrivate);
	UNREFERENCED_PARAMETER(dst_start);
	UNREFERENCED_PARAMETER(src_start);
	UNREFERENCED_PARAMETER(size);
	UNREFERENCED_PARAMETER(flags);
	if (umd_log_on() && InterlockedIncrement(&mappings_logged) <= 16)
		umd_logf("umd12 CopyTileMappings (all committed, nothing to do)");
}

void umd12_fill_tiled_device(D3D12DDI_DEVICE_FUNCS_CORE_0022 *f)
{
	f->pfnGetMipPacking = get_mip_packing12;
}

void umd12_fill_tiled_queue(D3D12DDI_COMMAND_QUEUE_FUNCS_CORE_0001 *f)
{
	f->pfnUpdateTileMappings = update_tile_mappings12;
	f->pfnCopyTileMappings = copy_tile_mappings12;
}
