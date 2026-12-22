// SPDX-License-Identifier: MIT
//
// Resources of the drawing device: each one an inner resource of DXMT's.
//
// A resource Windows must see in the kernel (a primary, a swap chain's back
// buffer, a resource shared with another process) also gets one kernel
// allocation, as in milestone 2 (umd_resource.c). If it is a plain 2D
// colour texture of one level, its inner texture is made over a device
// surface: winemetal is asked, just before the inner device makes the
// texture, to put it on a new surface of this process and export it,
// and the surface's token goes into the allocation's description, so the
// kernel driver can hold the surface and show it when Windows flips to the
// allocation (allocation.c, flip.c). Its pixels are drawn by the GPU and
// shown from where they were drawn: no copy anywhere.
//
// A resource opened from another process (OpenResource) is made the same
// way the other way round: the token in the allocation's description is
// imported into this process (RuxnSurfaceImportNext in winemetal)
// and the inner texture is laid over it.
//
// The translation of the creation's flags follows Triton's
// tritonTranslateUsage (tritonResource.c, MIT, Copyright Turing Software
// LLC); the code is ours.

#include <stddef.h>
#include "umd_inner.h"

#define BYTES_PER_PIXEL		4
#define CUBE_FACES		6

typedef BOOL(WINAPI *SURFACE_IMPORT_NEXT)(ULONG64 token, UINT width, UINT height);

static UMD_RESOURCE *resource_of(D3D10DDI_HRESOURCE h)
{
	return h.pDrvPrivate;
}

static UINT bind_flags(UINT ddi)
{
	UINT api = 0;

	if (ddi & D3D10_DDI_BIND_VERTEX_BUFFER)
		api |= D3D11_BIND_VERTEX_BUFFER;
	if (ddi & D3D10_DDI_BIND_INDEX_BUFFER)
		api |= D3D11_BIND_INDEX_BUFFER;
	if (ddi & D3D10_DDI_BIND_CONSTANT_BUFFER)
		api |= D3D11_BIND_CONSTANT_BUFFER;
	if (ddi & D3D10_DDI_BIND_SHADER_RESOURCE)
		api |= D3D11_BIND_SHADER_RESOURCE;
	if (ddi & D3D10_DDI_BIND_STREAM_OUTPUT)
		api |= D3D11_BIND_STREAM_OUTPUT;
	if (ddi & D3D10_DDI_BIND_RENDER_TARGET)
		api |= D3D11_BIND_RENDER_TARGET;
	if (ddi & D3D10_DDI_BIND_DEPTH_STENCIL)
		api |= D3D11_BIND_DEPTH_STENCIL;
	if (ddi & D3D11_DDI_BIND_UNORDERED_ACCESS)
		api |= D3D11_BIND_UNORDERED_ACCESS;
	// A swap chain's buffer is drawn into and, by the compositor, sampled.
	if (ddi & D3D10_DDI_BIND_PRESENT)
		api |= D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
	return api;
}

// Sharing goes by the device surface's token, not by the inner device's
// own shared resources, so the shared flags are left out.
static UINT misc_flags(UINT ddi)
{
	UINT api = 0;

	if (ddi & D3D10_DDI_RESOURCE_AUTO_GEN_MIP_MAP)
		api |= D3D11_RESOURCE_MISC_GENERATE_MIPS;
	if (ddi & D3D11_DDI_RESOURCE_MISC_DRAWINDIRECT_ARGS)
		api |= D3D11_RESOURCE_MISC_DRAWINDIRECT_ARGS;
	if (ddi & D3D11_DDI_RESOURCE_MISC_BUFFER_ALLOW_RAW_VIEWS)
		api |= D3D11_RESOURCE_MISC_BUFFER_ALLOW_RAW_VIEWS;
	if (ddi & D3D11_DDI_RESOURCE_MISC_BUFFER_STRUCTURED)
		api |= D3D11_RESOURCE_MISC_BUFFER_STRUCTURED;
	if (ddi & D3D11_DDI_RESOURCE_MISC_RESOURCE_CLAMP)
		api |= D3D11_RESOURCE_MISC_RESOURCE_CLAMP;
	return api;
}

static UINT cpu_flags(UINT ddi)
{
	return ((ddi & D3D10_DDI_CPU_ACCESS_READ) ? D3D11_CPU_ACCESS_READ : 0) |
	       ((ddi & D3D10_DDI_CPU_ACCESS_WRITE) ? D3D11_CPU_ACCESS_WRITE : 0);
}

static BOOL needs_kernel(const UMD_RESOURCE *r)
{
	return r->primary || (r->misc & D3D10_DDI_RESOURCE_MISC_SHARED) || (r->bind & D3D10_DDI_BIND_PRESENT);
}

// What can lie over a device surface: one level, one slice, one sample,
// four bytes a pixel in blue, green, red, alpha order, as the surface
// descriptor says (pvg_surface.c); or one byte a pixel over a surface a
// quarter as wide (winemetal's wm_surface.c), which DirectComposition's
// shared glyph masks are (run rn15: A8, in nearly every process).
static BOOL fits_surface(const UMD_RESOURCE *r, const D3D11DDIARG_CREATERESOURCE *args)
{
	return r->type == D3D10DDIRESOURCE_TEXTURE2D && r->mip_levels == 1 && r->array_size == 1 &&
	       args->SampleDesc.Count <= 1 &&
	       (r->format == DXGI_FORMAT_B8G8R8A8_UNORM || r->format == DXGI_FORMAT_B8G8R8X8_UNORM ||
		r->format == DXGI_FORMAT_B8G8R8A8_UNORM_SRGB || r->format == DXGI_FORMAT_B8G8R8X8_UNORM_SRGB ||
		r->format == DXGI_FORMAT_B8G8R8A8_TYPELESS || r->format == DXGI_FORMAT_B8G8R8X8_TYPELESS ||
		r->format == DXGI_FORMAT_R16G16B16A16_FLOAT || r->format == DXGI_FORMAT_R16G16B16A16_TYPELESS ||
		r->format == DXGI_FORMAT_A8_UNORM || r->format == DXGI_FORMAT_R8_UNORM ||
		// RGBA8 / R10G10B10A2 share 4 bytes/pixel read identically by
		// maker and opener, never directly as a primary which the
		// display reads as BGRA8 (converted via r->display instead).
		(umd_inner_hdr10() && (r->format == DXGI_FORMAT_R10G10B10A2_UNORM ||
				       r->format == DXGI_FORMAT_R10G10B10A2_TYPELESS)) ||
		(!r->primary && (r->format == DXGI_FORMAT_R8G8B8A8_UNORM ||
				 r->format == DXGI_FORMAT_R8G8B8A8_UNORM_SRGB ||
				 r->format == DXGI_FORMAT_R8G8B8A8_TYPELESS ||
				 r->format == DXGI_FORMAT_R10G10B10A2_UNORM ||
				 r->format == DXGI_FORMAT_R10G10B10A2_TYPELESS)));
}

