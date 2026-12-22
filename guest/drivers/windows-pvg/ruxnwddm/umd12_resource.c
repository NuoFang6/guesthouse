// SPDX-License-Identifier: MIT
//
// WDDM Direct3D 12 heaps, committed/placed/opened resources, MapHeap, and
// kernel allocations (surface-backed for primary/shared swapchain buffers).

#include "umd12_trace.h"

#define BYTES_PER_PIXEL 4

static UMD12_DEVICE *dev_of(D3D12DDI_HDEVICE h)
{
	return h.pDrvPrivate;
}

static UINT64 align_up64(UINT64 v, UINT64 a)
{
	return a > 1 ? (v + a - 1) & ~(a - 1) : v;
}

static D3D12_RESOURCE_FLAGS translate_res_flags(D3D12DDI_RESOURCE_FLAGS_0003 f,
						D3D12DDI_RESOURCE_TYPE rt)
{
	D3D12_RESOURCE_FLAGS out = D3D12_RESOURCE_FLAG_NONE;

	if (f & D3D12DDI_RESOURCE_FLAG_0003_RENDER_TARGET)
		out |= D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
	if (f & D3D12DDI_RESOURCE_FLAG_0003_DEPTH_STENCIL)
		out |= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
	if (f & D3D12DDI_RESOURCE_FLAG_0003_CROSS_ADAPTER)
		out |= D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER;
	// D3D12Core sets SIMULTANEOUS_ACCESS on DDI buffer descs, which the API rejects.
	if ((f & D3D12DDI_RESOURCE_FLAG_0003_SIMULTANEOUS_ACCESS) && rt != D3D12DDI_RT_BUFFER)
		out |= D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS;
	if (f & D3D12DDI_RESOURCE_FLAG_0022_UNORDERED_ACCESS)
		out |= D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
	if ((f & D3D12DDI_RESOURCE_FLAG_0003_DEPTH_STENCIL) &&
	    !(f & D3D12DDI_RESOURCE_FLAG_0003_SHADER_RESOURCE))
		out |= D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE;
	return out;
}

static void translate_res_desc(const D3D12DDIARG_CREATERESOURCE_0003 *ddi, D3D12_RESOURCE_DESC *out)
{
	umd_zero(out, sizeof(*out));
	switch (ddi->ResourceType) {
	case D3D12DDI_RT_BUFFER:
		out->Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
		out->Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
		break;
	case D3D12DDI_RT_TEXTURE1D:
		out->Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE1D;
		break;
	case D3D12DDI_RT_TEXTURE2D:
		out->Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
		break;
	case D3D12DDI_RT_TEXTURE3D:
		out->Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE3D;
		break;
	default:
		out->Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
		break;
	}
	out->Alignment = 0;
	out->Width = ddi->Width;
	out->Height = ddi->Height ? ddi->Height : 1;
	out->DepthOrArraySize = ddi->DepthOrArraySize ? ddi->DepthOrArraySize : 1;
	out->MipLevels = ddi->MipLevels ? ddi->MipLevels : 1;
	out->Format = ddi->Format;
	out->SampleDesc = ddi->SampleDesc;
	if (!out->SampleDesc.Count)
		out->SampleDesc.Count = 1;
	if (out->Dimension != D3D12_RESOURCE_DIMENSION_BUFFER)
		out->Layout = (ddi->Layout == D3D12DDI_TL_ROW_MAJOR)
			      ? D3D12_TEXTURE_LAYOUT_ROW_MAJOR : D3D12_TEXTURE_LAYOUT_UNKNOWN;
	out->Flags = translate_res_flags(ddi->Flags, ddi->ResourceType);
}

static void translate_heap_desc(const D3D12DDIARG_CREATEHEAP_0001 *ddi, D3D12_HEAP_DESC *out)
{
	umd_zero(out, sizeof(*out));
	out->SizeInBytes = ddi->ByteSize;
	out->Alignment = ddi->Alignment ? ddi->Alignment : D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT;
	if (ddi->CPUPageProperty == D3D12DDI_CPU_PAGE_PROPERTY_WRITE_COMBINE)
		out->Properties.Type = D3D12_HEAP_TYPE_UPLOAD;
	else if (ddi->CPUPageProperty == D3D12DDI_CPU_PAGE_PROPERTY_WRITE_BACK)
		out->Properties.Type = D3D12_HEAP_TYPE_READBACK;
	else
		out->Properties.Type = D3D12_HEAP_TYPE_DEFAULT;
	out->Properties.CreationNodeMask = 1;
	out->Properties.VisibleNodeMask = 1;
	if ((ddi->Flags & (D3D12DDI_HEAP_FLAG_NON_RT_DS_TEXTURES |
			   D3D12DDI_HEAP_FLAG_BUFFERS |
			   D3D12DDI_HEAP_FLAG_RT_DS_TEXTURES)) == D3D12DDI_HEAP_FLAG_BUFFERS)
		out->Flags = D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS;
	else if ((ddi->Flags & (D3D12DDI_HEAP_FLAG_NON_RT_DS_TEXTURES |
				D3D12DDI_HEAP_FLAG_BUFFERS |
				D3D12DDI_HEAP_FLAG_RT_DS_TEXTURES)) == D3D12DDI_HEAP_FLAG_NON_RT_DS_TEXTURES)
		out->Flags = D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES;
	else if ((ddi->Flags & (D3D12DDI_HEAP_FLAG_NON_RT_DS_TEXTURES |
				D3D12DDI_HEAP_FLAG_BUFFERS |
				D3D12DDI_HEAP_FLAG_RT_DS_TEXTURES)) == D3D12DDI_HEAP_FLAG_RT_DS_TEXTURES)
		out->Flags = D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES;
	else
		out->Flags = D3D12_HEAP_FLAG_ALLOW_ALL_BUFFERS_AND_TEXTURES;
}

