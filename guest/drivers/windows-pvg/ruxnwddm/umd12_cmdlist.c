// SPDX-License-Identifier: MIT
//
// WDDM Direct3D 12 command list creation and recording.

#include "umd12_trace.h"

static UMD12_DEVICE *dev_of(D3D12DDI_HDEVICE h)
{
	return h.pDrvPrivate;
}

static UMD12_COMMAND_LIST *cl_of(D3D12DDI_HCOMMANDLIST h)
{
	return h.pDrvPrivate;
}

D3D12_COMMAND_LIST_TYPE umd12_cl_type(D3D12DDI_COMMAND_LIST_TYPE t,
						 D3D12DDI_COMMAND_QUEUE_FLAGS qf)
{
	if (t == D3D12DDI_COMMAND_LIST_TYPE_BUNDLE)
		return D3D12_COMMAND_LIST_TYPE_BUNDLE;
	if (qf & D3D12DDI_COMMAND_QUEUE_FLAG_3D)
		return D3D12_COMMAND_LIST_TYPE_DIRECT;
	if (qf & D3D12DDI_COMMAND_QUEUE_FLAG_COMPUTE)
		return D3D12_COMMAND_LIST_TYPE_COMPUTE;
	if (qf & D3D12DDI_COMMAND_QUEUE_FLAG_COPY)
		return D3D12_COMMAND_LIST_TYPE_COPY;
	return D3D12_COMMAND_LIST_TYPE_DIRECT;
}

static SIZE_T APIENTRY calc_cl_size12(D3D12DDI_HDEVICE h,
				      const D3D12DDIARG_CREATE_COMMAND_LIST_0001 *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return sizeof(UMD12_COMMAND_LIST);
}

static HRESULT APIENTRY create_cl12(D3D12DDI_HDEVICE h,
				    const D3D12DDIARG_CREATE_COMMAND_LIST_0001 *args)
{
	UMD12_DEVICE *dev = dev_of(h);
	UMD12_COMMAND_LIST *cl;
	UMD12_COMMAND_ALLOCATOR *ca;
	D3D12_COMMAND_LIST_TYPE type;
	HRESULT hr;

	if (!args || !args->hDrvCommandList.pDrvPrivate)
		return umd12_ret("CreateCommandList", E_INVALIDARG);
	cl = args->hDrvCommandList.pDrvPrivate;
	ca = args->hDrvCommandAllocator.pDrvPrivate;
	umd_zero(cl, sizeof(*cl));
	cl->dev = dev;
	cl->runtime = args->hRTCommandList;
	type = umd12_cl_type(args->Type, args->QueueFlags);
	cl->type = type;
	if (!ca || !ca->inner)
		return umd12_ret("CreateCommandList", E_INVALIDARG);
	hr = ID3D12Device_CreateCommandList(dev->inner, args->NodeMask ? args->NodeMask : 0, type,
					    ca->inner, NULL, &IID_ID3D12GraphicsCommandList,
					    (void **)&cl->inner);
	if (FAILED(hr))
		return umd12_error(dev, hr, "umd12 CreateCommandList failed");
	if (dev->core && dev->core->pfnSetCommandListDDITableCb &&
	    dev->adapter && dev->adapter->cl_table.handle)
		dev->core->pfnSetCommandListDDITableCb(args->hRTCommandList, dev->adapter->cl_table);
	return S_OK;
}

void APIENTRY umd12_destroy_cl(D3D12DDI_HDEVICE h, D3D12DDI_HCOMMANDLIST hcl)
{
	UMD12_COMMAND_LIST *cl = cl_of(hcl);

	UNREFERENCED_PARAMETER(h);
	umd12_tr_list_gone(cl);
	if (cl && cl->inner2) {
		ID3D12GraphicsCommandList2_Release(cl->inner2);
		cl->inner2 = NULL;
	}
	if (cl && cl->inner) {
		ID3D12GraphicsCommandList_Release(cl->inner);
		cl->inner = NULL;
	}
}

void umd12_fill_cmdlist_device_funcs(D3D12DDI_DEVICE_FUNCS_CORE_0022 *f)
{
	f->pfnCalcPrivateCommandListSize = calc_cl_size12;
	f->pfnCreateCommandList = create_cl12;
	f->pfnDestroyCommandList = umd12_destroy_cl;
}

static void APIENTRY cl_close12(D3D12DDI_HCOMMANDLIST hcl)
{
	UMD12_COMMAND_LIST *cl = cl_of(hcl);
	HRESULT hr;

	if (!cl || !cl->inner)
		return;
	hr = ID3D12GraphicsCommandList_Close(cl->inner);
	cl->closed = SUCCEEDED(hr);
	if (FAILED(hr) && cl->dev && cl->dev->core && cl->dev->core->pfnSetCommandListErrorCb) {
		umd_log("umd12 cl Close failed", (ULONG)hr);
		cl->dev->core->pfnSetCommandListErrorCb(cl->runtime, hr);
	}
}

static void APIENTRY cl_reset12(D3D12DDI_HCOMMANDLIST hcl,
				const D3D12DDIARG_RESETCOMMANDLIST *args)
{
	UMD12_COMMAND_LIST *cl = cl_of(hcl);
	UMD12_COMMAND_ALLOCATOR *ca;
	HRESULT hr;

	if (!cl)
		return;
	ca = args ? args->hDrvCommandAllocator.pDrvPrivate : NULL;
	hr = cl->inner && ca && ca->inner ? ID3D12GraphicsCommandList_Reset(cl->inner, ca->inner, NULL)
					   : E_INVALIDARG;
	if (FAILED(hr)) {
		if (cl->dev && cl->dev->core && cl->dev->core->pfnSetCommandListErrorCb)
			cl->dev->core->pfnSetCommandListErrorCb(cl->runtime, hr);
		return;
	}
	cl->has_present = FALSE;
	cl->closed = FALSE;
	cl->write_token_count = 0;
	cl->release_token_count = 0;
	if (umd12_views_on)
		umd12_tr_reset(cl);
	if (cl->dev && cl->dev->core && cl->dev->core->pfnSetCommandListDDITableCb &&
	    cl->dev->adapter && cl->dev->adapter->cl_table.handle)
		cl->dev->core->pfnSetCommandListDDITableCb(cl->runtime, cl->dev->adapter->cl_table);
}

static void APIENTRY cl_draw12(D3D12DDI_HCOMMANDLIST hcl, UINT vtx_count, UINT inst_count,
			       UINT start_vtx, UINT start_inst)
{
	umd12_count(UMD12_ST_DRAW, 1);
	if (umd12_views_on)
		umd12_tr_draw(cl_of(hcl), FALSE, vtx_count, inst_count, start_vtx, 0, start_inst);
	ID3D12GraphicsCommandList_DrawInstanced(cl_of(hcl)->inner, vtx_count, inst_count,
						start_vtx, start_inst);
}