static BOOL convertible_primary(const UMD_RESOURCE *r, const D3D11DDIARG_CREATERESOURCE *args)
{
	return r->primary && r->type == D3D10DDIRESOURCE_TEXTURE2D && r->mip_levels == 1 && r->array_size == 1 &&
	       args->SampleDesc.Count <= 1 &&
	       (r->format == DXGI_FORMAT_R8G8B8A8_UNORM || r->format == DXGI_FORMAT_R8G8B8A8_UNORM_SRGB ||
		r->format == DXGI_FORMAT_R8G8B8A8_TYPELESS || r->format == DXGI_FORMAT_R10G10B10A2_UNORM ||
		r->format == DXGI_FORMAT_R10G10B10A2_TYPELESS);
}

static HRESULT make_primary_display(UMD_DEVICE *dev, UMD_RESOURCE *r)
{
	D3D11_TEXTURE2D_DESC d = { 0 };
	HRESULT hr;

	d.Width = r->width;
	d.Height = r->height;
	d.MipLevels = 1;
	d.ArraySize = 1;
	d.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
	d.SampleDesc.Count = 1;
	d.Usage = D3D11_USAGE_DEFAULT;
	d.BindFlags = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
	if (!umd_inner_surface_next(r->width, r->height))
		return E_FAIL;
	hr = umd_inner_checked(ID3D11Device1_CreateTexture2D(dev->inner, &d, NULL,
							     (ID3D11Texture2D **)&r->display),
			       (void **)&r->display);
	if (SUCCEEDED(hr))
		r->surface_token = umd_inner_surface_token();
	if (SUCCEEDED(hr) && !r->surface_token) {
		ID3D11Resource_Release(r->display);
		r->display = NULL;
		hr = E_FAIL;
	}
	return hr;
}

static UINT nv12_pitch(UINT width)
{
	UINT min_w = width ? width : 16;

	return (min_w + 15u) & ~15u;
}

static UINT nv12_uv_dim(UINT dim)
{
	return dim > 1 ? (dim + 1u) / 2u : 1u;
}

static SIZE_T nv12_slice_bytes(const UMD_RESOURCE *r)
{
	return (SIZE_T)nv12_pitch(r->width) * (r->height + nv12_uv_dim(r->height));
}

static void nv12_copy_rows(BYTE *dst, UINT dpitch, const BYTE *src, UINT spitch, UINT width, UINT rows)
{
	UINT row;

	if (width == spitch && width == dpitch) {
		umd_copy(dst, src, (SIZE_T)width * rows);
		return;
	}
	for (row = 0; row < rows; row++)
		umd_copy(dst + (SIZE_T)row * dpitch, src + (SIZE_T)row * spitch, width);
}

// DXMT reads back separate R8 and RG8 textures. Keep them only on staging
// resources that receive GPU copies. A pending box describes where to put
// the packed rows in the CPU slice once Map or another copy needs them.
struct umd_nv12_readback {
	ID3D11Resource *y, *uv;
	D3D11_BOX pending[];
};

static void nv12_release_readback(struct umd_nv12_readback *rb)
{
	if (rb->uv)
		ID3D11Resource_Release(rb->uv);
	if (rb->y)
		ID3D11Resource_Release(rb->y);
	umd_free(rb);
}

// Called with the context lock held. The caller queues both planes before
// either is mapped so a full array copy can complete in one submission.
static HRESULT nv12_make_readback(UMD_DEVICE *dev, UMD_RESOURCE *r)
{
	struct umd_nv12_readback *rb;
	D3D11_TEXTURE2D_DESC d = { r->width, r->height, 1, r->array_size, DXGI_FORMAT_R8_UNORM,
				   { 1, 0 }, D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ, 0 };
	HRESULT hr;

	if (r->readback)
		return S_OK;
	rb = umd_alloc(sizeof(*rb) + (SIZE_T)r->array_size * sizeof(*rb->pending));
	if (!rb)
		return E_OUTOFMEMORY;
	umd_inner_clear_failures();
	hr = umd_inner_checked(ID3D11Device1_CreateTexture2D(dev->inner, &d, NULL, (ID3D11Texture2D **)&rb->y),
			       (void **)&rb->y);
	if (SUCCEEDED(hr)) {
		d.Width = nv12_uv_dim(r->width);
		d.Height = nv12_uv_dim(r->height);
		d.Format = DXGI_FORMAT_R8G8_UNORM;
		umd_inner_clear_failures();
		hr = umd_inner_checked(ID3D11Device1_CreateTexture2D(dev->inner, &d, NULL,
							     (ID3D11Texture2D **)&rb->uv), (void **)&rb->uv);
	}
	if (FAILED(hr))
		nv12_release_readback(rb);
	else
		r->readback = rb;
	return hr;
}