static BOOL fits_surface12(const D3D12_RESOURCE_DESC *rd, BOOL primary)
{
	return rd->Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D &&
	       rd->MipLevels <= 1 && rd->DepthOrArraySize <= 1 && rd->SampleDesc.Count <= 1 &&
	       (rd->Format == DXGI_FORMAT_B8G8R8A8_UNORM ||
		rd->Format == DXGI_FORMAT_B8G8R8X8_UNORM ||
		rd->Format == DXGI_FORMAT_B8G8R8A8_UNORM_SRGB ||
		rd->Format == DXGI_FORMAT_B8G8R8X8_UNORM_SRGB ||
		rd->Format == DXGI_FORMAT_B8G8R8A8_TYPELESS ||
		rd->Format == DXGI_FORMAT_B8G8R8X8_TYPELESS ||
		rd->Format == DXGI_FORMAT_R16G16B16A16_FLOAT ||
		rd->Format == DXGI_FORMAT_R16G16B16A16_TYPELESS ||
		rd->Format == DXGI_FORMAT_A8_UNORM ||
		rd->Format == DXGI_FORMAT_R8_UNORM ||
		(umd12_inner_hdr10() && (rd->Format == DXGI_FORMAT_R10G10B10A2_UNORM ||
					 rd->Format == DXGI_FORMAT_R10G10B10A2_TYPELESS)) ||
		(!primary && (rd->Format == DXGI_FORMAT_R8G8B8A8_UNORM ||
			      rd->Format == DXGI_FORMAT_R8G8B8A8_UNORM_SRGB ||
			      rd->Format == DXGI_FORMAT_R8G8B8A8_TYPELESS)));
}

static UINT surface_bpp12(DXGI_FORMAT format)
{
	return (format == DXGI_FORMAT_R16G16B16A16_FLOAT ||
		format == DXGI_FORMAT_R16G16B16A16_TYPELESS) ? 8u : BYTES_PER_PIXEL;
}

static HRESULT allocate_kernel12(UMD12_DEVICE *dev, UMD12_RESOURCE *r, BOOL shared)
{
	struct ruxnwddm_alloc_info info;
	D3D12DDI_ALLOCATION_INFO_0022 ai;
	D3D12DDICB_ALLOCATE_0022 cb;
	UINT bpp;
	HRESULT hr;

	if (!dev->core || !dev->core->pfnAllocateCb)
		return S_OK;
	umd_zero(&info, sizeof(info));
	info.magic = RUXNWDDM_UMD_MAGIC;
	info.kind = r->desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER
		    ? RUXNWDDM_ALLOC_BUFFER : RUXNWDDM_ALLOC_TEXTURE;
	info.flags = (r->primary ? RUXNWDDM_ALLOC_PRIMARY : 0) |
		     (shared ? RUXNWDDM_ALLOC_SHARED : 0) |
		     (r->surface_token ? RUXNWDDM_ALLOC_SURFACE : 0);
	// A converted swap chain uses a BGRA8 display resource; otherwise keep the
	// resource's own format (including RGBA16F for native 'RGhA' HDR scanout).
	info.format = r->display ? DXGI_FORMAT_B8G8R8A8_UNORM : r->desc.Format;
	bpp = r->desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER ? 1u : surface_bpp12(info.format);
	info.width = (UINT)r->desc.Width;
	info.height = r->desc.Height ? r->desc.Height : 1;
	info.pitch = RUXNWDDM_SURFACE_WIDTH(info.width) * (r->desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER ? 1u : bpp);
	info.api_format = r->display ? r->desc.Format : 0;
	info.size = (UINT64)info.width * info.height * bpp;
	if (!info.size)
		info.size = BYTES_PER_PIXEL;
	info.surface_token = r->surface_token;

	umd_zero(&ai, sizeof(ai));
	ai.pPrivateDriverData = &info;
	ai.PrivateDriverDataSize = sizeof(info);
	if (r->primary) {
		ai.Flags |= D3D12DDI_ALLOCATION_INFO_FLAGS_0022_PRIMARY;
		ai.VidPnSourceId = 0;
	}
	umd_zero(&cb, sizeof(cb));
	cb.hResource = r->runtime.handle;
	cb.NumAllocations = 1;
	cb.pAllocationInfo = &ai;
	{
		D3D12DDI_HRTDEVICE hrt = { dev->runtime.handle };

		hr = dev->core->pfnAllocateCb(hrt, &cb);
	}
	if (SUCCEEDED(hr)) {
		r->allocation = ai.hAllocation;
		r->kernel_resource = cb.hKMResource;
	}
	umd_log("umd12 AllocateCb hr/token", ((ULONG64)(ULONG)hr << 32) | (ULONG)(r->surface_token & 0xffffffffu));
	return hr;
}

// Placement alignments Direct3D 12 knows: 4 KiB (small resources, only
// when asked for), 64 KiB, 4 MiB (multisampled). The inner device answers
// in the device's 16 KiB pages, which is none of them.
static UINT64 placement_alignment(UINT64 inner, UINT64 asked, BOOL multisampled)
{
	UINT64 a = inner;

	if (asked == 4096 && a <= 4096)
		return 4096;
	if (a < 65536)
		a = 65536;
	if (a > 65536 || multisampled || asked == 4194304)
		a = 4194304;
	return a;
}