static void APIENTRY cl_draw_indexed12(D3D12DDI_HCOMMANDLIST hcl, UINT idx_count, UINT inst_count,
				       UINT start_idx, INT base_vtx, UINT start_inst)
{
	umd12_count(UMD12_ST_DRAW_INDEXED, 1);
	if (umd12_views_on)
		umd12_tr_draw(cl_of(hcl), TRUE, idx_count, inst_count, start_idx, base_vtx, start_inst);
	ID3D12GraphicsCommandList_DrawIndexedInstanced(cl_of(hcl)->inner, idx_count, inst_count,
						       start_idx, base_vtx, start_inst);
}

static void APIENTRY cl_dispatch12(D3D12DDI_HCOMMANDLIST hcl, UINT x, UINT y, UINT z)
{
	umd12_count(UMD12_ST_DISPATCH, 1);
	if (umd12_views_on)
		umd12_tr_dispatch(cl_of(hcl), x, y, z);
	ID3D12GraphicsCommandList_Dispatch(cl_of(hcl)->inner, x, y, z);
}

static void APIENTRY cl_clear_uav_uint12(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_GPU_DESCRIPTOR_HANDLE gpu,
					 D3D12DDI_CPU_DESCRIPTOR_HANDLE cpu, D3D12DDI_HRESOURCE hres,
					 const UINT vals[4], UINT num_rects, const D3D12DDI_RECT *rects)
{
	UMD12_RESOURCE *r = hres.pDrvPrivate;
	D3D12_GPU_DESCRIPTOR_HANDLE hgpu = { gpu.ptr };
	D3D12_CPU_DESCRIPTOR_HANDLE hcpu = { cpu.ptr };

	umd12_count(UMD12_ST_CLEAR_UAV, 1);
	ID3D12GraphicsCommandList_ClearUnorderedAccessViewUint(
		cl_of(hcl)->inner, hgpu, hcpu, r ? r->inner : NULL, vals, num_rects, rects);
}

static void APIENTRY cl_clear_uav_float12(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_GPU_DESCRIPTOR_HANDLE gpu,
					  D3D12DDI_CPU_DESCRIPTOR_HANDLE cpu, D3D12DDI_HRESOURCE hres,
					  const FLOAT vals[4], UINT num_rects, const D3D12DDI_RECT *rects)
{
	UMD12_RESOURCE *r = hres.pDrvPrivate;
	D3D12_GPU_DESCRIPTOR_HANDLE hgpu = { gpu.ptr };
	D3D12_CPU_DESCRIPTOR_HANDLE hcpu = { cpu.ptr };

	umd12_count(UMD12_ST_CLEAR_UAV, 1);
	ID3D12GraphicsCommandList_ClearUnorderedAccessViewFloat(
		cl_of(hcl)->inner, hgpu, hcpu, r ? r->inner : NULL, vals, num_rects, rects);
}

static void APIENTRY cl_clear_rtv12(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_CPU_DESCRIPTOR_HANDLE cpu,
				    const FLOAT color[4], UINT num_rects, const D3D12DDI_RECT *rects)
{
	D3D12_CPU_DESCRIPTOR_HANDLE hcpu = { cpu.ptr };

	umd12_count(UMD12_ST_CLEAR_RTV, 1);
	umd12_cl_note_rtv(cl_of(hcl), (SIZE_T)cpu.ptr);
	if (umd12_views_on)
		umd12_tr_clear_rtv(cl_of(hcl), (SIZE_T)cpu.ptr, color, num_rects);
	umd12_first(UMD12_ST_CLEAR_RTV, "ClearRenderTargetView rects", num_rects, 0);
	ID3D12GraphicsCommandList_ClearRenderTargetView(cl_of(hcl)->inner, hcpu, color,
							num_rects, rects);
}

static void APIENTRY cl_clear_dsv12(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_CPU_DESCRIPTOR_HANDLE cpu,
				    UINT flags, FLOAT depth, UINT8 stencil, UINT num_rects,
				    const D3D12DDI_RECT *rects)
{
	D3D12_CPU_DESCRIPTOR_HANDLE hcpu = { cpu.ptr };

	umd12_count(UMD12_ST_CLEAR_DSV, 1);
	if (umd12_views_on)
		umd12_tr_clear_dsv(cl_of(hcl), (SIZE_T)cpu.ptr, flags, depth, stencil, num_rects);
	umd12_first(UMD12_ST_CLEAR_DSV, "ClearDepthStencilView flags, rects", flags, num_rects);
	ID3D12GraphicsCommandList_ClearDepthStencilView(cl_of(hcl)->inner, hcpu,
							(D3D12_CLEAR_FLAGS)flags, depth, stencil,
							num_rects, rects);
}

static void APIENTRY cl_discard12(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HRESOURCE hres,
				  const D3D12DDIARG_DISCARD_RESOURCE_0003 *args)
{
	UMD12_RESOURCE *r = hres.pDrvPrivate;
	D3D12_DISCARD_REGION reg;

	if (!r || !r->inner)
		return;
	if (r->surface_token)
		umd12_cl_note_write(cl_of(hcl), r->surface_token);
	if (!args) {
		ID3D12GraphicsCommandList_DiscardResource(cl_of(hcl)->inner, r->inner, NULL);
		return;
	}
	reg.NumRects = args->NumRects;
	reg.pRects = args->pRects;
	reg.FirstSubresource = args->FirstSubresource;
	reg.NumSubresources = args->NumSubresources;
	ID3D12GraphicsCommandList_DiscardResource(cl_of(hcl)->inner, r->inner, &reg);
}

