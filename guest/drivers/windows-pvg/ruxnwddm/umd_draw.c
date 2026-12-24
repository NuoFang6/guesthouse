// SPDX-License-Identifier: MIT
//
// The drawing device's work: draws, copies, uploads, mipmaps, resolves,
// flushes and queries, each the inner context's own call.
//
// Events follow the inner device. Timestamps measure CPU recording time
// in performance counter ticks. Visibility goes to DXMT with
// RUXNUMD_OCCLUSION=real and a dedicated Winemetal visibility region.

#include "umd_inner.h"

static UMD_RESOURCE *resource_of(D3D10DDI_HRESOURCE h)
{
	return h.pDrvPrivate;
}

static ID3D11Resource *inner_of(D3D10DDI_HRESOURCE h)
{
	UMD_RESOURCE *r = resource_of(h);

	return r ? r->inner : NULL;
}

static void APIENTRY draw(D3D10DDI_HDEVICE h, UINT count, UINT start)
{
	UMD_DEVICE *dev = umd_device(h);

	if (dev->bound_opened_mask && !dev->sync_read_count)
		umd_sync_rebind_opened(dev);
	umd_lock(dev);
	umd_decoder_bound(dev, FALSE);
	ID3D11DeviceContext1_Draw(dev->context_inner, count, start);
	dev->draws++;
	umd_unlock(dev);
}

static void APIENTRY draw_indexed(D3D10DDI_HDEVICE h, UINT count, UINT start, INT base)
{
	UMD_DEVICE *dev = umd_device(h);

	if (dev->bound_opened_mask && !dev->sync_read_count)
		umd_sync_rebind_opened(dev);
	umd_lock(dev);
	umd_decoder_bound(dev, FALSE);
	ID3D11DeviceContext1_DrawIndexed(dev->context_inner, count, start, base);
	dev->draws++;
	umd_unlock(dev);
}

static void APIENTRY draw_instanced(D3D10DDI_HDEVICE h, UINT count, UINT instances, UINT start,
				    UINT first_instance)
{
	UMD_DEVICE *dev = umd_device(h);

	if (dev->bound_opened_mask && !dev->sync_read_count)
		umd_sync_rebind_opened(dev);
	umd_lock(dev);
	umd_decoder_bound(dev, FALSE);
	ID3D11DeviceContext1_DrawInstanced(dev->context_inner, count, instances, start, first_instance);
	dev->draws++;
	umd_unlock(dev);
}

static void APIENTRY draw_indexed_instanced(D3D10DDI_HDEVICE h, UINT count, UINT instances, UINT start,
					    INT base, UINT first_instance)
{
	UMD_DEVICE *dev = umd_device(h);

	if (dev->bound_opened_mask && !dev->sync_read_count)
		umd_sync_rebind_opened(dev);
	umd_lock(dev);
	umd_decoder_bound(dev, FALSE);
	ID3D11DeviceContext1_DrawIndexedInstanced(dev->context_inner, count, instances, start, base,
						  first_instance);
	dev->draws++;
	umd_unlock(dev);
}

static void APIENTRY draw_instanced_indirect(D3D10DDI_HDEVICE h, D3D10DDI_HRESOURCE buf, UINT offset)
{
	UMD_DEVICE *dev = umd_device(h);
	ID3D11Buffer *inner = (ID3D11Buffer *)inner_of(buf);

	if (!inner)
		return;
	if (dev->stats.id)
		InterlockedIncrement(&dev->stats.indirect);
	umd_lock(dev);
	umd_decoder_bound(dev, FALSE);
	ID3D11DeviceContext1_DrawInstancedIndirect(dev->context_inner, inner, offset);
	dev->draws++;
	umd_unlock(dev);
}

static void APIENTRY draw_indexed_instanced_indirect(D3D10DDI_HDEVICE h, D3D10DDI_HRESOURCE buf, UINT offset)
{
	UMD_DEVICE *dev = umd_device(h);
	ID3D11Buffer *inner = (ID3D11Buffer *)inner_of(buf);

	if (!inner)
		return;
	if (dev->stats.id)
		InterlockedIncrement(&dev->stats.indirect);
	umd_lock(dev);
	umd_decoder_bound(dev, FALSE);
	ID3D11DeviceContext1_DrawIndexedInstancedIndirect(dev->context_inner, inner, offset);
	dev->draws++;
	umd_unlock(dev);
}