// A texture's allocation answer: layout UNDEFINED, and the two additional
// data alignments set to the resource's alignment though there is no
// additional data. Measured (r137, d3d12more placedtex with each shape the
// header allows): with those alignments 0 the runtime turned every
// texture's answer into ~0 bytes and refused every placement (the game's
// E_INVALIDARG at D3D12Resources.cpp:718); with them set all 14 kinds
// placed and neighbours kept their own texels. Layout and swizzle
// transition bytes made no difference.
static void shape_texture_info(D3D12DDI_RESOURCE_ALLOCATION_INFO_0022 *out)
{
	out->Layout = D3D12DDI_TL_UNDEFINED;
	out->AdditionalDataHeaderAlignment = out->ResourceDataAlignment;
	out->AdditionalDataAlignment = out->ResourceDataAlignment;
}

// What GetResourceAllocationInfo and CreatePlacedResource rely on: the
// size and alignment of a resource of this description. The inner
// device's answer, made a placement alignment, with the size a multiple
// of it; a description the inner device cannot make answers the D3D12
// way, ~0 bytes, logged as FAIL (the runtime then refuses the placement).
void APIENTRY umd12_check_res_alloc_info(D3D12DDI_HDEVICE h,
					    const D3D12DDIARG_CREATERESOURCE_0003 *res,
					    D3D12DDI_RESOURCE_OPTIMIZATION_FLAGS flags,
					    UINT32 align_rest, UINT node_mask,
					    D3D12DDI_RESOURCE_ALLOCATION_INFO_0022 *out)
{
	UMD12_DEVICE *dev = dev_of(h);
	D3D12_RESOURCE_DESC rd;
	D3D12_RESOURCE_ALLOCATION_INFO rai;
	UINT64 align, size;

	UNREFERENCED_PARAMETER(flags);
	if (!out)
		return;
	umd_zero(out, sizeof(*out));
	if (!res)
		return;
	translate_res_desc(res, &rd);
	ID3D12Device_GetResourceAllocationInfo(dev->inner, &rai, node_mask ? node_mask : 1, 1, &rd);
	align = placement_alignment(rai.Alignment, align_rest, rd.SampleDesc.Count > 1);
	if (rd.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER)
		align = 65536;
	size = rai.SizeInBytes;
	if (size && size != ~0ull)
		size = (size + align - 1) & ~(align - 1);
	out->ResourceDataSize = size;
	out->ResourceDataAlignment = (UINT32)align;
	if (res->ResourceType == D3D12DDI_RT_BUFFER)
		out->Layout = D3D12DDI_TL_ROW_MAJOR;
	else
		shape_texture_info(out);
	if (umd12_timeline_on && size && size != ~0ull && res->ResourceType == D3D12DDI_RT_BUFFER)
		return;
	umd_logf("umd12 AllocationInfo type %u %X x %u x %u mips %u format %u samples %u flags %x asked %x -> "
		 "%X bytes align %x layout %x (described %x) (inner %X align %X)",
		 (ULONG64)res->ResourceType, (ULONG64)res->Width, (ULONG64)res->Height, (ULONG64)res->DepthOrArraySize,
		 (ULONG64)res->MipLevels, (ULONG64)res->Format, (ULONG64)res->SampleDesc.Count, (ULONG64)res->Flags,
		 (ULONG64)align_rest, size, (ULONG64)align, (ULONG64)out->Layout, (ULONG64)res->Layout,
		 (ULONG64)rai.SizeInBytes, (ULONG64)rai.Alignment);
	if (!size || size == ~0ull)
		umd_logf("umd12 FAIL AllocationInfo: the inner device has no size for type %u format %u",
			 (ULONG64)res->ResourceType, (ULONG64)res->Format);
}

static void APIENTRY check_existing_res_alloc_info12(D3D12DDI_HDEVICE h, D3D12DDI_HRESOURCE hres,
						     D3D12DDI_RESOURCE_ALLOCATION_INFO_0022 *out)
{
	UMD12_DEVICE *dev = dev_of(h);
	UMD12_RESOURCE *r = hres.pDrvPrivate;
	D3D12_RESOURCE_ALLOCATION_INFO rai;

	if (!out)
		return;
	umd_zero(out, sizeof(*out));
	if (!r)
		return;
	ID3D12Device_GetResourceAllocationInfo(dev->inner, &rai, 1, 1, &r->desc);
	// As the answer for a description of it (umd12_check_res_alloc_info).
	out->ResourceDataAlignment = (UINT32)placement_alignment(rai.Alignment, 0, r->desc.SampleDesc.Count > 1);
	if (r->desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER)
		out->ResourceDataAlignment = 65536;
	out->ResourceDataSize = rai.SizeInBytes && rai.SizeInBytes != ~0ull
					? (rai.SizeInBytes + out->ResourceDataAlignment - 1) &
						  ~(UINT64)(out->ResourceDataAlignment - 1)
					: rai.SizeInBytes;
	if (r->desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER)
		out->Layout = D3D12DDI_TL_ROW_MAJOR;
	else
		shape_texture_info(out);
}

static void APIENTRY check_subresource_info12(D3D12DDI_HDEVICE h, D3D12DDI_HRESOURCE hres,
					      UINT subresource, D3D12DDI_SUBRESOURCE_INFO *out)
{
	UMD12_RESOURCE *r = hres.pDrvPrivate;

	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(subresource);
	if (!out)
		return;
	umd_zero(out, sizeof(*out));
	if (!r)
		return;
	out->RowStride = (UINT64)r->desc.Width * BYTES_PER_PIXEL;
	out->DepthStride = out->RowStride * (r->desc.Height ? r->desc.Height : 1);
}