static void fill_copy_loc(const D3D12DDIARG_BUFFER_PLACEMENT *bp, D3D12DDIARG_PLACED_RESOURCE pr,
			  D3D12_TEXTURE_COPY_LOCATION *loc)
{
	UMD12_RESOURCE *r = bp ? bp->BaseAddress.UMD.hResource.pDrvPrivate : NULL;

	*loc = (D3D12_TEXTURE_COPY_LOCATION){ 0 };
	loc->pResource = r ? r->inner : NULL;
	if (pr.Layout == D3D12DDI_RL_SELECT_SUBRESOURCE) {
		// d3d12umddi.h: for D3D12DDI_RL_SELECT_SUBRESOURCE the placement's
		// Offset is the subresource (pLayout is not used). Reading
		// pLayout copied subresource 0 for every one (r132's layered
		// readback: every slice of a 2D array read as slice 0).
		loc->Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
		loc->SubresourceIndex = bp ? (UINT)bp->BaseAddress.UMD.Offset : 0;
	} else if (pr.Layout == D3D12DDI_RL_PLACED_PHYSICAL_SUBRESOURCE_PITCHED && pr.pLayout) {
		const D3D12DDIARG_PHYSICAL_SUBRESOURCE_PITCHED_LAYOUT *l = pr.pLayout;

		// d3d12core.dll passes block-aligned texel dimensions in PhysicalWidth/Height
		// (e.g. 4x4 for a 4x4 BC1 texture), matching D3D12_SUBRESOURCE_FOOTPRINT.
		loc->Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
		loc->PlacedFootprint.Offset = bp ? bp->BaseAddress.UMD.Offset : 0;
		loc->PlacedFootprint.Footprint.Format = l->Format;
		loc->PlacedFootprint.Footprint.Width = l->PhysicalWidth;
		loc->PlacedFootprint.Footprint.Height = l->PhysicalHeight;
		loc->PlacedFootprint.Footprint.Depth = l->PhysicalDepth;
		loc->PlacedFootprint.Footprint.RowPitch = l->Pitch;
	} else if (pr.Layout == D3D12DDI_RL_PLACED_VIRTUAL_SUBRESOURCE_PITCHED && pr.pLayout) {
		const D3D12DDIARG_VIRTUAL_SUBRESOURCE_PITCHED_LAYOUT *l = pr.pLayout;

		loc->Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
		loc->PlacedFootprint.Offset = bp ? bp->BaseAddress.UMD.Offset : 0;
		loc->PlacedFootprint.Footprint.Format = l->Format;
		loc->PlacedFootprint.Footprint.Width = l->VirtualWidth;
		loc->PlacedFootprint.Footprint.Height = l->VirtualHeight;
		loc->PlacedFootprint.Footprint.Depth = l->VirtualDepth;
		loc->PlacedFootprint.Footprint.RowPitch = l->Pitch;
	}
}

// A pair of buffer footprints has no texture for DXMT to copy. Keep the
// DDI's slice pitch, which D3D12_TEXTURE_COPY_LOCATION does not carry.
struct footprint_rows {
	UINT64 start;
	UINT pitch, slice;
};

static BOOL footprint_rows(const D3D12DDIARG_BUFFER_PLACEMENT *bp, D3D12DDIARG_PLACED_RESOURCE pr,
			   const D3D12_PLACED_SUBRESOURCE_FOOTPRINT *placed, UINT x, UINT y, UINT z,
			   UINT w, UINT h, UINT d, UINT bytes, struct footprint_rows *out)
{
	const D3D12_SUBRESOURCE_FOOTPRINT *f = &placed->Footprint;
	UMD12_RESOURCE *r = bp->BaseAddress.UMD.hResource.pDrvPrivate;
	UINT64 end;

	if (r->desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER ||
	    x >= f->Width || w > f->Width - x || y >= f->Height || h > f->Height - y ||
	    z >= f->Depth || d > f->Depth - z || (UINT64)f->Width * bytes > f->RowPitch)
		return FALSE;
	out->pitch = f->RowPitch;
	if (pr.Layout == D3D12DDI_RL_PLACED_PHYSICAL_SUBRESOURCE_PITCHED)
		out->slice = ((const D3D12DDIARG_PHYSICAL_SUBRESOURCE_PITCHED_LAYOUT *)pr.pLayout)->SlicePitch;
	else
		out->slice = ((const D3D12DDIARG_VIRTUAL_SUBRESOURCE_PITCHED_LAYOUT *)pr.pLayout)->SlicePitch;
	// Each row fits its pitch and each addressed slice fits its stride.
	// This bounds end by a product of two 32-bit values even for large boxes.
	if (z + d > 1 && (UINT64)f->Height * out->pitch > out->slice)
		return FALSE;
	end = (UINT64)(z + d - 1) * out->slice + (UINT64)(y + h - 1) * out->pitch + (UINT64)(x + w) * bytes;
	if (placed->Offset > 0xffffffffu || end > 0xffffffffu - placed->Offset ||
	    placed->Offset + end > r->desc.Width)
		return FALSE;
	out->start = placed->Offset + (UINT64)z * out->slice + (UINT64)y * out->pitch + (UINT64)x * bytes;
	return TRUE;
}

static BOOL copy_footprints(UMD12_COMMAND_LIST *cl, const D3D12DDIARG_BUFFER_PLACEMENT *dst_bp,
			    D3D12DDIARG_PLACED_RESOURCE dst_pr, const D3D12_TEXTURE_COPY_LOCATION *dst,
			    UINT x, UINT y, UINT z, const D3D12DDIARG_BUFFER_PLACEMENT *src_bp,
			    D3D12DDIARG_PLACED_RESOURCE src_pr, const D3D12_TEXTURE_COPY_LOCATION *src,
			    const D3D12_BOX *box)
{
	static volatile LONG logged;
	const D3D12_SUBRESOURCE_FOOTPRINT *f = &src->PlacedFootprint.Footprint;
	D3D12_BOX full = { 0, 0, 0, f->Width, f->Height, f->Depth };
	struct footprint_rows s, t;
	UINT w, h, d, bytes, block, rows, slices, i, j;
	UINT64 length;

	if (!box)
		box = &full;
	if (box->left >= box->right || box->top >= box->bottom || box->front >= box->back)
		return TRUE; // An empty box copies nothing.
	// Equal, single-plane colour formats with a known whole-word size.
	if (src->pResource == dst->pResource || f->Format != dst->PlacedFootprint.Footprint.Format ||
	    !((f->Format >= DXGI_FORMAT_R32G32B32A32_TYPELESS && f->Format <= DXGI_FORMAT_R32G32_SINT) ||
	      (f->Format >= DXGI_FORMAT_R10G10B10A2_TYPELESS && f->Format <= DXGI_FORMAT_R32_SINT &&
	       f->Format != DXGI_FORMAT_D32_FLOAT) ||
	      (f->Format >= DXGI_FORMAT_B8G8R8A8_UNORM && f->Format <= DXGI_FORMAT_B8G8R8X8_UNORM_SRGB)))
		return FALSE;
	bytes = umd12_element_bytes(f->Format, &block);
	w = box->right - box->left;
	h = box->bottom - box->top;
	d = box->back - box->front;
	if (!footprint_rows(src_bp, src_pr, &src->PlacedFootprint, box->left, box->top, box->front, w, h, d, bytes, &s) ||
	    !footprint_rows(dst_bp, dst_pr, &dst->PlacedFootprint, x, y, z, w, h, d, bytes, &t))
		return FALSE;
	// Join only contiguous runs on both sides. Padding belongs to the caller.
	rows = h;
	slices = d;
	length = (UINT64)w * bytes;
	if (length == s.pitch && length == t.pitch) {
		length *= h;
		rows = 1;
		if (length == s.slice && length == t.slice) {
			length *= d;
			slices = 1;
		}
	}
	for (i = 0; i < slices; i++)
		for (j = 0; j < rows; j++)
			ID3D12GraphicsCommandList_CopyBufferRegion(cl->inner,
				dst->pResource, t.start + (UINT64)i * t.slice + (UINT64)j * t.pitch,
				src->pResource, s.start + (UINT64)i * s.slice + (UINT64)j * s.pitch, length);
	if (!logged && umd_log_on() && !InterlockedExchange(&logged, 1))
		umd_logf("umd12 first CopyTextureRegion footprint rows, copies: %u %u", (ULONG64)h * d, (ULONG64)rows * slices);
	return TRUE;
}