static BOOL nv12_collect(UMD_DEVICE *dev, UMD_RESOURCE *r, UINT sub, UINT flags)
{
	struct umd_nv12_readback *rb = r->readback;
	D3D11_MAPPED_SUBRESOURCE y, uv;
	D3D11_BOX *box;
	HRESULT hr;

	if (!rb || !rb->pending[sub].right)
		return TRUE;
	box = &rb->pending[sub];
	umd_lock(dev);
	hr = ID3D11DeviceContext1_Map(dev->context_inner, rb->y, sub, D3D11_MAP_READ, flags, &y);
	if (SUCCEEDED(hr)) {
		hr = ID3D11DeviceContext1_Map(dev->context_inner, rb->uv, sub, D3D11_MAP_READ, flags, &uv);
		if (SUCCEEDED(hr)) {
			UINT pitch = nv12_pitch(r->width);
			BYTE *out = (BYTE *)r->cpu + (SIZE_T)sub * nv12_slice_bytes(r);
			UINT w = box->right - box->left, h = box->bottom - box->top;

			nv12_copy_rows(out + (SIZE_T)box->top * pitch + box->left, pitch, y.pData, y.RowPitch, w, h);
			nv12_copy_rows(out + (SIZE_T)(r->height + box->top / 2u) * pitch + box->left,
				       pitch, uv.pData, uv.RowPitch, w, h / 2u);
			ID3D11DeviceContext1_Unmap(dev->context_inner, rb->uv, sub);
			box->right = 0;
		}
		ID3D11DeviceContext1_Unmap(dev->context_inner, rb->y, sub);
	}
	umd_unlock(dev);
	if (FAILED(hr)) {
		if (hr == DXGI_ERROR_WAS_STILL_DRAWING)
			dev->core->pfnSetErrorCb(dev->core_layer, DXGI_DDI_ERR_WASSTILLDRAWING);
		else
			umd_error(dev, hr, "NV12 readback Map failed");
		return FALSE;
	}
	return TRUE;
}

static void nv12_copy_init(UMD_RESOURCE *r, const D3D11_SUBRESOURCE_DATA *data)
{
	UINT spitch = nv12_pitch(r->width), uv_h = nv12_uv_dim(r->height), i, row;
	SIZE_T sbytes = nv12_slice_bytes(r), uv_row = (SIZE_T)nv12_uv_dim(r->width) * 2u;

	if (!data)
		return;
	for (i = 0; i < r->array_size; i++) {
		const BYTE *src = (const BYTE *)data[i].pSysMem;
		BYTE *dst = (BYTE *)r->cpu + (SIZE_T)i * sbytes;
		UINT src_pitch = data[i].SysMemPitch;

		if (!src || !src_pitch)
			continue;
		// With no row padding, the Y and UV planes form one span.
		if (src_pitch == spitch && spitch == r->width) {
			umd_copy(dst, src, sbytes);
			continue;
		}
		for (row = 0; row < r->height; row++)
			umd_copy(dst + (SIZE_T)row * spitch, src + (SIZE_T)row * src_pitch, r->width);
		for (row = 0; row < uv_h; row++)
			umd_copy(dst + (SIZE_T)(r->height + row) * spitch,
				 src + (SIZE_T)(r->height + row) * src_pitch, uv_row);
	}
}

static void nv12_upload_slice(UMD_DEVICE *dev, UMD_RESOURCE *dst, UINT sub, const D3D10_DDI_BOX *box,
			      const VOID *data, UINT row_pitch, UINT flags)
{
	D3D11_BOX ybox, uvbox;
	const BYTE *src = (const BYTE *)data;
	UINT l = box ? box->left : 0, t = box ? box->top : 0;
	UINT r = box ? (UINT)box->right : dst->width, b = box ? (UINT)box->bottom : dst->height;
	const BYTE *uv_src;

	if (!dst->inner || !dst->inner_uv || !src || !row_pitch)
		return;
	if (r <= l || b <= t)
		return;
	ybox.left = l;
	ybox.top = t;
	ybox.front = 0;
	ybox.right = r;
	ybox.bottom = b;
	ybox.back = 1;
	uvbox.left = l / 2u;
	uvbox.top = t / 2u;
	uvbox.front = 0;
	uvbox.right = (r + 1u) / 2u;
	uvbox.bottom = (b + 1u) / 2u;
	uvbox.back = 1;
	uv_src = src + (SIZE_T)row_pitch * dst->height;
	ID3D11DeviceContext1_UpdateSubresource1(dev->context_inner, dst->inner, sub, box ? &ybox : NULL, src,
						row_pitch, 0, flags);
	ID3D11DeviceContext1_UpdateSubresource1(dev->context_inner, dst->inner_uv, sub, box ? &uvbox : NULL,
						uv_src, row_pitch, 0, flags);
}

static HRESULT make_nv12_inner(UMD_DEVICE *dev, UMD_RESOURCE *r, D3D11_USAGE usage, UINT bind, UINT cpu,
			       const D3D11_SUBRESOURCE_DATA *data)
{
	D3D11_TEXTURE2D_DESC y = { 0 }, uv = { 0 };
	SIZE_T total = nv12_slice_bytes(r) * r->array_size;
	HRESULT hr;
	UINT i;

	if (usage == D3D11_USAGE_STAGING || usage == D3D11_USAGE_DYNAMIC || cpu != 0) {
		r->cpu = umd_alloc(total);
		if (!r->cpu)
			return E_OUTOFMEMORY;
		nv12_copy_init(r, data);
	}
	if (usage == D3D11_USAGE_STAGING)
		return S_OK;
	// DXMT does not implement DXGI_FORMAT_NV12 directly, so represent an
	// NV12 resource on the GPU as separate R8_UNORM (Y) and R8G8_UNORM (UV)
	// textures on the inner device.
	y.Width = r->width;
	y.Height = r->height;
	y.MipLevels = r->mip_levels;
	y.ArraySize = r->array_size;
	y.Format = DXGI_FORMAT_R8_UNORM;
	y.SampleDesc.Count = 1;
	y.Usage = D3D11_USAGE_DEFAULT;
	y.BindFlags = (bind & ~D3D11_BIND_DECODER) | D3D11_BIND_SHADER_RESOURCE;
	hr = ID3D11Device1_CreateTexture2D(dev->inner, &y, NULL, (ID3D11Texture2D **)&r->inner);
	if (FAILED(hr))
		return hr;
	uv = y;
	uv.Width = nv12_uv_dim(r->width);
	uv.Height = nv12_uv_dim(r->height);
	uv.Format = DXGI_FORMAT_R8G8_UNORM;
	hr = ID3D11Device1_CreateTexture2D(dev->inner, &uv, NULL, (ID3D11Texture2D **)&r->inner_uv);
	if (FAILED(hr)) {
		ID3D11Resource_Release(r->inner);
		r->inner = NULL;
		return hr;
	}
	if (data) {
		for (i = 0; i < r->array_size; i++) {
			if (data[i].pSysMem && data[i].SysMemPitch)
				nv12_upload_slice(dev, r, i * r->mip_levels, NULL, data[i].pSysMem,
						  data[i].SysMemPitch, 0);
		}
	}
	return S_OK;
}