static D3D12DDI_GPU_VIRTUAL_ADDRESS APIENTRY check_res_va12(D3D12DDI_HDEVICE h,
							    D3D12DDI_HRESOURCE hres)
{
	UMD12_RESOURCE *r = hres.pDrvPrivate;

	UNREFERENCED_PARAMETER(h);
	if (r && r->inner && r->desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER)
		return ID3D12Resource_GetGPUVirtualAddress(r->inner);
	return 0;
}

static D3DKMT_HANDLE APIENTRY check_res_alloc_handle12(D3D12DDI_HDEVICE h, D3D10DDI_HRESOURCE hres)
{
	UMD12_RESOURCE *r = hres.pDrvPrivate;

	UNREFERENCED_PARAMETER(h);
	return r ? r->allocation : 0;
}

D3D12DDI_HEAP_AND_RESOURCE_SIZES APIENTRY umd12_calc_heap_res_sizes(
	D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATEHEAP_0001 *heap_args,
	const D3D12DDIARG_CREATERESOURCE_0003 *res_args)
{
	D3D12DDI_HEAP_AND_RESOURCE_SIZES s;

	UNREFERENCED_PARAMETER(h);
	s.Heap = heap_args ? sizeof(UMD12_HEAP) : 0;
	s.Resource = res_args ? sizeof(UMD12_RESOURCE) : 0;
	umd12_log_heap_res_sizes(heap_args, res_args, s);
	return s;
}

// An application heap arrives as heap arguments (size ~0) together with a
// buffer as wide as the heap, and placed resources then name that buffer
// with an offset (r129's raw lines). So a buffer made with its heap, 64 KiB
// wide or a multiple, gets a real inner heap and is placed at 0 in it: the
// placements alias it and a map of the heap sees their data. A committed
// buffer of such a width takes the same path, which changes nothing for
// it. Failure falls back to a committed buffer.
static HRESULT create_heap_backing(UMD12_DEVICE *dev, UMD12_HEAP *heap, UMD12_RESOURCE *r,
				   const D3D12DDIARG_CREATERESOURCE_0003 *res_args)
{
	HRESULT hr;

	heap->desc.SizeInBytes = r->desc.Width;
	hr = ID3D12Device_CreateHeap(dev->inner, &heap->desc, &IID_ID3D12Heap, (void **)&heap->inner);
	if (SUCCEEDED(hr)) {
		hr = ID3D12Device_CreatePlacedResource(
			dev->inner, heap->inner, 0, &r->desc,
			umd12_res_states(res_args->InitialResourceState), NULL,
			&IID_ID3D12Resource, (void **)&r->inner);
		if (FAILED(hr)) {
			ID3D12Heap_Release(heap->inner);
			heap->inner = NULL;
		}
	}
	if (FAILED(hr)) {
		umd_logf("umd12 FAIL heap with its buffer: %u bytes type %u hr=%x, made committed instead",
			 (ULONG64)r->desc.Width, (ULONG64)heap->desc.Properties.Type, (ULONG64)(ULONG)hr);
		return hr;
	}
	r->owns_inner = TRUE;
	heap->committed_res = r;
	heap->next_offset = r->desc.Width;
	return S_OK;
}

static HRESULT create_committed_res(UMD12_DEVICE *dev, UMD12_HEAP *heap, UMD12_RESOURCE *r,
				    const D3D12DDIARG_CREATEHEAP_0001 *heap_args,
				    const D3D12DDIARG_CREATERESOURCE_0003 *res_args,
				    const D3D12DDI_CLEAR_VALUES *cv)
{
	D3D12_CLEAR_VALUE api_cv;
	const D3D12_CLEAR_VALUE *pcv = NULL;
	BOOL is_buf = (res_args->ResourceType == D3D12DDI_RT_BUFFER);
	BOOL primary = (heap_args->Flags & D3D12DDI_HEAP_FLAG_PRIMARY) != 0;
	BOOL shared = (heap_args->Flags & D3D12DDI_HEAP_FLAG_COHERENT_SYSTEMWIDE) != 0 ||
		      (res_args->Flags & D3D12DDI_RESOURCE_FLAG_0003_CROSS_ADAPTER) != 0 ||
		      (!is_buf &&
		       (res_args->Flags & D3D12DDI_RESOURCE_FLAG_0003_SIMULTANEOUS_ACCESS) != 0);
	BOOL need_kernel = primary || shared;
	HRESULT hr;

	if (is_buf && !need_kernel && r->desc.Width && !(r->desc.Width & 0xffff) &&
	    SUCCEEDED(create_heap_backing(dev, heap, r, res_args)))
		return S_OK;
	r->primary = primary;
	if (cv && (res_args->Flags & (D3D12DDI_RESOURCE_FLAG_0003_RENDER_TARGET |
				      D3D12DDI_RESOURCE_FLAG_0003_DEPTH_STENCIL))) {
		api_cv.Format = cv->Format;
		umd_copy(api_cv.Color, cv->Color, sizeof(api_cv.Color));
		pcv = &api_cv;
	}
	umd12_lock(dev);
	if (need_kernel && fits_surface12(&r->desc, primary) &&
	    umd12_inner_surface_next((UINT)r->desc.Width, r->desc.Height)) {
		hr = ID3D12Device_CreateCommittedResource(
			dev->inner, &heap->desc.Properties, D3D12_HEAP_FLAG_NONE, &r->desc,
			umd12_res_states(res_args->InitialResourceState), pcv,
			&IID_ID3D12Resource, (void **)&r->inner);
		r->surface_token = umd12_inner_surface_token();
	} else {
		hr = ID3D12Device_CreateCommittedResource(
			dev->inner, &heap->desc.Properties, D3D12_HEAP_FLAG_NONE, &r->desc,
			umd12_res_states(res_args->InitialResourceState), pcv,
			&IID_ID3D12Resource, (void **)&r->inner);
		// A swap chain buffer the display cannot show (R10G10B10A2 and
		// the like): a BGRA8 texture over a surface beside it, drawn at
		// each present (umd12_present_convert.c).
		if (SUCCEEDED(hr) && primary && umd12_present_convertible(&r->desc))
			umd12_present_make_display(dev, r);
	}
	umd12_unlock(dev);
	if (SUCCEEDED(hr)) {
		r->owns_inner = TRUE;
		heap->committed_res = r;
		if (need_kernel) {
			umd_log("umd12 CreateCommitted primary/shared/token",
				((ULONG64)primary << 48) | ((ULONG64)shared << 40) |
				(r->surface_token & 0xffffffffu));
			hr = allocate_kernel12(dev, r, shared);
		}
		// Each swap chain buffer's route to the display, at a glance.
		if (primary)
			umd_logf("umd12 swap chain buffer res %X inner %X: %u x %u format %u, %s, surface token %X",
				 (ULONG64)(ULONG_PTR)r, (ULONG64)(ULONG_PTR)r->inner, r->desc.Width,
				 (ULONG64)r->desc.Height, (ULONG64)r->desc.Format,
				 UMD_S(r->display ? "shown through a BGRA8 companion texture over a surface" :
				       r->surface_token ? "over a surface directly" : "over NO surface (not shown)"),
				 r->surface_token);
	}
	return hr;
}