static void APIENTRY cl_copy_tex12(D3D12DDI_HCOMMANDLIST hcl,
				   const D3D12DDIARG_BUFFER_PLACEMENT *dst_bp,
				   D3D12DDIARG_PLACED_RESOURCE dst_pr,
				   UINT dst_x, UINT dst_y, UINT dst_z,
				   const D3D12DDIARG_BUFFER_PLACEMENT *src_bp,
				   D3D12DDIARG_PLACED_RESOURCE src_pr,
				   const D3D12DDI_BOX *src_box)
{
	D3D12_TEXTURE_COPY_LOCATION dloc, sloc;
	D3D12_BOX box;

	umd12_count(UMD12_ST_COPY_TEXTURE, 1);
	fill_copy_loc(dst_bp, dst_pr, &dloc);
	fill_copy_loc(src_bp, src_pr, &sloc);
	umd12_first(UMD12_ST_COPY_TEXTURE, "CopyTextureRegion dst layout/type, src layout/type",
		    ((ULONG64)dst_pr.Layout << 32) | dloc.Type, ((ULONG64)src_pr.Layout << 32) | sloc.Type);
	if (src_box) {
		box.left = (UINT)src_box->Left;
		box.top = (UINT)src_box->Top;
		box.front = (UINT)src_box->Front;
		box.right = (UINT)src_box->Right;
		box.bottom = (UINT)src_box->Bottom;
		box.back = (UINT)src_box->Back;
	}
	if (umd12_views_on)
		umd12_tr_copy_texture(cl_of(hcl), &dloc, &sloc, dst_bp ? dst_bp->BaseAddress.UMD.hResource.pDrvPrivate : NULL,
				      src_bp ? src_bp->BaseAddress.UMD.hResource.pDrvPrivate : NULL, dst_x, dst_y, dst_z,
				      src_box ? &box : NULL);
	if (!dloc.pResource || !sloc.pResource)
		return;
	if (dst_bp) {
		UMD12_RESOURCE *dr = dst_bp->BaseAddress.UMD.hResource.pDrvPrivate;

		if (dr && dr->surface_token)
			umd12_cl_note_write(cl_of(hcl), dr->surface_token);
	}
	// DXMT's CopyTextureRegion aborts on two placed footprints.
	if (dloc.Type == D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT &&
	    sloc.Type == D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT) {
		if (!copy_footprints(cl_of(hcl), dst_bp, dst_pr, &dloc, dst_x, dst_y, dst_z,
				     src_bp, src_pr, &sloc, src_box ? &box : NULL))
			umd_logf("umd12 CopyTextureRegion: buffer footprint to buffer footprint left out");
		return;
	}
	ID3D12GraphicsCommandList_CopyTextureRegion(cl_of(hcl)->inner, &dloc, dst_x, dst_y, dst_z,
						    &sloc, src_box ? &box : NULL);
}

static void APIENTRY cl_res_copy12(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HRESOURCE hdst,
				   D3D12DDI_HRESOURCE hsrc)
{
	UMD12_RESOURCE *dst = hdst.pDrvPrivate;
	UMD12_RESOURCE *src = hsrc.pDrvPrivate;

	umd12_count(UMD12_ST_COPY_RESOURCE, 1);
	if (umd12_views_on)
		umd12_tr_copy_resource(cl_of(hcl), "CopyResource", dst, 0, src, 0, 0);
	if (dst && dst->inner && src && src->inner) {
		if (dst->surface_token)
			umd12_cl_note_write(cl_of(hcl), dst->surface_token);
		ID3D12GraphicsCommandList_CopyResource(cl_of(hcl)->inner, dst->inner, src->inner);
	}
}

static void APIENTRY cl_copy_buf12(D3D12DDI_HCOMMANDLIST hcl, D3D12DDIARG_BUFFER_PLACEMENT dst,
				   D3D12DDIARG_BUFFER_PLACEMENT src, UINT64 bytes)
{
	UMD12_RESOURCE *dr = dst.BaseAddress.UMD.hResource.pDrvPrivate;
	UMD12_RESOURCE *sr = src.BaseAddress.UMD.hResource.pDrvPrivate;

	umd12_count(UMD12_ST_COPY_BUFFER, 1);
	if (umd12_views_on)
		umd12_tr_copy_buffer(cl_of(hcl), dr, dst.BaseAddress.UMD.Offset, sr, src.BaseAddress.UMD.Offset, bytes);
	if (dr && dr->inner && sr && sr->inner)
		ID3D12GraphicsCommandList_CopyBufferRegion(
			cl_of(hcl)->inner, dr->inner, dst.BaseAddress.UMD.Offset,
			sr->inner, src.BaseAddress.UMD.Offset, bytes);
}

