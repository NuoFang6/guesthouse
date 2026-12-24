// SPDX-License-Identifier: MIT
//
// Rows and planes of NV12 and P010 resources (umd_resource_inner.c includes this).

static UINT yuv_pitch(UINT format, UINT width)
{
	UINT bpc = umd_yuv_bpc(format);
	UINT min_w = width ? width : 16u;

	if (min_w > (0xffffffffu - 15u) / bpc)
		return 0;
	return (min_w * bpc + 15u) & ~15u;
}

static SIZE_T yuv_slice_bytes(const UMD_RESOURCE *r)
{
	UINT pitch = yuv_pitch(r->format, r->width);
	UINT rows = r->height + umd_yuv_uv_dim(r->height);
	UINT64 bytes;

	if (!pitch || rows < r->height)
		return 0;
	bytes = (UINT64)pitch * rows;
	if (bytes > (SIZE_T)-1 || bytes > 0xffffffffu)
		return 0;
	return (SIZE_T)bytes;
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

// DXMT reads back separate Y (R8/R16) and UV (RG8/RG16) textures. Keep them
// only on staging resources that receive GPU copies. A pending box describes
// where to put the packed rows in the CPU slice once Map or another copy needs
// them.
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
	D3D11_TEXTURE2D_DESC d = { r->width, r->height, 1, r->array_size,
				   umd_yuv_plane_format(r->format, FALSE),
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
		d.Width = umd_yuv_uv_dim(r->width);
		d.Height = umd_yuv_uv_dim(r->height);
		d.Format = umd_yuv_plane_format(r->format, TRUE);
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
			UINT bpc = umd_yuv_bpc(r->format);
			UINT pitch = yuv_pitch(r->format, r->width);
			BYTE *out = (BYTE *)r->cpu + (SIZE_T)sub * yuv_slice_bytes(r);
			UINT w = box->right - box->left, h = box->bottom - box->top;
			UINT ul = box->left / 2u, ut = box->top / 2u;
			UINT uw = (box->right + 1u) / 2u - ul;
			UINT uh = (box->bottom + 1u) / 2u - ut;

			nv12_copy_rows(out + (SIZE_T)box->top * pitch + (SIZE_T)box->left * bpc,
				       pitch, y.pData, y.RowPitch, w * bpc, h);
			nv12_copy_rows(out + (SIZE_T)(r->height + ut) * pitch + (SIZE_T)ul * 2u * bpc,
				       pitch, uv.pData, uv.RowPitch, uw * 2u * bpc, uh);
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
			umd_error(dev, hr, "YUV readback Map failed");
		return FALSE;
	}
	return TRUE;
}

static void nv12_copy_init(UMD_RESOURCE *r, const D3D11_SUBRESOURCE_DATA *data)
{
	UINT bpc = umd_yuv_bpc(r->format);
	UINT spitch = yuv_pitch(r->format, r->width), uv_h = umd_yuv_uv_dim(r->height), i, row;
	SIZE_T sbytes = yuv_slice_bytes(r);
	UINT y_row = r->width * bpc;
	UINT uv_row = umd_yuv_uv_dim(r->width) * 2u * bpc;

	if (!data)
		return;
	for (i = 0; i < r->array_size; i++) {
		const BYTE *src = (const BYTE *)data[i].pSysMem;
		BYTE *dst = (BYTE *)r->cpu + (SIZE_T)i * sbytes;
		UINT src_pitch = data[i].SysMemPitch;

		if (!src || !src_pitch)
			continue;
		// With no row padding, the Y and UV planes form one span.
		if (src_pitch == spitch && spitch == y_row && y_row == uv_row) {
			umd_copy(dst, src, sbytes);
			continue;
		}
		for (row = 0; row < r->height; row++)
			umd_copy(dst + (SIZE_T)row * spitch, src + (SIZE_T)row * src_pitch, y_row);
		for (row = 0; row < uv_h; row++)
			umd_copy(dst + (SIZE_T)(r->height + row) * spitch,
				 src + (SIZE_T)(r->height + row) * src_pitch, uv_row);
	}
}

static void nv12_upload_planes(UMD_DEVICE *dev, UMD_RESOURCE *dst, UINT sub, const D3D10_DDI_BOX *box,
			      const VOID *data, UINT row_pitch, const BYTE *uv_src, UINT uv_pitch, UINT flags)
{
	D3D11_BOX ybox, uvbox;
	const BYTE *src = (const BYTE *)data;
	UINT l = box ? box->left : 0, t = box ? box->top : 0;
	UINT r = box ? (UINT)box->right : dst->width, b = box ? (UINT)box->bottom : dst->height;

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
	ID3D11DeviceContext1_UpdateSubresource1(dev->context_inner, dst->inner, sub, box ? &ybox : NULL, src,
						row_pitch, 0, flags);
	ID3D11DeviceContext1_UpdateSubresource1(dev->context_inner, dst->inner_uv, sub, box ? &uvbox : NULL,
						uv_src, uv_pitch, 0, flags);
}

static void nv12_upload_slice(UMD_DEVICE *dev, UMD_RESOURCE *dst, UINT sub, const D3D10_DDI_BOX *box,
			      const VOID *data, UINT row_pitch, UINT flags)
{
	umd_decoder_ready(dev, dst, sub);
	if (data)
		nv12_upload_planes(dev, dst, sub, box, data, row_pitch,
				   (const BYTE *)data + (SIZE_T)row_pitch * dst->height, row_pitch, flags);
}

// A packed reply can be smaller than the aligned output texture. The
// chroma row of an odd-width frame has one sample more than the luma row.
void umd_nv12_decoded(UMD_DEVICE *dev, UMD_RESOURCE *dst, UINT sub, const BYTE *data, UINT w, UINT h)
{
	UINT bpc = umd_yuv_bpc(dst->format);
	UINT y_pitch = w * bpc;
	UINT uv_pitch = ((w + 1u) & ~1u) * bpc;
	D3D10_DDI_BOX box = {0};
	// H.264 and HEVC can include padding to a coding block.
	box.right = min(w, dst->width);
	box.bottom = min(h, dst->height);
	box.back = 1;
	umd_lock(dev);
	nv12_upload_planes(dev, dst, sub, &box, data, y_pitch,
			   data + (SIZE_T)y_pitch * h, uv_pitch, 0);
	umd_unlock(dev);
}