// Read each inner resource once under the context lock. A DXGI rotation
// can change the object behind a resource handle between calls.
static void APIENTRY copy(D3D10DDI_HDEVICE h, D3D10DDI_HRESOURCE dst, D3D10DDI_HRESOURCE src)
{
	UMD_DEVICE *dev = umd_device(h);
	UMD_RESOURCE *dr = resource_of(dst), *sr = resource_of(src);

	if (!dr || !sr)
		return;
	if (dev->stats.id)
		InterlockedIncrement(&dev->stats.copies);
	if (sr->opened && sr->surface_token)
		umd_sync_read(dev, sr->surface_token);
	if (!dr->opened && dr->surface_token)
		umd_sync_write(dev, dr->surface_token);
	if (umd_is_yuv420(dr->format) || umd_is_yuv420(sr->format)) {
		umd_nv12_copy(dev, dr, sr);
		return;
	}
	umd_lock(dev);
	if (dr->inner && sr->inner)
		ID3D11DeviceContext1_CopyResource(dev->context_inner, dr->inner, sr->inner);
	umd_unlock(dev);
}

static void APIENTRY copy_region(D3D10DDI_HDEVICE h, D3D10DDI_HRESOURCE dst, UINT dst_sub, UINT x, UINT y,
				 UINT z, D3D10DDI_HRESOURCE src, UINT src_sub, const D3D10_DDI_BOX *box,
				 UINT flags)
{
	UMD_DEVICE *dev = umd_device(h);
	UMD_RESOURCE *dr = resource_of(dst), *sr = resource_of(src);

	if (!dr || !sr)
		return;
	if (dev->stats.id)
		InterlockedIncrement(&dev->stats.copies);
	if (sr->opened && sr->surface_token)
		umd_sync_read(dev, sr->surface_token);
	if (!dr->opened && dr->surface_token)
		umd_sync_write(dev, dr->surface_token);
	if (umd_is_yuv420(dr->format) || umd_is_yuv420(sr->format)) {
		umd_nv12_copy_region(dev, dr, dst_sub, x, y, sr, src_sub, box, flags);
		return;
	}
	umd_lock(dev);
	// The DDI's box is the API's; so are the copy flags.
	if (dr->inner && sr->inner)
		ID3D11DeviceContext1_CopySubresourceRegion1(dev->context_inner, dr->inner, dst_sub, x, y, z,
							    sr->inner, src_sub, (const D3D11_BOX *)box, flags);
	umd_unlock(dev);
}

static void APIENTRY update(D3D10DDI_HDEVICE h, D3D10DDI_HRESOURCE dst, UINT sub, const D3D10_DDI_BOX *box,
			    const VOID *data, UINT row_pitch, UINT depth_pitch, UINT flags)
{
	UMD_DEVICE *dev = umd_device(h);
	UMD_RESOURCE *dr = resource_of(dst);

	if (!dr)
		return;
	if (dev->stats.id)
		InterlockedIncrement(&dev->stats.updates);
	if (umd_is_yuv420(dr->format)) {
		umd_nv12_update(dev, dr, sub, box, data, row_pitch, flags);
		return;
	}
	umd_lock(dev);
	if (dr->inner)
		ID3D11DeviceContext1_UpdateSubresource1(dev->context_inner, dr->inner, sub, (const D3D11_BOX *)box,
							data, row_pitch, depth_pitch, flags);
	umd_unlock(dev);
}

static void APIENTRY gen_mips(D3D10DDI_HDEVICE h, D3D10DDI_HSHADERRESOURCEVIEW hv)
{
	UMD_DEVICE *dev = umd_device(h);
	UMD_VIEW *v = hv.pDrvPrivate;

	if (!v || !v->inner)
		return;
	umd_lock(dev);
	ID3D11DeviceContext1_GenerateMips(dev->context_inner, (ID3D11ShaderResourceView *)v->inner);
	umd_unlock(dev);
}

static void APIENTRY resolve(D3D10DDI_HDEVICE h, D3D10DDI_HRESOURCE dst, UINT dst_sub, D3D10DDI_HRESOURCE src,
			     UINT src_sub, DXGI_FORMAT format)
{
	UMD_DEVICE *dev = umd_device(h);
	UMD_RESOURCE *dr = resource_of(dst), *sr = resource_of(src);

	if (!dr || !sr)
		return;
	if (dev->stats.id)
		InterlockedIncrement(&dev->stats.resolves);
	if (sr->opened && sr->surface_token)
		umd_sync_read(dev, sr->surface_token);
	if (!dr->opened && dr->surface_token)
		umd_sync_write(dev, dr->surface_token);
	umd_lock(dev);
	if (dr->inner && sr->inner)
		ID3D11DeviceContext1_ResolveSubresource(dev->context_inner, dr->inner, dst_sub, sr->inner, src_sub,
							format);
	umd_unlock(dev);
}