// The texture's inner resource has committed backing. Let the usual
// texture copy path handle the linear buffer footprints.
// Check the entire region before recording any part of it.
static BOOL copy_texture_tiles(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HRESOURCE hres,
			       const D3D12DDI_TILED_RESOURCE_COORDINATE *start,
			       const D3D12DDI_TILE_REGION_SIZE *size, D3D12DDI_HRESOURCE hbuf,
			       UINT64 offset, D3D12DDI_TILE_COPY_FLAGS flags)
{
	UMD12_RESOURCE *r = hres.pDrvPrivate, *buf = hbuf.pDrvPrivate;
	const D3D12_RESOURCE_DESC *d = &r->desc;
	D3D12DDIARG_PHYSICAL_SUBRESOURCE_PITCHED_LAYOUT layout;
	D3D12DDIARG_PLACED_RESOURCE footprint = { D3D12DDI_RL_PLACED_PHYSICAL_SUBRESOURCE_PITCHED, &layout };
	D3D12DDIARG_PLACED_RESOURCE sub = { D3D12DDI_RL_SELECT_SUBRESOURCE, NULL };
	D3D12DDIARG_BUFFER_PLACEMENT tiled, linear;
	UINT mip, w, h, tw, th, cols, rows, copies, i, x, y;
	UINT direction = flags & ~D3D12DDI_TILE_COPY_FLAG_NO_HAZARD;

	if (direction != D3D12DDI_TILE_COPY_FLAG_LINEAR_BUFFER_TO_SWIZZLED_TILED_RESOURCE &&
	    direction != D3D12DDI_TILE_COPY_FLAG_SWIZZLED_TILED_RESOURCE_TO_LINEAR_BUFFER)
		return FALSE;
	if (!buf->inner || !size->NumTiles || offset % D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT ||
	    offset > buf->desc.Width || size->NumTiles > (buf->desc.Width - offset) / D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES)
		return FALSE;
	if (!r->inner || d->Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || d->SampleDesc.Count != 1 ||
	    !d->MipLevels || d->MipLevels > D3D12_REQ_MIP_LEVELS ||
	    start->Subresource >= (UINT)d->MipLevels * d->DepthOrArraySize ||
	    d->Width > D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION || d->Height > D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION)
		return FALSE;
	mip = start->Subresource % d->MipLevels;
	w = (UINT)d->Width >> mip;
	h = d->Height >> mip;
	if (!umd12_tile_footprint(d->Format, w, h, &layout))
		return FALSE;
	tw = layout.PhysicalWidth;
	th = layout.PhysicalHeight;
	cols = (w + tw - 1) / tw;
	rows = (h + th - 1) / th;
	if (start->X >= cols || start->Y >= rows || start->Z)
		return FALSE;
	// Both traversal modes stay in one subresource here.
	if (size->UseBox) {
		if (size->Depth != 1 || size->Width > cols - start->X || size->Height > rows - start->Y ||
		    size->NumTiles != size->Width * size->Height)
			return FALSE;
	} else if (size->NumTiles > (rows - start->Y) * cols - start->X) {
		return FALSE;
	}
	// In a single column the next tile starts exactly one tile-height
	// farther down in both layouts. Keep the original th for start->Y.
	copies = size->NumTiles;
	if ((size->UseBox ? size->Width : cols) == 1) {
		layout.PhysicalHeight *= copies;
		layout.SlicePitch *= copies;
		copies = 1;
	}
	tiled.BaseAddress.UMD.hResource = hres;
	tiled.BaseAddress.UMD.Offset = start->Subresource;
	linear.BaseAddress.UMD.hResource = hbuf;
	x = start->X;
	y = start->Y;
	for (i = 0; i < copies; i++) {
		UINT left = x * tw, top = y * th;
		// At an edge only the copy box shrinks. Keep the full row pitch.
		UINT width = min(tw, w - left), height = min(layout.PhysicalHeight, h - top);
		D3D12DDI_BOX box = { 0, 0, 0, (LONG)width, (LONG)height, 1 };

		linear.BaseAddress.UMD.Offset = offset + (UINT64)i * D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES;
		if (direction == D3D12DDI_TILE_COPY_FLAG_LINEAR_BUFFER_TO_SWIZZLED_TILED_RESOURCE) {
			cl_copy_tex12(hcl, &tiled, sub, left, top, 0, &linear, footprint, &box);
		} else {
			box.Left = (LONG)left;
			box.Top = (LONG)top;
			box.Right += box.Left;
			box.Bottom += box.Top;
			cl_copy_tex12(hcl, &linear, footprint, 0, 0, 0, &tiled, sub, &box);
		}
		if (++x == (size->UseBox ? start->X + size->Width : cols)) {
			x = size->UseBox ? start->X : 0;
			y++;
		}
	}
	return TRUE;
}

// Reserved buffers have committed backing (umd12_tiled.c), so a run of
// buffer tiles is a single byte range.
static void APIENTRY cl_copy_tiles12(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HRESOURCE hres,
				     const D3D12DDI_TILED_RESOURCE_COORDINATE *start,
				     const D3D12DDI_TILE_REGION_SIZE *size, D3D12DDI_HRESOURCE hbuf,
				     UINT64 offset, D3D12DDI_TILE_COPY_FLAGS flags)
{
	static volatile LONG texture_logged;
	UMD12_RESOURCE *r = hres.pDrvPrivate;
	UMD12_RESOURCE *buf = hbuf.pDrvPrivate;
	D3D12DDIARG_BUFFER_PLACEMENT tiled, linear;
	UINT64 first, bytes;

	if (!r || !buf || !start || !size || buf->desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER)
		return;
	if (r->desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER) {
		umd12_first(UMD12_ST_TEXTURE_TILES, "CopyTiles format, flags", r->desc.Format, flags);
		umd12_count(UMD12_ST_TEXTURE_TILES, 1);
		if (!copy_texture_tiles(hcl, hres, start, size, hbuf, offset, flags) &&
		    !InterlockedExchange(&texture_logged, 1))
			umd_logf("umd12 CopyTiles for textures left out");
		return;
	}
	umd12_first(UMD12_ST_BUFFER_TILES, "CopyTiles start, flags", start->X, flags);
	umd12_count(UMD12_ST_BUFFER_TILES, 1);
	first = (UINT64)start->X * D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES;
	bytes = (UINT64)(size->UseBox ? size->Width : size->NumTiles) * D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES;
	if (!bytes || first >= r->desc.Width || offset >= buf->desc.Width)
		return;
	// A committed buffer may end partway through its last tile.
	if (bytes > r->desc.Width - first) {
		if (bytes - (r->desc.Width - first) >= D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES)
			return;
		bytes = r->desc.Width - first;
	}
	if (bytes > buf->desc.Width - offset)
		return;
	tiled.BaseAddress.UMD.hResource = hres;
	tiled.BaseAddress.UMD.Offset = first;
	linear.BaseAddress.UMD.hResource = hbuf;
	linear.BaseAddress.UMD.Offset = offset;
	switch (flags & ~D3D12DDI_TILE_COPY_FLAG_NO_HAZARD) {
	case D3D12DDI_TILE_COPY_FLAG_LINEAR_BUFFER_TO_SWIZZLED_TILED_RESOURCE:
		cl_copy_buf12(hcl, tiled, linear, bytes);
		break;
	case D3D12DDI_TILE_COPY_FLAG_SWIZZLED_TILED_RESOURCE_TO_LINEAR_BUFFER:
		cl_copy_buf12(hcl, linear, tiled, bytes);
		break;
	}
}

static void APIENTRY cl_resolve12(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HRESOURCE hdst, UINT dst_sub,
				  D3D12DDI_HRESOURCE hsrc, UINT src_sub, DXGI_FORMAT fmt)
{
	UMD12_RESOURCE *dst = hdst.pDrvPrivate;
	UMD12_RESOURCE *src = hsrc.pDrvPrivate;

	umd12_count(UMD12_ST_RESOLVE, 1);
	if (umd12_views_on)
		umd12_tr_copy_resource(cl_of(hcl), "ResolveSubresource", dst, dst_sub, src, src_sub, fmt);
	if (dst && dst->inner && src && src->inner) {
		if (dst->surface_token)
			umd12_cl_note_write(cl_of(hcl), dst->surface_token);
		ID3D12GraphicsCommandList_ResolveSubresource(
			cl_of(hcl)->inner, dst->inner, dst_sub, src->inner, src_sub, fmt);
	}
}

static volatile LONG bundle_logged;

static void APIENTRY cl_exec_bundle12(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HCOMMANDLIST hbundle)
{
	UNREFERENCED_PARAMETER(hbundle);
	if (umd12_views_on)
		umd12_tr_note(cl_of(hcl), "ExecuteBundle: left out (bundles are not carried out yet)");
	// DXMT's ExecuteBundle aborts the process (IMPLEMENT_ME); a bundle's
	// commands are left out instead, logged once.
	if (!InterlockedExchange(&bundle_logged, 1))
		umd_logf("umd12 ExecuteBundle: bundles are not carried out yet");
}