// at: the offset in the heap the application chose, or ~0 to take the
// heap's next free range.
static HRESULT create_placed_res(UMD12_DEVICE *dev, UMD12_HEAP *heap, UMD12_RESOURCE *r,
				 const D3D12DDIARG_CREATERESOURCE_0003 *res_args,
				 const D3D12DDI_CLEAR_VALUES *cv, UINT64 at)
{
	D3D12_CLEAR_VALUE api_cv;
	const D3D12_CLEAR_VALUE *pcv = NULL;
	D3D12_RESOURCE_ALLOCATION_INFO rai;
	UINT64 off;
	HRESULT hr = E_FAIL;

	if (cv && (res_args->Flags & (D3D12DDI_RESOURCE_FLAG_0003_RENDER_TARGET |
				      D3D12DDI_RESOURCE_FLAG_0003_DEPTH_STENCIL))) {
		api_cv.Format = cv->Format;
		umd_copy(api_cv.Color, cv->Color, sizeof(api_cv.Color));
		pcv = &api_cv;
	}
	ID3D12Device_GetResourceAllocationInfo(dev->inner, &rai, 1, 1, &r->desc);
	off = at != ~0ull ? at : align_up64(heap->next_offset, rai.Alignment);
	// At the application's offset the inner device judges the fit itself:
	// our allocation size (rounded up to 64 KiB) made a 1 KiB buffer at 0
	// of a 64 KiB heap look too big, and the committed fallback then held
	// the data where a map of the heap never looked (d3d12more "queues").
	if (heap->inner && (at != ~0ull || off + rai.SizeInBytes <= heap->desc.SizeInBytes)) {
		LONG64 start = umd12_timeline_on ? umd12_now() : 0;

		hr = ID3D12Device_CreatePlacedResource(
			dev->inner, heap->inner, off, &r->desc,
			umd12_res_states(res_args->InitialResourceState), pcv,
			&IID_ID3D12Resource, (void **)&r->inner);
		if (start)
			umd12_time_placement(start, umd12_now());
		if (!start || FAILED(hr))
			umd_logf("umd12 placed in heap %X at %u (%u bytes) hr=%x", (ULONG64)(ULONG_PTR)heap,
				 (ULONG64)off, (ULONG64)rai.SizeInBytes, (ULONG64)(ULONG)hr);
		if (SUCCEEDED(hr)) {
			if (off + rai.SizeInBytes > heap->next_offset)
				heap->next_offset = off + rai.SizeInBytes;
			r->owns_inner = TRUE;
			return S_OK;
		}
	}
	// Fallback to committed resource on matching heap properties if heap
	// suballocation is exhausted. It does not alias the heap: a map of the
	// heap does not see it.
	umd_logf("umd12 FAIL placed resource: heap %X (inner %u) at %u of %u bytes, made committed instead",
		 (ULONG64)(ULONG_PTR)heap, (ULONG64)(heap->inner != NULL), (ULONG64)off,
		 (ULONG64)heap->desc.SizeInBytes);
	hr = ID3D12Device_CreateCommittedResource(
		dev->inner, &heap->desc.Properties, D3D12_HEAP_FLAG_NONE, &r->desc,
		umd12_res_states(res_args->InitialResourceState), pcv,
		&IID_ID3D12Resource, (void **)&r->inner);
	if (SUCCEEDED(hr))
		r->owns_inner = TRUE;
	return hr;
}

// The heap a placement names: the placement is the buffer made with the
// heap (create_heap_backing), whose record names its heap; a heap record
// itself is taken too. A heap without an inner heap (its buffer could not
// be placed) gives a committed resource, logged as FAIL.
static UMD12_HEAP *find_placement_heap(void *p)
{
	UMD12_RESOURCE *r = p;

	if (((UMD12_HEAP *)p)->magic == UMD12_HEAP_MAGIC)
		return p;
	if (r->heap && r->heap->magic == UMD12_HEAP_MAGIC)
		return r->heap;
	return NULL;
}