// A flush hands the work to the inner device and returns, as a flush does
// in Direct3D: it does not wait for the GPU. It used to wait (0.3.38), for
// missing title text and icons, which had another cause: the clear of a
// newly opened surface (wm_surface.c, run rn62). What is shown stays
// finished because a present still waits until the frame is done
// (umd_present.c).
void umd_flush(UMD_DEVICE *dev)
{
	umd_lock(dev);
	ID3D11DeviceContext1_Flush(dev->context_inner);
	umd_unlock(dev);
}

static BOOL APIENTRY flush(D3D10DDI_HDEVICE h, UINT context_type, UINT flags)
{
	UNREFERENCED_PARAMETER(context_type);
	UNREFERENCED_PARAMETER(flags);
	umd_flush(umd_device(h));
	umd_inner_work_lost(umd_device(h));
	return TRUE;
}

static SIZE_T APIENTRY query_size(D3D10DDI_HDEVICE h, const D3DWDDM2_0DDIARG_CREATEQUERY *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return sizeof(UMD_QUERY);
}

static void APIENTRY create_query(D3D10DDI_HDEVICE h, const D3DWDDM2_0DDIARG_CREATEQUERY *args, D3D10DDI_HQUERY hq,
				  D3D10DDI_HRTQUERY rt)
{
	UMD_DEVICE *dev = umd_device(h);
	UMD_QUERY *q = hq.pDrvPrivate;

	UNREFERENCED_PARAMETER(rt);
	if (dev->stats.id)
		InterlockedIncrement(&dev->stats.queries);
	q->type = args->Query;
	q->inner = NULL;
	q->timestamp.QuadPart = 0;
	q->resolved = FALSE;
	if (dev->inner && (q->type == D3D10DDI_QUERY_EVENT ||
	    (dev->count_occlusion && (q->type == D3D10DDI_QUERY_OCCLUSION ||
				     q->type == D3D10DDI_QUERY_OCCLUSIONPREDICATE)))) {
		D3D11_QUERY_DESC desc = { D3D11_QUERY_EVENT, 0 };
		HRESULT hr;

		if (q->type == D3D10DDI_QUERY_OCCLUSION)
			desc.Query = D3D11_QUERY_OCCLUSION;
		else if (q->type == D3D10DDI_QUERY_OCCLUSIONPREDICATE)
			desc.Query = D3D11_QUERY_OCCLUSION_PREDICATE;
		umd_lock(dev);
		hr = ID3D11Device1_CreateQuery(dev->inner, &desc, &q->inner);
		umd_unlock(dev);
		if (FAILED(hr)) {
			q->inner = NULL;
			// Only events have a synchronous equivalent on failure.
			if (q->type != D3D10DDI_QUERY_EVENT)
				umd_error(dev, hr, q->type == D3D10DDI_QUERY_OCCLUSION ?
					  "CreateQuery occlusion" : "CreateQuery occlusion predicate");
		}
	}
}

static void APIENTRY destroy_query(D3D10DDI_HDEVICE h, D3D10DDI_HQUERY hq)
{
	UMD_DEVICE *dev = umd_device(h);
	UMD_QUERY *q = hq.pDrvPrivate;

	if (q && q->inner) {
		umd_lock(dev);
		ID3D11Query_Release(q->inner);
		q->inner = NULL;
		umd_unlock(dev);
	}
}

static void APIENTRY query_begin(D3D10DDI_HDEVICE h, D3D10DDI_HQUERY hq)
{
	UMD_DEVICE *dev = umd_device(h);
	UMD_QUERY *q = hq.pDrvPrivate;

	if (q && q->inner && q->type != D3D10DDI_QUERY_EVENT && dev->context_inner) {
		umd_lock(dev);
		q->resolved = FALSE;
		ID3D11DeviceContext1_Begin(dev->context_inner, (ID3D11Asynchronous *)q->inner);
		umd_unlock(dev);
	}
}

static void APIENTRY query_end(D3D10DDI_HDEVICE h, D3D10DDI_HQUERY hq)
{
	UMD_DEVICE *dev = umd_device(h);
	UMD_QUERY *q = hq.pDrvPrivate;

	if (!q)
		return;
	if (q->type == D3D10DDI_QUERY_TIMESTAMP) {
		// Reading this query later, even repeatedly, must give the
		// same sample until the next End.
		QueryPerformanceCounter(&q->timestamp);
	} else if (q->inner && dev->context_inner) {
		umd_lock(dev);
		ID3D11DeviceContext1_End(dev->context_inner, (ID3D11Asynchronous *)q->inner);
		umd_unlock(dev);
	}
}