static void APIENTRY cl_exec_indirect12(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HCOMMANDSIGNATURE hcs,
					UINT max_cnt, D3D12DDIARG_BUFFER_PLACEMENT arg_bp,
					D3D12DDIARG_BUFFER_PLACEMENT cnt_bp)
{
	UMD12_COMMAND_SIGNATURE *cs = hcs.pDrvPrivate;
	UMD12_RESOURCE *ar = arg_bp.BaseAddress.UMD.hResource.pDrvPrivate;
	UMD12_RESOURCE *cr = cnt_bp.BaseAddress.UMD.hResource.pDrvPrivate;

	umd12_count(UMD12_ST_INDIRECT, 1);
	if (umd12_views_on)
		umd12_tr_indirect(cl_of(hcl), max_cnt);
	if (!cs || !cs->inner || !ar || !ar->inner)
		return;
	ID3D12GraphicsCommandList_ExecuteIndirect(
		cl_of(hcl)->inner, cs->inner, max_cnt, ar->inner, arg_bp.BaseAddress.UMD.Offset,
		cr ? cr->inner : NULL, cnt_bp.BaseAddress.UMD.Offset);
}

static BOOL fill_barrier(D3D12_RESOURCE_BARRIER *d, const D3D12DDIARG_RESOURCE_BARRIER_0022 *s)
{
	*d = (D3D12_RESOURCE_BARRIER){ 0 };
	d->Flags = (D3D12_RESOURCE_BARRIER_FLAGS)(s->Flags & 0x3);
	if (s->Type == D3D12DDI_RESOURCE_BARRIER_TYPE_TRANSITION) {
		UMD12_RESOURCE *r = s->Transition.hResource.pDrvPrivate;

		if (!r || !r->inner)
			return FALSE;
		d->Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
		d->Transition.pResource = r->inner;
		d->Transition.Subresource = s->Transition.Subresource;
		d->Transition.StateBefore = umd12_res_states(s->Transition.StateBefore);
		d->Transition.StateAfter = umd12_res_states(s->Transition.StateAfter);
	} else if (s->Type == D3D12DDI_RESOURCE_BARRIER_TYPE_UAV) {
		UMD12_RESOURCE *r = s->UAV.hResource.pDrvPrivate;

		d->Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
		d->UAV.pResource = r ? r->inner : NULL;
	} else {
		return FALSE;
	}
	return TRUE;
}

static void APIENTRY cl_barrier12(D3D12DDI_HCOMMANDLIST hcl, UINT count,
				  const D3D12DDIARG_RESOURCE_BARRIER_0022 *barriers)
{
	D3D12_RESOURCE_BARRIER batch[16];
	UINT i, pending = 0, dropped = 0;

	if (!count || !barriers)
		return;
	if (umd12_views_on)
		umd12_tr_barriers(cl_of(hcl), count, barriers);
	// ResourceBarrier consumes its array in order before returning.
	// Flush full batches in place so even a long list needs no allocation.
	for (i = 0; i < count; i++) {
		const D3D12DDIARG_RESOURCE_BARRIER_0022 *s = &barriers[i];

		if (!fill_barrier(&batch[pending], s)) {
			if (!dropped)
				umd12_first(UMD12_ST_BARRIERS_DROPPED, "barrier type, flags", s->Type, s->Flags);
			dropped++;
			continue;
		}
		if (s->Type == D3D12DDI_RESOURCE_BARRIER_TYPE_TRANSITION)
			umd12_cl_note_transition(cl_of(hcl), s->Transition.hResource.pDrvPrivate,
						 batch[pending].Transition.StateBefore,
						 batch[pending].Transition.StateAfter);
		if (++pending == ARRAYSIZE(batch)) {
			ID3D12GraphicsCommandList_ResourceBarrier(cl_of(hcl)->inner, pending, batch);
			pending = 0;
		}
	}
	if (pending)
		ID3D12GraphicsCommandList_ResourceBarrier(cl_of(hcl)->inner, pending, batch);
	umd12_count(UMD12_ST_BARRIERS, count);
	if (dropped)
		umd12_count(UMD12_ST_BARRIERS_DROPPED, dropped);
}

static void APIENTRY cl_set_predication12(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HRESOURCE hres,
					  UINT64 offset, D3D12DDI_PREDICATION_OP op)
{
	UMD12_RESOURCE *r = hres.pDrvPrivate;

	UNREFERENCED_PARAMETER(hcl);
	UNREFERENCED_PARAMETER(offset);
	UNREFERENCED_PARAMETER(op);
	// DXMT's SetPredication hits IMPLEMENT_ME even when clearing with NULL on Reset/ClearState.
	if (r && r->inner)
		umd_log("umd12 cl SetPredication ignored", (ULONG64)op);
	if (r && r->inner && umd12_views_on)
		umd12_tr_note(cl_of(hcl), "SetPredication: ignored (predicated work runs)");
}

static void APIENTRY cl_ia_topology12(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_PRIMITIVE_TOPOLOGY topo)
{
	if (umd12_views_on)
		umd12_tr_topology(cl_of(hcl), (UINT)topo);
	ID3D12GraphicsCommandList_IASetPrimitiveTopology(cl_of(hcl)->inner,
							 (D3D12_PRIMITIVE_TOPOLOGY)topo);
}

static void APIENTRY cl_rs_viewports12(D3D12DDI_HCOMMANDLIST hcl, UINT count,
				       const D3D12DDI_VIEWPORT *vps)
{
	_Static_assert(sizeof(D3D12DDI_VIEWPORT) == sizeof(D3D12_VIEWPORT), "viewport size");
	if (umd12_views_on)
		umd12_tr_viewports(cl_of(hcl), count, (const D3D12_VIEWPORT *)vps);
	ID3D12GraphicsCommandList_RSSetViewports(cl_of(hcl)->inner, count,
						 (const D3D12_VIEWPORT *)vps);
}

static void APIENTRY cl_rs_scissors12(D3D12DDI_HCOMMANDLIST hcl, UINT count,
				      const D3D12DDI_RECT *rects)
{
	if (umd12_views_on)
		umd12_tr_scissors(cl_of(hcl), count, (const D3D12_RECT *)rects);
	ID3D12GraphicsCommandList_RSSetScissorRects(cl_of(hcl)->inner, count, rects);
}

static void APIENTRY cl_om_blend12(D3D12DDI_HCOMMANDLIST hcl, const FLOAT factor[4])
{
	ID3D12GraphicsCommandList_OMSetBlendFactor(cl_of(hcl)->inner, factor);
}

static void APIENTRY cl_om_stencil12(D3D12DDI_HCOMMANDLIST hcl, UINT ref)
{
	ID3D12GraphicsCommandList_OMSetStencilRef(cl_of(hcl)->inner, ref);
}