static HRESULT make_inner(UMD_DEVICE *dev, UMD_RESOURCE *r, const D3D11DDIARG_CREATERESOURCE *args)
{
	// The runtime's initial data has the API's layout, field for field.
	const D3D11_SUBRESOURCE_DATA *data = (const D3D11_SUBRESOURCE_DATA *)args->pInitialDataUP;
	D3D11_USAGE usage = (D3D11_USAGE)args->Usage;	// the DDI's values are the API's
	UINT bind = bind_flags(args->BindFlags), misc = misc_flags(args->MiscFlags);
	UINT cpu = cpu_flags(args->MapFlags);

	if (r->type == D3D10DDIRESOURCE_TEXTURE2D && r->format == DXGI_FORMAT_NV12)
		return make_nv12_inner(dev, r, usage, bind, cpu, data);

	switch (r->type) {
	case D3D10DDIRESOURCE_BUFFER:
	case D3D11DDIRESOURCE_BUFFEREX: {
		D3D11_BUFFER_DESC d = { r->width, usage, bind, cpu, misc, args->ByteStride };

		return ID3D11Device1_CreateBuffer(dev->inner, &d, data, (ID3D11Buffer **)&r->inner);
	}
	case D3D10DDIRESOURCE_TEXTURE1D: {
		D3D11_TEXTURE1D_DESC d = { r->width, r->mip_levels, r->array_size, (DXGI_FORMAT)r->format,
					   usage, bind, cpu, misc };

		return ID3D11Device1_CreateTexture1D(dev->inner, &d, data, (ID3D11Texture1D **)&r->inner);
	}
	case D3D10DDIRESOURCE_TEXTURE2D:
	case D3D10DDIRESOURCE_TEXTURECUBE: {
		D3D11_TEXTURE2D_DESC d = { r->width, r->height, r->mip_levels, r->array_size,
					   (DXGI_FORMAT)r->format, args->SampleDesc, usage, bind, cpu, misc };

		if (r->type == D3D10DDIRESOURCE_TEXTURECUBE) {
			d.MiscFlags |= D3D11_RESOURCE_MISC_TEXTURECUBE;
			d.ArraySize = r->array_size ? r->array_size : CUBE_FACES;
		}
		return ID3D11Device1_CreateTexture2D(dev->inner, &d, data, (ID3D11Texture2D **)&r->inner);
	}
	case D3D10DDIRESOURCE_TEXTURE3D: {
		D3D11_TEXTURE3D_DESC d = { r->width, r->height, r->depth, r->mip_levels,
					   (DXGI_FORMAT)r->format, usage, bind, cpu, misc };

		return ID3D11Device1_CreateTexture3D(dev->inner, &d, data, (ID3D11Texture3D **)&r->inner);
	}
	default:
		return E_INVALIDARG;
	}
}

static UINT surface_bpp(UINT format)
{
	return (format == DXGI_FORMAT_R16G16B16A16_FLOAT ||
		format == DXGI_FORMAT_R16G16B16A16_TYPELESS) ? 8u : BYTES_PER_PIXEL;
}

// One kernel allocation for the whole resource, naming its surface if it
// has one.
static HRESULT allocate(UMD_DEVICE *dev, UMD_RESOURCE *r, const D3D11DDIARG_CREATERESOURCE *args)
{
	struct ruxnwddm_alloc_info info;
	D3DDDI_ALLOCATIONINFO ai;
	D3DDDICB_ALLOCATE cb;
	UINT bpp = surface_bpp(r->display ? DXGI_FORMAT_B8G8R8A8_UNORM : r->format);
	HRESULT hr;

	umd_zero(&info, sizeof(info));
	info.magic = RUXNWDDM_UMD_MAGIC;
	info.kind = r->type == D3D10DDIRESOURCE_BUFFER ? RUXNWDDM_ALLOC_BUFFER : RUXNWDDM_ALLOC_TEXTURE;
	info.flags = (r->primary ? RUXNWDDM_ALLOC_PRIMARY : 0) |
		     ((r->misc & D3D10_DDI_RESOURCE_MISC_SHARED) ? RUXNWDDM_ALLOC_SHARED : 0) |
		     (r->surface_token ? RUXNWDDM_ALLOC_SURFACE : 0);
	info.format = r->display ? DXGI_FORMAT_B8G8R8A8_UNORM : r->format;
	info.width = r->width;
	info.height = r->height;
	info.pitch = RUXNWDDM_SURFACE_WIDTH(r->width) * bpp;
	info.api_format = r->display ? r->format : 0;
	info.size = r->display ? ((SIZE_T)r->width * r->height * bpp) : r->bytes;
	info.surface_token = r->surface_token;

	umd_zero(&ai, sizeof(ai));
	ai.pPrivateDriverData = &info;
	ai.PrivateDriverDataSize = sizeof(info);
	if (r->primary && args->pPrimaryDesc) {
		ai.Flags.Primary = 1;
		ai.VidPnSourceId = args->pPrimaryDesc->VidPnSourceId;
	}
	umd_zero(&cb, sizeof(cb));
	cb.hResource = r->runtime.handle;
	cb.NumAllocations = 1;
	cb.pAllocationInfo = &ai;
	hr = dev->kt->pfnAllocateCb(dev->runtime.handle, &cb);
	if (SUCCEEDED(hr)) {
		r->allocation = ai.hAllocation;
		r->kernel_resource = cb.hKMResource;
		umd_make_resident(dev, r->allocation);
	}
	return hr;
}