// What an occlusion query answers: many samples passed.
#define OCCLUSION_VISIBLE_SAMPLES	0x10000ull

// Report each path once per device when the runtime consumes an answer
// or binds a predicate. Creating or polling a query alone says neither.
enum {
	FALLBACK_OCCLUSION = 1, FALLBACK_PREDICATE = 2, FALLBACK_ZERO = 4, FALLBACK_PREDICATION = 8,
	COUNTED_OCCLUSION = 16, COUNTED_PREDICATE = 32
};

static void query_report(UMD_DEVICE *dev, LONG mask, const char *feature)
{
	if (dev->stats.id && !(dev->stats.query_reports & mask) && !(InterlockedOr(&dev->stats.query_reports, mask) & mask))
		umd_logf(mask == COUNTED_OCCLUSION || mask == COUNTED_PREDICATE ?
			 "umd11 counted pid=%u device=%u feature=%s" : "umd11 fallback pid=%u device=%u feature=%s",
			 GetCurrentProcessId(), dev->stats.id, UMD_S(feature));
}

static void APIENTRY query_get_data(D3D10DDI_HDEVICE h, D3D10DDI_HQUERY hq, void *data, UINT bytes, UINT flags)
{
	UMD_DEVICE *dev = umd_device(h);
	UMD_QUERY *q = hq.pDrvPrivate;

	if (q->inner && dev->context_inner && q->type != D3D10DDI_QUERY_EVENT) {
		BOOL predicate = q->type == D3D10DDI_QUERY_OCCLUSIONPREDICATE;
		UINT size = predicate ? sizeof(BOOL) : sizeof(UINT64);
		UINT inner_flags = (flags & D3D10_DDI_GET_DATA_DO_NOT_FLUSH) ? D3D11_ASYNC_GETDATA_DONOTFLUSH : 0;
		HRESULT hr = S_OK;
		BOOL delivered;

		// A readiness-only poll may complete the query. Save the answer
		// once, including zero, for later reads until the object is reused.
		umd_lock(dev);
		if (!q->resolved) {
			hr = ID3D11DeviceContext1_GetData(dev->context_inner, (ID3D11Asynchronous *)q->inner,
							  &q->samples, size, inner_flags);
			q->resolved = hr == S_OK;
		}
		delivered = q->resolved && data && bytes >= size;
		if (delivered) {
			if (predicate)
				*(BOOL *)data = q->visible;
			else
				*(UINT64 *)data = q->samples;
		}
		umd_unlock(dev);
		if (delivered)
			query_report(dev, predicate ? COUNTED_PREDICATE : COUNTED_OCCLUSION,
				     predicate ? "occlusion_predicate" : "occlusion");
		else if (hr == S_FALSE) {
			if (dev->core && dev->core->pfnSetErrorCb)
				dev->core->pfnSetErrorCb(dev->core_layer, DXGI_DDI_ERR_WASSTILLDRAWING);
		} else if (FAILED(hr)) {
			umd_error(dev, hr, "GetData visibility");
		}
		return;
	}
	if (q->type == D3D10DDI_QUERY_EVENT) {
		if (q->inner && dev->context_inner) {
			UINT inner_flags = (flags & D3D10_DDI_GET_DATA_DO_NOT_FLUSH)
						   ? D3D11_ASYNC_GETDATA_DONOTFLUSH
						   : 0;
			BOOL done = FALSE;
			HRESULT hr;

			umd_lock(dev);
			hr = ID3D11DeviceContext1_GetData(dev->context_inner, (ID3D11Asynchronous *)q->inner, &done,
							  sizeof(done), inner_flags);
			umd_unlock(dev);
			if (hr == S_FALSE) {
				if (dev->core && dev->core->pfnSetErrorCb)
					dev->core->pfnSetErrorCb(dev->core_layer, DXGI_DDI_ERR_WASSTILLDRAWING);
				return;
			}
			if (data && bytes >= sizeof(BOOL))
				*(BOOL *)data = SUCCEEDED(hr) ? done : TRUE;
			return;
		}
		umd_inner_wait(dev);
		if (data && bytes >= sizeof(BOOL))
			*(BOOL *)data = TRUE;
		return;
	}
	if (!data || !bytes)
		return;
	switch (q->type) {
	// Occlusion: always visible, the stand-in Direct3D 12 uses too, so
	// occlusion culling draws everything rather than hiding what is in
	// view (until 0.3.127 every occlusion query here read 0, "occluded").
	case D3D10DDI_QUERY_OCCLUSION:
	case D3D10DDI_QUERY_TIMESTAMP:
		if (bytes != sizeof(ULONG64))
			umd_zero(data, bytes);
		if (bytes >= sizeof(ULONG64)) {
			*(ULONG64 *)data = q->type == D3D10DDI_QUERY_TIMESTAMP
					    ? (ULONG64)q->timestamp.QuadPart : OCCLUSION_VISIBLE_SAMPLES;
			if (q->type == D3D10DDI_QUERY_OCCLUSION)
				query_report(dev, FALLBACK_OCCLUSION, "occlusion");
		}
		break;
	case D3D10DDI_QUERY_OCCLUSIONPREDICATE:
		if (bytes != sizeof(BOOL))
			umd_zero(data, bytes);
		if (bytes >= sizeof(BOOL)) {
			*(BOOL *)data = TRUE;
			query_report(dev, FALLBACK_PREDICATE, "occlusion_predicate");
		}
		break;
	case D3D10DDI_QUERY_TIMESTAMPDISJOINT:
		umd_zero(data, bytes);
		if (bytes >= sizeof(D3D10_DDI_QUERY_DATA_TIMESTAMP_DISJOINT)) {
			D3D10_DDI_QUERY_DATA_TIMESTAMP_DISJOINT *result = data;
			LARGE_INTEGER frequency;

			if (QueryPerformanceFrequency(&frequency) && frequency.QuadPart > 0)
				result->Frequency = (ULONG64)frequency.QuadPart;
			else
				result->Disjoint = TRUE;
		}
		break;
	default:
		umd_zero(data, bytes);
		query_report(dev, FALLBACK_ZERO, "query_zero");
		break;
	}
}