static void APIENTRY cl_set_pso12(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HPIPELINESTATE hpso)
{
	UMD12_PIPELINE_STATE *pso = hpso.pDrvPrivate;

	umd12_count(UMD12_ST_PSO_SETS, 1);
	if (umd12_views_on)
		umd12_tr_pso_set(cl_of(hcl), pso);
	if (pso && pso->inner)
		ID3D12GraphicsCommandList_SetPipelineState(cl_of(hcl)->inner, pso->inner);
}

static void APIENTRY cl_set_descheaps12(D3D12DDI_HCOMMANDLIST hcl, UINT count,
					D3D12DDI_HDESCRIPTORHEAP *heaps)
{
	ID3D12DescriptorHeap *inner[4];
	UINT i, n = count > 4 ? 4 : count;

	umd12_count(UMD12_ST_SET_HEAPS, 1);
	if (umd12_views_on)
		umd12_tr_heaps(cl_of(hcl), count, heaps);
	for (i = 0; i < n; i++) {
		UMD12_DESCRIPTOR_HEAP *dh = heaps[i].pDrvPrivate;

		inner[i] = dh ? dh->inner : NULL;
	}
	ID3D12GraphicsCommandList_SetDescriptorHeaps(cl_of(hcl)->inner, n, inner);
}

static void APIENTRY cl_set_cs_rs12(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HROOTSIGNATURE hrs)
{
	UMD12_ROOT_SIGNATURE *rs = hrs.pDrvPrivate;

	if (umd12_views_on)
		umd12_tr_root_sig(cl_of(hcl), TRUE, rs);
	if (rs && rs->inner)
		ID3D12GraphicsCommandList_SetComputeRootSignature(cl_of(hcl)->inner, rs->inner);
}

static void APIENTRY cl_set_gfx_rs12(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HROOTSIGNATURE hrs)
{
	UMD12_ROOT_SIGNATURE *rs = hrs.pDrvPrivate;

	if (umd12_views_on)
		umd12_tr_root_sig(cl_of(hcl), FALSE, rs);
	if (rs && rs->inner)
		ID3D12GraphicsCommandList_SetGraphicsRootSignature(cl_of(hcl)->inner, rs->inner);
}

static void APIENTRY cl_set_cs_table12(D3D12DDI_HCOMMANDLIST hcl, UINT idx,
				       D3D12DDI_GPU_DESCRIPTOR_HANDLE gpu)
{
	D3D12_GPU_DESCRIPTOR_HANDLE hgpu = { gpu.ptr };

	umd12_count(UMD12_ST_TABLES, 1);
	if (umd12_views_on)
		umd12_tr_table(cl_of(hcl), TRUE, idx, gpu.ptr);
	ID3D12GraphicsCommandList_SetComputeRootDescriptorTable(cl_of(hcl)->inner, idx, hgpu);
}

static void APIENTRY cl_set_gfx_table12(D3D12DDI_HCOMMANDLIST hcl, UINT idx,
					D3D12DDI_GPU_DESCRIPTOR_HANDLE gpu)
{
	D3D12_GPU_DESCRIPTOR_HANDLE hgpu = { gpu.ptr };

	umd12_count(UMD12_ST_TABLES, 1);
	if (umd12_views_on)
		umd12_tr_table(cl_of(hcl), FALSE, idx, gpu.ptr);
	ID3D12GraphicsCommandList_SetGraphicsRootDescriptorTable(cl_of(hcl)->inner, idx, hgpu);
}

static void APIENTRY cl_set_cs_c32_12(D3D12DDI_HCOMMANDLIST hcl, UINT idx, UINT data, UINT off)
{
	ID3D12GraphicsCommandList_SetComputeRoot32BitConstant(cl_of(hcl)->inner, idx, data, off);
}

static void APIENTRY cl_set_gfx_c32_12(D3D12DDI_HCOMMANDLIST hcl, UINT idx, UINT data, UINT off)
{
	ID3D12GraphicsCommandList_SetGraphicsRoot32BitConstant(cl_of(hcl)->inner, idx, data, off);
}

static void APIENTRY cl_set_cs_c32s_12(D3D12DDI_HCOMMANDLIST hcl, UINT idx, UINT count,
				       const void *data, UINT off)
{
	ID3D12GraphicsCommandList_SetComputeRoot32BitConstants(cl_of(hcl)->inner, idx, count,
							       data, off);
}

static void APIENTRY cl_set_gfx_c32s_12(D3D12DDI_HCOMMANDLIST hcl, UINT idx, UINT count,
					const void *data, UINT off)
{
	ID3D12GraphicsCommandList_SetGraphicsRoot32BitConstants(cl_of(hcl)->inner, idx, count,
								data, off);
}

static void APIENTRY cl_set_cs_cbv12(D3D12DDI_HCOMMANDLIST hcl, UINT idx,
				     D3D12DDI_GPU_VIRTUAL_ADDRESS va)
{
	ID3D12GraphicsCommandList_SetComputeRootConstantBufferView(cl_of(hcl)->inner, idx, va);
}

static void APIENTRY cl_set_gfx_cbv12(D3D12DDI_HCOMMANDLIST hcl, UINT idx,
				      D3D12DDI_GPU_VIRTUAL_ADDRESS va)
{
	ID3D12GraphicsCommandList_SetGraphicsRootConstantBufferView(cl_of(hcl)->inner, idx, va);
}

static void APIENTRY cl_set_cs_srv12(D3D12DDI_HCOMMANDLIST hcl, UINT idx,
				     D3D12DDI_GPU_VIRTUAL_ADDRESS va)
{
	ID3D12GraphicsCommandList_SetComputeRootShaderResourceView(cl_of(hcl)->inner, idx, va);
}

static void APIENTRY cl_set_gfx_srv12(D3D12DDI_HCOMMANDLIST hcl, UINT idx,
				      D3D12DDI_GPU_VIRTUAL_ADDRESS va)
{
	ID3D12GraphicsCommandList_SetGraphicsRootShaderResourceView(cl_of(hcl)->inner, idx, va);
}

static void APIENTRY cl_set_cs_uav12(D3D12DDI_HCOMMANDLIST hcl, UINT idx,
				     D3D12DDI_GPU_VIRTUAL_ADDRESS va)
{
	ID3D12GraphicsCommandList_SetComputeRootUnorderedAccessView(cl_of(hcl)->inner, idx, va);
}

static void APIENTRY cl_set_gfx_uav12(D3D12DDI_HCOMMANDLIST hcl, UINT idx,
				      D3D12DDI_GPU_VIRTUAL_ADDRESS va)
{
	ID3D12GraphicsCommandList_SetGraphicsRootUnorderedAccessView(cl_of(hcl)->inner, idx, va);
}