static void APIENTRY create_resource(D3D10DDI_HDEVICE h, const D3D11DDIARG_CREATERESOURCE *args,
				     D3D10DDI_HRESOURCE hres, D3D10DDI_HRTRESOURCE rt)
{
	UMD_DEVICE *dev = umd_device(h);
	UMD_RESOURCE *r = resource_of(hres);
	const D3D10DDI_MIPINFO *mip = args->pMipInfoList;
	HRESULT hr;

	umd_zero(r, sizeof(*r));
	r->type = args->ResourceDimension;
	r->bind = args->BindFlags;
	r->misc = args->MiscFlags;
	r->usage = args->Usage;
	r->cpu_access = args->MapFlags;
	r->format = args->Format;
	r->runtime = rt;
	r->width = mip ? mip[0].TexelWidth : 0;
	r->height = mip && mip[0].TexelHeight ? mip[0].TexelHeight : 1;
	r->depth = mip && mip[0].TexelDepth ? mip[0].TexelDepth : 1;
	r->mip_levels = args->MipLevels ? args->MipLevels : 1;
	r->array_size = args->ArraySize ? args->ArraySize : 1;
	r->samples = args->SampleDesc.Count > 1 ? args->SampleDesc.Count : 1;
	r->primary = args->pPrimaryDesc != NULL;
	r->bytes = (SIZE_T)r->width * r->height *
		   (r->type == D3D10DDIRESOURCE_BUFFER ? 1 : surface_bpp(r->format));

	umd_lock(dev);
	// Asked just before the texture is made, in this thread: winemetal
	// takes the request with the next texture of this size.
	if (convertible_primary(r, args) && !fits_surface(r, args) && umd_inner_surface_next(r->width, r->height)) {
		umd_inner_clear_failures();
		hr = umd_inner_checked(make_inner(dev, r, args), (void **)&r->inner);
		r->inner_token = umd_inner_surface_token();
		if (SUCCEEDED(hr) && r->inner_token) {
			umd_inner_clear_failures();
			hr = make_primary_display(dev, r);
		} else if (SUCCEEDED(hr)) {
			hr = E_FAIL;
		}
		if (FAILED(hr) && r->inner) {
			ID3D11Resource_Release(r->inner);
			r->inner = NULL;
			r->inner_token = 0;
		}
		umd_log("CreateResource primary convert fmt/hr", ((ULONG64)r->format << 32) | (ULONG)hr);
	} else if (needs_kernel(r) && fits_surface(r, args) && umd_inner_surface_next(r->width, r->height)) {
		umd_inner_clear_failures();
		hr = umd_inner_checked(make_inner(dev, r, args), (void **)&r->inner);
		r->surface_token = umd_inner_surface_token();
	} else {
		umd_inner_clear_failures();
		hr = umd_inner_checked(make_inner(dev, r, args), (void **)&r->inner);
	}
	umd_unlock(dev);
	if (SUCCEEDED(hr) && needs_kernel(r))
		hr = allocate(dev, r, args);
	umd_log("CreateResource bind", r->bind);
	umd_log("CreateResource fmt,samples,w,h",
		(ULONG64)r->format << 48 | (ULONG64)r->samples << 40 | (ULONG64)(r->width & 0xfffff) << 20 |
		(r->height & 0xfffff));
	umd_log("CreateResource surface token", r->surface_token);
	// What another process will open without its pixels: format, levels,
	// size (run rn14: twelve such in dwm, made by whom not known).
	if (needs_kernel(r) && !r->surface_token)
		umd_log("CreateResource: needs the kernel, no surface: format, levels, width, height",
			(ULONG64)r->format << 48 | (ULONG64)r->mip_levels << 40 | (ULONG64)r->width << 20 | r->height);
	if (FAILED(hr)) {
		umd_error(dev, hr, "CreateResource failed");
		return;
	}
	// Creates come from any thread (free threaded, umd_adapter.c).
	InterlockedIncrement((volatile LONG *)&dev->resources);
	if (r->allocation)
		umd_note(dev, UMD_NOTE_CREATE_RESOURCE, (r->primary ? 2 : 1) | (r->surface_token ? 4 : 0));
}

// A resource another process made and shares: its allocation's description
// names the surface its pixels are, which this process imports.
static void APIENTRY open_resource(D3D10DDI_HDEVICE h, const D3D10DDIARG_OPENRESOURCE *args,
				   D3D10DDI_HRESOURCE hres, D3D10DDI_HRTRESOURCE rt)
{
	UMD_DEVICE *dev = umd_device(h);
	UMD_RESOURCE *r = resource_of(hres);
	const struct ruxnwddm_alloc_info *info = NULL;
	SURFACE_IMPORT_NEXT import_next;
	D3D11_TEXTURE2D_DESC d;
	HRESULT hr = E_INVALIDARG;

	umd_zero(r, sizeof(*r));
	r->runtime = rt;
	r->type = D3D10DDIRESOURCE_TEXTURE2D;
	r->mip_levels = r->array_size = r->depth = r->samples = 1;
	if (args->NumAllocations && args->pOpenAllocationInfo) {
		r->allocation = args->pOpenAllocationInfo[0].hAllocation;
		if (args->pOpenAllocationInfo[0].PrivateDriverDataSize >= sizeof(*info))
			info = args->pOpenAllocationInfo[0].pPrivateDriverData;
	}
	r->kernel_resource = args->hKMResource.handle;
	r->opened = TRUE;
	if (!info || info->magic != RUXNWDDM_UMD_MAGIC) {
		umd_error(dev, hr, "OpenResource: not one of ours");
		return;
	}
	r->width = info->width;
	r->height = info->height;
	r->format = info->format;
	r->surface_token = (info->flags & RUXNWDDM_ALLOC_SURFACE) ? info->surface_token : 0;
	HMODULE wm = GetModuleHandleW(
#ifdef _WIN64
		L"winemetal.dll"
#else
		L"winemetal32.dll"
#endif
	);
	if (!wm)
		wm = GetModuleHandleW(L"winemetal.dll");
	import_next = (SURFACE_IMPORT_NEXT)(void *)GetProcAddress(wm, "RuxnSurfaceImportNext");
	umd_zero(&d, sizeof(d));
	d.Width = r->width;
	d.Height = r->height;
	d.MipLevels = d.ArraySize = d.SampleDesc.Count = 1;
	d.Format = (DXGI_FORMAT)r->format;
	d.Usage = D3D11_USAGE_DEFAULT;
	d.BindFlags = D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET;
	// A resource with no surface (made by a process that does not draw
	// through the inner device, or in a form no surface takes) gets a
	// texture of its own: the opener goes on, but sees none of the
	// maker's pixels (run rn8: the compositor failed on such opens of
	// windows made before it drew this way).
	umd_lock(dev);
	umd_inner_clear_failures();
	if (r->format == DXGI_FORMAT_NV12)
		hr = make_nv12_inner(dev, r, D3D11_USAGE_DEFAULT,
				     D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET, 0, NULL);
	else if (!r->surface_token)
		hr = ID3D11Device1_CreateTexture2D(dev->inner, &d, NULL, (ID3D11Texture2D **)&r->inner);
	else if (import_next && import_next(r->surface_token, r->width, r->height))
		hr = ID3D11Device1_CreateTexture2D(dev->inner, &d, NULL, (ID3D11Texture2D **)&r->inner);
	hr = umd_inner_checked(hr, (void **)&r->inner);
	umd_unlock(dev);
	umd_log(r->surface_token ? "OpenResource surface token" : "OpenResource: no surface, a texture of its own",
		r->surface_token ? r->surface_token :
				   ((ULONG64)r->format << 48 | (ULONG64)r->width << 24 | r->height));
	if (FAILED(hr))
		umd_error(dev, hr, "OpenResource failed");
}