// Even unused callbacks must pop their own arguments on 32-bit x86.
static void APIENTRY discard(D3D10DDI_HDEVICE h, D3D11DDI_HANDLETYPE type, void *object,
			      const D3D10_DDI_RECT *rects, UINT count)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(type);
	UNREFERENCED_PARAMETER(object);
	UNREFERENCED_PARAMETER(rects);
	UNREFERENCED_PARAMETER(count);
}

static void APIENTRY set_predication(D3D10DDI_HDEVICE h, D3D10DDI_HQUERY query, BOOL value)
{
	UNREFERENCED_PARAMETER(value);
	if (query.pDrvPrivate)
		query_report(umd_device(h), FALLBACK_PREDICATION, "predication");
}

static void APIENTRY srv_hazard(D3D10DDI_HDEVICE h, D3D10DDI_HSHADERRESOURCEVIEW view,
				 D3D10DDI_HRESOURCE resource)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(view);
	UNREFERENCED_PARAMETER(resource);
}

static void APIENTRY resource_hazard(D3D10DDI_HDEVICE h, D3D10DDI_HRESOURCE resource)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(resource);
}

void umd_fill_draws(D3DWDDM2_0DDI_DEVICEFUNCS *f)
{
	f->pfnDraw = draw;
	f->pfnDrawIndexed = draw_indexed;
	f->pfnDrawInstanced = draw_instanced;
	f->pfnDrawIndexedInstanced = draw_indexed_instanced;
	f->pfnDrawInstancedIndirect = draw_instanced_indirect;
	f->pfnDrawIndexedInstancedIndirect = draw_indexed_instanced_indirect;
	f->pfnResourceCopy = copy;
	f->pfnResourceConvert = copy;
	f->pfnResourceCopyRegion = copy_region;
	f->pfnResourceConvertRegion = copy_region;
	f->pfnResourceUpdateSubresourceUP = update;
	f->pfnDefaultConstantBufferUpdateSubresourceUP = update;
	f->pfnGenMips = gen_mips;
	f->pfnResourceResolveSubresource = resolve;
	f->pfnFlush = flush;
	f->pfnCalcPrivateQuerySize = query_size;
	f->pfnCreateQuery = create_query;
	f->pfnDestroyQuery = destroy_query;
	f->pfnQueryBegin = query_begin;
	f->pfnQueryEnd = query_end;
	f->pfnQueryGetData = query_get_data;
	f->pfnDiscard = discard;
	f->pfnSetPredication = set_predication;
	f->pfnShaderResourceViewReadAfterWriteHazard = srv_hazard;
	f->pfnResourceReadAfterWriteHazard = resource_hazard;
}