static void APIENTRY cl_ia_ib12(D3D12DDI_HCOMMANDLIST hcl, const D3D12DDI_INDEX_BUFFER_VIEW *desc)
{
	_Static_assert(sizeof(D3D12DDI_INDEX_BUFFER_VIEW) == sizeof(D3D12_INDEX_BUFFER_VIEW), "ibv");
	ID3D12GraphicsCommandList_IASetIndexBuffer(cl_of(hcl)->inner,
						   (const D3D12_INDEX_BUFFER_VIEW *)desc);
}

static void APIENTRY cl_ia_vbs12(D3D12DDI_HCOMMANDLIST hcl, UINT start, UINT count,
				 const D3D12DDI_VERTEX_BUFFER_VIEW *views)
{
	_Static_assert(sizeof(D3D12DDI_VERTEX_BUFFER_VIEW) == sizeof(D3D12_VERTEX_BUFFER_VIEW), "vbv");
	ID3D12GraphicsCommandList_IASetVertexBuffers(cl_of(hcl)->inner, start, count,
						     (const D3D12_VERTEX_BUFFER_VIEW *)views);
}

static void APIENTRY cl_so_targets12(D3D12DDI_HCOMMANDLIST hcl, UINT start, UINT count,
				     const D3D12DDI_STREAM_OUTPUT_BUFFER_VIEW *views)
{
	UNREFERENCED_PARAMETER(hcl);
	UNREFERENCED_PARAMETER(start);
	UNREFERENCED_PARAMETER(count);
	UNREFERENCED_PARAMETER(views);
	// DXMT's SOSetTargets hits IMPLEMENT_ME even when D3D12Core unbinds SO targets with 0/NULL.
}

static void APIENTRY cl_om_rtvs12(D3D12DDI_HCOMMANDLIST hcl, UINT count,
				  const D3D12DDI_CPU_DESCRIPTOR_HANDLE *rtvs,
				  BOOL single_handle, const D3D12DDI_CPU_DESCRIPTOR_HANDLE *dsv)
{
	D3D12_CPU_DESCRIPTOR_HANDLE hdsv;

	if (dsv)
		hdsv.ptr = dsv->ptr;
	umd12_count(UMD12_ST_RT_SETS, 1);
	umd12_cl_note_rtvs(cl_of(hcl), count, rtvs, single_handle);
	umd12_stat_most(UMD12_ST_RT_MOST, count);
	umd12_first(UMD12_ST_RT_SETS, "OMSetRenderTargets count, single handle / depth", count,
		    ((ULONG64)single_handle << 32) | (dsv != NULL));
	if (count > 4)
		umd12_first(UMD12_ST_RT_MOST, "OMSetRenderTargets with more than 4 targets", count, 0);
	if (umd12_views_on)
		umd12_tr_targets(cl_of(hcl), count, rtvs, single_handle, dsv);
	ID3D12GraphicsCommandList_OMSetRenderTargets(
		cl_of(hcl)->inner, count, (const D3D12_CPU_DESCRIPTOR_HANDLE *)rtvs,
		single_handle, dsv ? &hdsv : NULL);
}

static void APIENTRY cl_set_marker12(D3D12DDI_HCOMMANDLIST hcl, UINT64 data)
{
	UNREFERENCED_PARAMETER(hcl);
	UNREFERENCED_PARAMETER(data);
}

static void APIENTRY cl_clear_root_args12(D3D12DDI_HCOMMANDLIST hcl)
{
	UNREFERENCED_PARAMETER(hcl);
}

void umd12_fill_cmdlist_3d(D3D12DDI_COMMAND_LIST_FUNCS_3D_0022 *f)
{
	f->pfnCloseCommandList = cl_close12;
	f->pfnResetCommandList = cl_reset12;
	f->pfnDrawInstanced = cl_draw12;
	f->pfnDrawIndexedInstanced = cl_draw_indexed12;
	f->pfnDispatch = cl_dispatch12;
	f->pfnClearUnorderedAccessViewUint = cl_clear_uav_uint12;
	f->pfnClearUnorderedAccessViewFloat = cl_clear_uav_float12;
	f->pfnClearRenderTargetView = cl_clear_rtv12;
	f->pfnClearDepthStencilView = cl_clear_dsv12;
	f->pfnDiscardResource = cl_discard12;
	f->pfnCopyTextureRegion = cl_copy_tex12;
	f->pfnResourceCopy = cl_res_copy12;
	f->pfnCopyTiles = cl_copy_tiles12;
	f->pfnCopyBufferRegion = cl_copy_buf12;
	f->pfnAtomicCopyBufferRegion = cl_copy_buf12;
	f->pfnResourceResolveSubresource = cl_resolve12;
	f->pfnExecuteBundle = cl_exec_bundle12;
	f->pfnExecuteIndirect = cl_exec_indirect12;
	f->pfnResourceBarrier = cl_barrier12;
	f->pfnBlt = umd12_cl_blt;
	f->pfnPresent = umd12_cl_present;
	umd12_fill_queries(f);
	f->pfnSetPredication = cl_set_predication12;
	f->pfnIaSetTopology = cl_ia_topology12;
	f->pfnRsSetViewports = cl_rs_viewports12;
	f->pfnRsSetScissorRects = cl_rs_scissors12;
	f->pfnOmSetBlendFactor = cl_om_blend12;
	f->pfnOmSetStencilRef = cl_om_stencil12;
	f->pfnSetPipelineState = cl_set_pso12;
	f->pfnSetDescriptorHeaps = cl_set_descheaps12;
	f->pfnSetComputeRootSignature = cl_set_cs_rs12;
	f->pfnSetGraphicsRootSignature = cl_set_gfx_rs12;
	f->pfnSetComputeRootDescriptorTable = cl_set_cs_table12;
	f->pfnSetGraphicsRootDescriptorTable = cl_set_gfx_table12;
	f->pfnSetComputeRoot32BitConstant = cl_set_cs_c32_12;
	f->pfnSetGraphicsRoot32BitConstant = cl_set_gfx_c32_12;
	f->pfnSetComputeRoot32BitConstants = cl_set_cs_c32s_12;
	f->pfnSetGraphicsRoot32BitConstants = cl_set_gfx_c32s_12;
	f->pfnSetComputeRootConstantBufferView = cl_set_cs_cbv12;
	f->pfnSetGraphicsRootConstantBufferView = cl_set_gfx_cbv12;
	f->pfnSetComputeRootShaderResourceView = cl_set_cs_srv12;
	f->pfnSetGraphicsRootShaderResourceView = cl_set_gfx_srv12;
	f->pfnSetComputeRootUnorderedAccessView = cl_set_cs_uav12;
	f->pfnSetGraphicsRootUnorderedAccessView = cl_set_gfx_uav12;
	f->pfnIASetIndexBuffer = cl_ia_ib12;
	f->pfnIASetVertexBuffers = cl_ia_vbs12;
	f->pfnSOSetTargets = cl_so_targets12;
	f->pfnOMSetRenderTargets = cl_om_rtvs12;
	f->pfnSetMarker = cl_set_marker12;
	f->pfnClearRootArguments = cl_clear_root_args12;
}