static void APIENTRY destroy_resource(D3D10DDI_HDEVICE h, D3D10DDI_HRESOURCE hres)
{
	UMD_DEVICE *dev = umd_device(h);
	UMD_RESOURCE *r = resource_of(hres);
	D3DDDICB_DEALLOCATE cb;

	if (r->inner_token || r->surface_token)
		umd_blt_forget(dev, r->inner_token, r->surface_token);
	if (r->inner || r->inner_uv || r->display || r->readback) {
		umd_lock(dev);
		if (r->readback) {
			nv12_release_readback(r->readback);
			r->readback = NULL;
		}
		if (r->display) {
			ID3D11Resource_Release(r->display);
			r->display = NULL;
		}
		if (r->inner_uv) {
			ID3D11Resource_Release(r->inner_uv);
			r->inner_uv = NULL;
		}
		if (r->inner) {
			ID3D11Resource_Release(r->inner);
			r->inner = NULL;
		}
		umd_unlock(dev);
	}
	umd_free(r->cpu);
	r->cpu = NULL;
	// Made or opened, the resource's allocations are let go here, by the
	// runtime's handle, as the milestone 2 path does (umd_resource.c).
	// Opened ones were once left to the runtime, which never closed them:
	// the compositor kept every window's shared allocations open after the
	// window's program had ended, each holding its surface's memory, and
	// after half an hour of use no new program could draw (runs rn63 to
	// rn65). The kernel's own handle is no test for it: that stays 0 for a
	// resource this process made, and a resized swap chain's buffers leaked.
	if (r->allocation && dev->kt->pfnDeallocateCb) {
		HRESULT hr;

		umd_zero(&cb, sizeof(cb));
		cb.hResource = r->runtime.handle;
		hr = dev->kt->pfnDeallocateCb(dev->runtime.handle, &cb);
		if (r->opened && FAILED(hr))
			umd_log("DestroyResource: an opened resource's deallocation failed", (ULONG64)(LONG)hr);
	}
}

// Map, in every flavour the runtime has: the inner context's own, whose
// memory is the buffer object the device reads, so nothing is copied.
static void APIENTRY map(D3D10DDI_HDEVICE h, D3D10DDI_HRESOURCE hres, UINT sub, D3D10_DDI_MAP type,
			 UINT flags, D3D10DDI_MAPPED_SUBRESOURCE *mapped)
{
	UMD_DEVICE *dev = umd_device(h);
	UMD_RESOURCE *r = resource_of(hres);
	D3D11_MAPPED_SUBRESOURCE m;
	HRESULT hr;

	if (r->format == DXGI_FORMAT_NV12 && r->cpu) {
		SIZE_T sbytes;
		UINT pitch;

		if (sub >= r->array_size) {
			umd_zero(mapped, sizeof(*mapped));
			umd_error(dev, E_INVALIDARG, "NV12 Map: invalid slice");
			return;
		}
		if (!nv12_collect(dev, r, sub, flags) || umd_inner_work_lost(dev)) {
			umd_zero(mapped, sizeof(*mapped));
			return;
		}
		pitch = nv12_pitch(r->width);
		sbytes = nv12_slice_bytes(r);
		mapped->pData = (BYTE *)r->cpu + (SIZE_T)sub * sbytes;
		mapped->RowPitch = pitch;
		mapped->DepthPitch = (UINT)sbytes;
		return;
	}
	if (!r->inner) {
		umd_zero(mapped, sizeof(*mapped));
		umd_error(dev, E_INVALIDARG, "Map: no inner resource");
		return;
	}
	umd_lock(dev);
	// The DDI's map types and the do-not-wait flag have the API's values.
	hr = ID3D11DeviceContext1_Map(dev->context_inner, r->inner, sub, (D3D11_MAP)type, flags, &m);
	umd_unlock(dev);
	if (SUCCEEDED(hr) && umd_inner_work_lost(dev)) {
		umd_lock(dev);
		ID3D11DeviceContext1_Unmap(dev->context_inner, r->inner, sub);
		umd_unlock(dev);
		umd_zero(mapped, sizeof(*mapped));
		return;
	}
	if (FAILED(hr)) {
		umd_zero(mapped, sizeof(*mapped));
		// A nonblocking Map that would wait uses a different HRESULT
		// on the inner D3D11 API and the runtime's DDI.
		if (hr == DXGI_ERROR_WAS_STILL_DRAWING)
			hr = DXGI_DDI_ERR_WASSTILLDRAWING;
		else
			umd_log("Map failed", (ULONG)hr);
		dev->core->pfnSetErrorCb(dev->core_layer, umd_runtime_error(hr));
		return;
	}
	// Publish the result after the work-loss check in one 16-byte copy on ARM64.
	_Static_assert(sizeof(*mapped) == sizeof(m) &&
		       offsetof(D3D10DDI_MAPPED_SUBRESOURCE, pData) == offsetof(D3D11_MAPPED_SUBRESOURCE, pData) &&
		       offsetof(D3D10DDI_MAPPED_SUBRESOURCE, RowPitch) == offsetof(D3D11_MAPPED_SUBRESOURCE, RowPitch) &&
		       offsetof(D3D10DDI_MAPPED_SUBRESOURCE, DepthPitch) == offsetof(D3D11_MAPPED_SUBRESOURCE, DepthPitch),
		       "mapped subresource layout");
	__builtin_memcpy(mapped, &m, sizeof(m));
}