// Lets go of all a resource holds, when it is destroyed and when its making
// fails.
static void release_res12(UMD12_DEVICE *dev, UMD12_RESOURCE *r)
{
	umd12_tr_resource_gone(r);
	if (r->tiles)
		umd12_tiles_free(r);
	if (r->allocation && dev && dev->core && dev->core->pfnDeallocateCb) {
		D3D12DDICB_DEALLOCATE_0022 de;
		D3D12DDI_HRTDEVICE hrt = { dev->runtime.handle };

		umd_zero(&de, sizeof(de));
		if (r->runtime.handle) {
			de.hResource = r->runtime.handle;
		} else {
			de.NumAllocations = 1;
			de.HandleList = &r->allocation;
		}
		dev->core->pfnDeallocateCb(hrt, &de);
		r->allocation = 0;
	}
	if (r->inner && r->owns_inner) {
		ID3D12Resource_Release(r->inner);
		r->inner = NULL;
	}
	if (r->display) {
		umd12_present_forget(r->display);
		ID3D12Resource_Release(r->display);
		r->display = NULL;
	}
	if (r->surface_token)
		umd12_blt_forget(r->surface_token);
}

HRESULT APIENTRY umd12_create_heap_res(D3D12DDI_HDEVICE h,
					  const D3D12DDIARG_CREATEHEAP_0001 *heap_args,
					  D3D12DDI_HHEAP hheap, D3D12DDI_HRTRESOURCE hrt,
					  const D3D12DDIARG_CREATERESOURCE_0003 *res_args,
					  const D3D12DDI_CLEAR_VALUES *cv,
					  D3D12DDI_HRESOURCE hres)
{
	UMD12_DEVICE *dev = dev_of(h);
	UMD12_HEAP *heap = hheap.pDrvPrivate;
	UMD12_RESOURCE *r = hres.pDrvPrivate;
	UMD12_HEAP *placement = NULL;
	HRESULT hr = S_OK;

	umd12_log_heap_res_call(heap_args, hheap, hrt, res_args, hres);
	if (heap && heap_args) {
		umd_zero(heap, sizeof(*heap));
		heap->magic = UMD12_HEAP_MAGIC;
		translate_heap_desc(heap_args, &heap->desc);
	}
	// A placed resource names its heap in the placement, not in hheap.
	if (!heap && !heap_args && res_args && res_args->ReuseBufferGPUVA.BaseAddress.UMD.hResource.pDrvPrivate) {
		placement = find_placement_heap(res_args->ReuseBufferGPUVA.BaseAddress.UMD.hResource.pDrvPrivate);
		umd_logf("umd12 placed resource: placement %X offset %u heap %X",
			 (ULONG64)(ULONG_PTR)res_args->ReuseBufferGPUVA.BaseAddress.UMD.hResource.pDrvPrivate,
			 (ULONG64)res_args->ReuseBufferGPUVA.BaseAddress.UMD.Offset, (ULONG64)(ULONG_PTR)placement);
	}
	if (r && res_args) {
		umd_zero(r, sizeof(*r));
		r->heap = heap;
		r->runtime = hrt;
		translate_res_desc(res_args, &r->desc);
	}

	if (heap_args && res_args && heap && r) {
		if (heap->desc.Properties.Type == D3D12_HEAP_TYPE_UPLOAD ||
		    heap->desc.Properties.Type == D3D12_HEAP_TYPE_READBACK)
			r->desc.Flags &= ~(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS |
					   D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET |
					   D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
		hr = create_committed_res(dev, heap, r, heap_args, res_args, cv);
	} else if (heap_args && heap) {
		hr = ID3D12Device_CreateHeap(dev->inner, &heap->desc, &IID_ID3D12Heap,
					     (void **)&heap->inner);
		// The resource part of a heap's creation names the heap, for the
		// placements that point at it.
		if (r) {
			umd_zero(r, sizeof(*r));
			r->heap = heap;
			r->runtime = hrt;
		}
		umd_logf("umd12 CreateHeap %X (resource part %X) %u bytes type %u flags %x hr=%x",
			 (ULONG64)(ULONG_PTR)heap, (ULONG64)(ULONG_PTR)r, (ULONG64)heap->desc.SizeInBytes,
			 (ULONG64)heap->desc.Properties.Type, (ULONG64)heap->desc.Flags, (ULONG64)(ULONG)hr);
	} else if (res_args && r && heap) {
		if (heap->desc.Properties.Type == D3D12_HEAP_TYPE_UPLOAD ||
		    heap->desc.Properties.Type == D3D12_HEAP_TYPE_READBACK)
			r->desc.Flags &= ~(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS |
					   D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET |
					   D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
		hr = create_placed_res(dev, heap, r, res_args, cv, ~0ull);
	} else if (res_args && r && placement) {
		r->heap = placement;
		if (placement->desc.Properties.Type == D3D12_HEAP_TYPE_UPLOAD ||
		    placement->desc.Properties.Type == D3D12_HEAP_TYPE_READBACK)
			r->desc.Flags &= ~(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS |
					   D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET |
					   D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
		hr = create_placed_res(dev, placement, r, res_args, cv, res_args->ReuseBufferGPUVA.BaseAddress.UMD.Offset);
	} else if (res_args && r && !heap_args && !heap &&
		   !res_args->ReuseBufferGPUVA.BaseAddress.UMD.hResource.pDrvPrivate) {
		hr = umd12_create_reserved(dev, r, res_args);
	} else {
		hr = E_INVALIDARG;
	}
	if (FAILED(hr)) {
		umd_log("umd12 CreateHeapAndResource failed", (ULONG)hr);
		if (heap_args)
			umd_log("umd12 CreateHeap flags/pool/cpu",
				((ULONG64)heap_args->Flags << 32) |
				((ULONG64)heap_args->MemoryPool << 16) |
				(ULONG)heap_args->CPUPageProperty);
		if (res_args)
			umd_log("umd12 CreateRes type/flags/state",
				((ULONG64)res_args->ResourceType << 48) |
				((ULONG64)res_args->Flags << 24) |
				(ULONG)(res_args->InitialResourceState & 0xffffffu));
	}
	umd12_log_heap_res_result(heap, r, placement, hr);
	if (FAILED(hr) && r && res_args)
		release_res12(dev, r);
	return umd12_ret("CreateHeapAndResource", hr);
}

static void APIENTRY destroy_heap_res12(D3D12DDI_HDEVICE h, D3D12DDI_HHEAP hheap,
					 D3D12DDI_HRESOURCE hres)
{
	UMD12_DEVICE *dev = dev_of(h);
	UMD12_HEAP *heap = hheap.pDrvPrivate;
	UMD12_RESOURCE *r = hres.pDrvPrivate;

	if (r)
		release_res12(dev, r);
	if (heap) {
		if (heap->mapped_buf) {
			ID3D12Resource_Release(heap->mapped_buf);
			heap->mapped_buf = NULL;
		}
		if (heap->inner) {
			ID3D12Heap_Release(heap->inner);
			heap->inner = NULL;
		}
	}
}

static volatile LONG map_logged;	// the first maps only, maps happen every frame

static HRESULT APIENTRY map_heap12(D3D12DDI_HDEVICE h, D3D12DDI_HHEAP hheap, void **data)
{
	UMD12_DEVICE *dev = dev_of(h);
	UMD12_HEAP *heap = hheap.pDrvPrivate;
	HRESULT hr;

	if (!heap || !data)
		return umd12_ret("MapHeap", E_INVALIDARG);
	*data = NULL;
	if (InterlockedIncrement(&map_logged) <= 64)
		umd_logf("umd12 MapHeap %X: committed %u, mapped %u, inner %u", (ULONG64)(ULONG_PTR)heap,
			 (ULONG64)(heap->committed_res != NULL), (ULONG64)(heap->mapped != NULL),
			 (ULONG64)(heap->inner != NULL));
	if (heap->committed_res && heap->committed_res->inner) {
		hr = ID3D12Resource_Map(heap->committed_res->inner, 0, NULL, data);
		if (FAILED(hr))
			umd_log("umd12 MapHeap committed failed", (ULONG)hr);
		return umd12_ret("MapHeap", hr);
	}
	if (heap->mapped) {
		heap->map_refs++;
		*data = heap->mapped;
		return S_OK;
	}
	if (heap->inner) {
		D3D12_RESOURCE_DESC bd;

		umd_zero(&bd, sizeof(bd));
		bd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
		bd.Width = heap->desc.SizeInBytes ? heap->desc.SizeInBytes : 65536;
		bd.Height = 1;
		bd.DepthOrArraySize = 1;
		bd.MipLevels = 1;
		bd.SampleDesc.Count = 1;
		bd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
		hr = ID3D12Device_CreatePlacedResource(
			dev->inner, heap->inner, 0, &bd,
			heap->desc.Properties.Type == D3D12_HEAP_TYPE_READBACK
			? D3D12_RESOURCE_STATE_COPY_DEST : D3D12_RESOURCE_STATE_GENERIC_READ,
			NULL, &IID_ID3D12Resource, (void **)&heap->mapped_buf);
		if (SUCCEEDED(hr) && heap->mapped_buf) {
			hr = ID3D12Resource_Map(heap->mapped_buf, 0, NULL, &heap->mapped);
			if (SUCCEEDED(hr)) {
				heap->map_refs = 1;
				*data = heap->mapped;
				return S_OK;
			}
		}
		return umd12_ret("MapHeap", hr);
	}
	return umd12_ret("MapHeap", E_FAIL);
}

static void APIENTRY unmap_heap12(D3D12DDI_HDEVICE h, D3D12DDI_HHEAP hheap)
{
	UMD12_HEAP *heap = hheap.pDrvPrivate;

	UNREFERENCED_PARAMETER(h);
	if (!heap)
		return;
	if (heap->committed_res && heap->committed_res->inner) {
		ID3D12Resource_Unmap(heap->committed_res->inner, 0, NULL);
		return;
	}
	if (heap->mapped_buf && heap->map_refs > 0 && --heap->map_refs == 0) {
		ID3D12Resource_Unmap(heap->mapped_buf, 0, NULL);
		heap->mapped = NULL;
	}
}

D3D12DDI_HEAP_AND_RESOURCE_SIZES APIENTRY umd12_calc_opened_sizes(
	D3D12DDI_HDEVICE h, const D3D12DDIARG_OPENHEAP_0003 *args)
{
	D3D12DDI_HEAP_AND_RESOURCE_SIZES s;

	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	s.Heap = sizeof(UMD12_HEAP);
	s.Resource = sizeof(UMD12_RESOURCE);
	return s;
}

HRESULT APIENTRY umd12_open_heap_res(D3D12DDI_HDEVICE h, const D3D12DDIARG_OPENHEAP_0003 *args,
					D3D12DDI_HHEAP hheap, D3D12DDI_HRTRESOURCE hrt,
					D3D12DDI_HRESOURCE hres)
{
	UMD12_DEVICE *dev = dev_of(h);
	UMD12_HEAP *heap = hheap.pDrvPrivate;
	UMD12_RESOURCE *r = hres.pDrvPrivate;
	const struct ruxnwddm_alloc_info *info = NULL;

	if (!args || !r)
		return umd12_ret("OpenHeapAndResource", E_INVALIDARG);
	if (heap)
		umd_zero(heap, sizeof(*heap));
	umd_zero(r, sizeof(*r));
	r->heap = heap;
	r->runtime = hrt;
	if (args->NumAllocations && args->pOpenAllocationInfo) {
		r->allocation = args->pOpenAllocationInfo[0].hAllocation;
		if (args->pOpenAllocationInfo[0].pPrivateDriverData &&
		    args->pOpenAllocationInfo[0].PrivateDriverDataSize >= sizeof(*info))
			info = args->pOpenAllocationInfo[0].pPrivateDriverData;
	}
	if (!info && args->pPrivateDriverData && args->PrivateDriverDataSize >= sizeof(*info))
		info = args->pPrivateDriverData;
	r->kernel_resource = args->hKMResource.handle;
	if (info && info->magic == RUXNWDDM_UMD_MAGIC && (info->flags & RUXNWDDM_ALLOC_SURFACE) &&
	    info->surface_token) {
		D3D12_HEAP_PROPERTIES hp = { D3D12_HEAP_TYPE_DEFAULT, 0, 0, 1, 1 };
		D3D12_RESOURCE_DESC rd;
		HRESULT hr;

		umd_zero(&rd, sizeof(rd));
		rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
		rd.Width = info->width;
		rd.Height = info->height;
		rd.DepthOrArraySize = 1;
		rd.MipLevels = 1;
		rd.Format = info->format ? (DXGI_FORMAT)info->format : DXGI_FORMAT_B8G8R8A8_UNORM;
		rd.SampleDesc.Count = 1;
		rd.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS;
		r->desc = rd;
		r->surface_token = info->surface_token;
		umd12_lock(dev);
		if (umd12_inner_surface_import_next(info->surface_token, info->width, info->height)) {
			hr = ID3D12Device_CreateCommittedResource(
				dev->inner, &hp, D3D12_HEAP_FLAG_NONE, &rd,
				umd12_res_states(args->InitialResourceState), NULL,
				&IID_ID3D12Resource, (void **)&r->inner);
			if (SUCCEEDED(hr))
				r->owns_inner = TRUE;
		}
		umd12_unlock(dev);
	}
	return S_OK;
}

static HRESULT APIENTRY make_resident12(D3D12DDI_HDEVICE h, D3D12DDIARG_MAKERESIDENT_0001 *args)
{
	UMD12_DEVICE *dev = dev_of(h);
	D3DKMT_HANDLE handles[64];
	UINT i, n = 0;

	if (!args || !args->NumObjects || !args->pObjects)
		return S_OK;
	for (i = 0; i < args->NumObjects && n < ARRAYSIZE(handles); i++) {
		if (args->pObjects[i].Type == D3D12DDI_HT_0012_RESOURCE) {
			UMD12_RESOURCE *r = args->pObjects[i].Handle;

			if (r && r->allocation)
				handles[n++] = r->allocation;
		} else if (args->pObjects[i].Type == D3D12DDI_HT_HEAP) {
			UMD12_HEAP *heap = args->pObjects[i].Handle;
			D3DKMT_HANDLE al = heap ? (heap->committed_res ? heap->committed_res->allocation
								      : heap->allocation) : 0;

			if (al)
				handles[n++] = al;
		}
	}
	if (!n || !dev->core || !dev->core->pfnMakeResidentCb || !args->NumAdapters ||
	    !args->pRTPagingQueue)
		return S_OK;
	{
		D3DDDI_MAKERESIDENT mr;
		D3D12DDI_HRTDEVICE hrt = { dev->runtime.handle };
		HRESULT hr;

		umd_zero(&mr, sizeof(mr));
		mr.NumAllocations = n;
		mr.AllocationList = handles;
		mr.Flags = args->Flags;
		hr = dev->core->pfnMakeResidentCb(hrt, args->pRTPagingQueue[0], &mr);
		if (hr == E_PENDING) {
			if (args->pPagingFenceValue)
				args->pPagingFenceValue[0] = mr.PagingFenceValue;
			args->WaitMask = 1;
		} else if (FAILED(hr)) {
			umd_log("umd12 MakeResident failed", (ULONG)hr);
		}
		return umd12_ret("MakeResident", hr);
	}
}

static HRESULT APIENTRY evict12(D3D12DDI_HDEVICE h, const D3D12DDIARG_EVICT *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return S_OK;
}

static HRESULT APIENTRY offer_resources12(D3D12DDI_HDEVICE h,
					  const D3D12DDIARG_OFFERRESOURCES *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return S_OK;
}

static HRESULT APIENTRY reclaim_resources12(D3D12DDI_HDEVICE h,
					    D3D12DDIARG_RECLAIMRESOURCES_0001 *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return S_OK;
}

void umd12_fill_resource_funcs(D3D12DDI_DEVICE_FUNCS_CORE_0022 *f)
{
	f->pfnMapHeap = map_heap12;
	f->pfnUnmapHeap = unmap_heap12;
	f->pfnCalcPrivateHeapAndResourceSizes = umd12_calc_heap_res_sizes;
	f->pfnCreateHeapAndResource = umd12_create_heap_res;
	f->pfnDestroyHeapAndResource = destroy_heap_res12;
	f->pfnMakeResident = make_resident12;
	f->pfnEvict = evict12;
	f->pfnCalcPrivateOpenedHeapAndResourceSizes = umd12_calc_opened_sizes;
	f->pfnOpenHeapAndResource = umd12_open_heap_res;
	f->pfnCheckResourceVirtualAddress = check_res_va12;
	f->pfnCheckResourceAllocationInfo = umd12_check_res_alloc_info;
	f->pfnCheckSubresourceInfo = check_subresource_info12;
	f->pfnCheckExistingResourceAllocationInfo = check_existing_res_alloc_info12;
	f->pfnCheckResourceAllocationHandle = check_res_alloc_handle12;
	f->pfnOfferResources = offer_resources12;
	f->pfnReclaimResources = reclaim_resources12;
}