static void APIENTRY unmap(D3D10DDI_HDEVICE h, D3D10DDI_HRESOURCE hres, UINT sub)
{
	UMD_DEVICE *dev = umd_device(h);
	UMD_RESOURCE *r = resource_of(hres);

	// Our pinned DXMT (faa73e4, d3d11_context_imm.cpp) renames dynamic
	// buffers at Map. Its Unmap acts only on staging resources and
	// dynamic textures. Keep the CPU store barrier for mapped writes
	// without taking both context locks on every buffer upload.
	if (r->usage == D3D10_DDI_USAGE_DYNAMIC &&
	    (r->type == D3D10DDIRESOURCE_BUFFER || r->type == D3D11DDIRESOURCE_BUFFEREX)) {
		MemoryBarrier();
		return;
	}
	if (r->format == DXGI_FORMAT_NV12 && r->cpu) {
		if (r->inner && r->inner_uv) {
			UINT pitch = nv12_pitch(r->width);
			SIZE_T sbytes = nv12_slice_bytes(r);
			UINT slice = sub < r->array_size ? sub : 0;

			umd_lock(dev);
			nv12_upload_slice(dev, r, sub, NULL, (BYTE *)r->cpu + (SIZE_T)slice * sbytes,
					  pitch, 0);
			umd_unlock(dev);
		}
		return;
	}
	if (!r->inner)
		return;
	umd_lock(dev);
	ID3D11DeviceContext1_Unmap(dev->context_inner, r->inner, sub);
	umd_unlock(dev);
}

// Whether a staging resource's copy is still under way: the inner device
// is asked without waiting.
static BOOL APIENTRY is_staging_busy(D3D10DDI_HDEVICE h, D3D10DDI_HRESOURCE hres)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(hres);
	return FALSE;	// every submit is waited for in winemetal
}

void umd_nv12_update(UMD_DEVICE *dev, UMD_RESOURCE *dst, UINT sub, const D3D10_DDI_BOX *box,
		     const VOID *data, UINT row_pitch, UINT flags)
{
	if (!dst || !data || !row_pitch)
		return;
	if (!dst->inner || !dst->inner_uv)
		return;
	umd_lock(dev);
	nv12_upload_slice(dev, dst, sub, box, data, row_pitch, flags);
	umd_unlock(dev);
}

void umd_nv12_copy(UMD_DEVICE *dev, UMD_RESOURCE *dst, UMD_RESOURCE *src)
{
	UINT i, count;

	if (!dst || !src || dst->format != DXGI_FORMAT_NV12 || src->format != DXGI_FORMAT_NV12 ||
	    dst->width != src->width || dst->height != src->height || dst->array_size != src->array_size)
		return;
	count = src->array_size;
	if (src->readback)
		for (i = 0; i < count; i++)
			if (!nv12_collect(dev, src, i, 0))
				return;
	if (!src->cpu && src->inner && src->inner_uv && dst->cpu && !dst->inner) {
		HRESULT hr;

		umd_lock(dev);
		hr = nv12_make_readback(dev, dst);
		if (SUCCEEDED(hr)) {
			struct umd_nv12_readback *rb = dst->readback;

			ID3D11DeviceContext1_CopyResource(dev->context_inner, rb->y, src->inner);
			ID3D11DeviceContext1_CopyResource(dev->context_inner, rb->uv, src->inner_uv);
			for (i = 0; i < count; i++)
				rb->pending[i] = (D3D11_BOX){ 0, 0, 0, dst->width, dst->height, 1 };
		}
		umd_unlock(dev);
		if (FAILED(hr))
			umd_error(dev, hr, "NV12 readback allocation failed");
		return;
	}
	if (src->cpu && dst->inner && dst->inner_uv) {
		UINT pitch = nv12_pitch(src->width);
		SIZE_T sbytes = nv12_slice_bytes(src);

		umd_lock(dev);
		for (i = 0; i < count; i++)
			nv12_upload_slice(dev, dst, i * dst->mip_levels, NULL,
					  (const BYTE *)src->cpu + (SIZE_T)i * sbytes, pitch, 0);
		umd_unlock(dev);
		return;
	}
	if (src->inner && src->inner_uv && dst->inner && dst->inner_uv) {
		umd_lock(dev);
		ID3D11DeviceContext1_CopyResource(dev->context_inner, dst->inner, src->inner);
		ID3D11DeviceContext1_CopyResource(dev->context_inner, dst->inner_uv, src->inner_uv);
		umd_unlock(dev);
		return;
	}
	if (src->cpu && dst->cpu) {
		if (dst->readback)
			umd_zero(dst->readback->pending, (SIZE_T)count * sizeof(D3D11_BOX));
		umd_copy(dst->cpu, src->cpu, nv12_slice_bytes(src) * count);
	}
}

void umd_nv12_copy_region(UMD_DEVICE *dev, UMD_RESOURCE *dst, UINT dst_sub, UINT x, UINT y,
			  UMD_RESOURCE *src, UINT src_sub, const D3D10_DDI_BOX *box, UINT flags)
{
	D3D11_BOX ybox, uvbox;
	UINT l, t, r, b, w, h, ul, ut, uw, uh;

	// NV12 has one mip level. Each subresource selects a whole Y/UV pair.
	if (!dst || !src || dst->format != DXGI_FORMAT_NV12 || src->format != DXGI_FORMAT_NV12 ||
	    src_sub >= src->array_size || dst_sub >= dst->array_size ||
	    (box && (box->front != 0 || box->back != 1)))
		return;
	l = box ? box->left : 0;
	t = box ? box->top : 0;
	r = box ? (UINT)box->right : src->width;
	b = box ? (UINT)box->bottom : src->height;
	if (r <= l || b <= t || r > src->width || b > src->height)
		return;
	w = r - l;
	h = b - t;
	if (x >= dst->width || y >= dst->height || w > dst->width - x || h > dst->height - y)
		return;
	ul = l / 2u;
	ut = t / 2u;
	uw = (r + 1u) / 2u - ul;
	uh = (b + 1u) / 2u - ut;
	if (uw > nv12_uv_dim(dst->width) - x / 2u || uh > nv12_uv_dim(dst->height) - y / 2u)
		return;
	if (!src->cpu && (!src->inner || !src->inner_uv))
		return;
	if (!dst->inner ? !dst->cpu : !dst->inner_uv)
		return;
	if (!src->cpu && !dst->inner && ((l | t | r | b | x | y) & 1u))
		return;
	if (src->readback && !nv12_collect(dev, src, src_sub, 0))
		return;
	if (dst->readback) {
		D3D11_BOX *old = &dst->readback->pending[dst_sub];

		// If the new rectangle covers every pending pixel, no wait is needed.
		if (old->right && x <= old->left && y <= old->top && x + w >= old->right && y + h >= old->bottom)
			old->right = 0;
		else if (!nv12_collect(dev, dst, dst_sub, 0))
			return;
	}
	if (src->cpu) {
		UINT spitch = nv12_pitch(src->width);
		const BYTE *src_slice, *ysrc, *uvsrc;

		src_slice = (const BYTE *)src->cpu + (SIZE_T)src_sub * nv12_slice_bytes(src);
		ysrc = src_slice + (SIZE_T)t * spitch + l;
		uvsrc = src_slice + (SIZE_T)(src->height + ut) * spitch + ul * 2u;
		// Staging textures have no inner planes. Each UV texel holds two bytes.
		if (!dst->inner) {
			UINT dpitch = nv12_pitch(dst->width);
			BYTE *out = (BYTE *)dst->cpu + (SIZE_T)dst_sub * nv12_slice_bytes(dst);

			if (w == spitch && w == dpitch && h == src->height && h == dst->height) {
				umd_copy(out, src_slice, nv12_slice_bytes(src));
				return;
			}
			nv12_copy_rows(out + (SIZE_T)y * dpitch + x, dpitch, ysrc, spitch, w, h);
			nv12_copy_rows(out + (SIZE_T)(dst->height + y / 2u) * dpitch + x / 2u * 2u,
				       dpitch, uvsrc, spitch, uw * 2u, uh);
			return;
		}
		ybox = (D3D11_BOX){ x, y, 0, x + w, y + h, 1 };
		uvbox = (D3D11_BOX){ x / 2u, y / 2u, 0, x / 2u + uw, y / 2u + uh, 1 };
		umd_lock(dev);
		ID3D11DeviceContext1_UpdateSubresource1(dev->context_inner, dst->inner, dst_sub, &ybox,
							ysrc, spitch, 0, flags);
		ID3D11DeviceContext1_UpdateSubresource1(dev->context_inner, dst->inner_uv, dst_sub, &uvbox,
							uvsrc, spitch, 0, flags);
		umd_unlock(dev);
		return;
	}
	ybox = (D3D11_BOX){ l, t, 0, r, b, 1 };
	uvbox = (D3D11_BOX){ ul, ut, 0, ul + uw, ut + uh, 1 };
	if (!dst->inner) {
		HRESULT hr;

		umd_lock(dev);
		hr = nv12_make_readback(dev, dst);
		if (SUCCEEDED(hr)) {
			struct umd_nv12_readback *rb = dst->readback;

			ID3D11DeviceContext1_CopySubresourceRegion1(dev->context_inner, rb->y, dst_sub, 0, 0, 0,
								    src->inner, src_sub, &ybox, flags);
			ID3D11DeviceContext1_CopySubresourceRegion1(dev->context_inner, rb->uv, dst_sub, 0, 0, 0,
								    src->inner_uv, src_sub, &uvbox, flags);
			rb->pending[dst_sub] = (D3D11_BOX){ x, y, 0, x + w, y + h, 1 };
		}
		umd_unlock(dev);
		if (FAILED(hr))
			umd_error(dev, hr, "NV12 region readback allocation failed");
		return;
	}
	umd_lock(dev);
	ID3D11DeviceContext1_CopySubresourceRegion1(dev->context_inner, dst->inner, dst_sub, x, y, 0,
						    src->inner, src_sub, box ? &ybox : NULL, flags);
	ID3D11DeviceContext1_CopySubresourceRegion1(dev->context_inner, dst->inner_uv, dst_sub, x / 2u,
						    y / 2u, 0, src->inner_uv, src_sub, box ? &uvbox : NULL,
						    flags);
	umd_unlock(dev);
}

// Select wrappers once per device to keep the ordinary Map and Unmap
// paths, including the fast dynamic-buffer Unmap, free of profiling work.
static void APIENTRY profile_map(D3D10DDI_HDEVICE h, D3D10DDI_HRESOURCE hres, UINT sub, D3D10_DDI_MAP type,
				 UINT flags, D3D10DDI_MAPPED_SUBRESOURCE *mapped)
{
	InterlockedIncrement(&umd_device(h)->stats.maps);
	map(h, hres, sub, type, flags, mapped);
}

static void APIENTRY profile_unmap(D3D10DDI_HDEVICE h, D3D10DDI_HRESOURCE hres, UINT sub)
{
	InterlockedIncrement(&umd_device(h)->stats.unmaps);
	unmap(h, hres, sub);
}

static void fill_maps(D3DWDDM2_0DDI_DEVICEFUNCS *f, PFND3D10DDI_RESOURCEMAP map_fn,
		      PFND3D10DDI_RESOURCEUNMAP unmap_fn)
{
	f->pfnResourceMap = map_fn;
	f->pfnStagingResourceMap = map_fn;
	f->pfnDynamicResourceMapDiscard = map_fn;
	f->pfnDynamicIABufferMapDiscard = map_fn;
	f->pfnDynamicIABufferMapNoOverwrite = map_fn;
	f->pfnDynamicConstantBufferMapDiscard = map_fn;
	f->pfnDynamicConstantBufferMapNoOverwrite = map_fn;
	f->pfnResourceUnmap = unmap_fn;
	f->pfnStagingResourceUnmap = unmap_fn;
	f->pfnDynamicResourceUnmap = unmap_fn;
	f->pfnDynamicIABufferUnmap = unmap_fn;
	f->pfnDynamicConstantBufferUnmap = unmap_fn;
}

void umd11_profile_maps(D3DWDDM2_0DDI_DEVICEFUNCS *f)
{
	fill_maps(f, profile_map, profile_unmap);
}

void umd_fill_resources(D3DWDDM2_0DDI_DEVICEFUNCS *f)
{
	f->pfnCreateResource = create_resource;
	f->pfnOpenResource = open_resource;
	f->pfnDestroyResource = destroy_resource;
	fill_maps(f, map, unmap);
	f->pfnResourceIsStagingBusy = is_staging_busy;
}
