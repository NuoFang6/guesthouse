// SPDX-License-Identifier: MIT
//
// WDDM Direct3D 12 present, blt, and DXGI DDI callbacks: forwards DXGI
// swapchain presents cleanly to the inner surface and returns zero-copy
// kernel allocations to d3d12core/dxgkrnl.

#include "umd12_trace.h"

// Before a present: the work it shows done, so the kernel shows a finished
// frame. A drain; or, when the queue marks its submits (umd12_async.c), its
// kernel context made to wait on the GPU for every mark, which the present
// queued after it waits behind: the caller does not wait.
static void present_ready(UMD12_DEVICE *dev, UMD12_COMMAND_QUEUE *q)
{
	if (!umd12_async_order_present(dev, q))
		umd12_queue_drain(q);
}

void APIENTRY umd12_cl_blt(D3D12DDI_HCOMMANDLIST hcl, const D3D12DDIARG_BLT *args)
{
	UMD12_COMMAND_LIST *cl = hcl.pDrvPrivate;
	UMD12_RESOURCE *dst, *src;

	if (!cl || !cl->inner || !args)
		return;
	dst = args->hDstResource.pDrvPrivate;
	src = args->hSrcResource.pDrvPrivate;
	if (dst && dst->inner && src && src->inner && dst != src)
		ID3D12GraphicsCommandList_CopyResource(cl->inner, dst->inner, src->inner);
}

void APIENTRY umd12_cl_present(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HCOMMANDQUEUE hq,
			       const D3D12DDIARG_PRESENT_0001 *args,
			       D3D12DDI_PRESENT_0003 *out)
{
	UMD12_COMMAND_LIST *cl = hcl.pDrvPrivate;
	UMD12_COMMAND_QUEUE *q = hq.pDrvPrivate;
	UMD12_RESOURCE *src = NULL, *dst = NULL;
	BOOL said;
	LONG frame;

	if (!out)
		return;
	umd_zero(out, sizeof(*out));
	if (args && args->SurfacesToPresent && args->phSurfacesToPresent)
		src = args->phSurfacesToPresent[0].hSurface.pDrvPrivate;
	if (args)
		dst = args->hDstResource.pDrvPrivate;
	said = umd12_stats_frame(&frame);
	// Draws aimed at what is presented, and the trace's window and
	// readback (umd12_trace.c), before the present's own copy.
	if (umd12_views_on)
		umd12_tr_present(cl, q, src, dst, frame, said);
	if (src)
		umd12_first(UMD12_ST_EXECUTE, "Present source width, height/format", src->desc.Width,
			    ((ULONG64)src->desc.Height << 32) | src->desc.Format);

	umd12_probe_present(cl, q, src);
	// A buffer of a format the display cannot show: drawn into its BGRA8
	// texture over the surface first (umd12_present_convert.c).
	if (src && src->display && cl && umd12_present_convertible(&src->desc))
		umd12_present_convert(cl->dev, q, src);
	if (dst && dst->inner && src && src->inner && dst != src && cl && cl->inner) {
		ID3D12GraphicsCommandList_CopyResource(cl->inner, dst->inner, src->inner);
		cl->has_present = TRUE;
		out->AddedGpuWork = TRUE;
	} else {
		present_ready(cl ? cl->dev : NULL, q);
		if (!dst && src && src->surface_token)
			umd12_blt_copy_queue(cl ? cl->dev : NULL, q, src);
		out->AddedGpuWork = FALSE;
	}
	out->hSrcAllocation = src ? src->allocation : 0;
	out->hDstAllocation = dst ? dst->allocation : 0;
	out->hContext = q ? q->kernel_ctx : NULL;
	umd_log("umd12 cl Present src/dst/added",
		((ULONG64)(src ? src->allocation : 0) << 32) |
		((ULONG64)(dst ? dst->allocation : 0) << 8) |
		(out->AddedGpuWork ? 1ULL : 0ULL));
}

static UMD12_DEVICE *dxgi_dev12(DXGI_DDI_HDEVICE h)
{
	return (UMD12_DEVICE *)h;
}

static HRESULT dxgi_submit_present(UMD12_DEVICE *dev, UMD12_RESOURCE *src, UMD12_RESOURCE *dst)
{
	UMD12_COMMAND_QUEUE *q;
	D3DDDICB_PRESENT cb;

	if (!dev || !dev->kt || !dev->kt->pfnPresentCb)
		return E_FAIL;
	// Order the work and present on the same context even if another
	// queue is created while the callbacks run.
	q = dev->last_queue;
	present_ready(dev, q);
	if (!dst && src && src->surface_token)
		umd12_blt_copy_queue(dev, q, src);
	umd_zero(&cb, sizeof(cb));
	cb.hSrcAllocation = src ? src->allocation : 0;
	cb.hDstAllocation = dst ? dst->allocation : 0;
	cb.hContext = q ? q->kernel_ctx : NULL;
	return dev->kt->pfnPresentCb((HANDLE)dev->runtime.handle, &cb);
}

static HRESULT APIENTRY dxgi_present12(DXGI_DDI_ARG_PRESENT *args)
{
	return dxgi_submit_present(dxgi_dev12(args->hDevice), (UMD12_RESOURCE *)args->hSurfaceToPresent,
				   (UMD12_RESOURCE *)args->hDstResource);
}

static HRESULT APIENTRY dxgi_present1_12(DXGI_DDI_ARG_PRESENT1 *args)
{
	UMD12_RESOURCE *src = NULL;

	if (args->SurfacesToPresent && args->phSurfacesToPresent)
		src = (UMD12_RESOURCE *)args->phSurfacesToPresent[0].hSurface;
	return dxgi_submit_present(dxgi_dev12(args->hDevice), src, (UMD12_RESOURCE *)args->hDstResource);
}

static HRESULT APIENTRY dxgi_rotate12(DXGI_DDI_ARG_ROTATE_RESOURCE_IDENTITIES *args)
{
	UMD12_RESOURCE first;
	UINT i;

	if (!args || args->Resources < 2)
		return S_OK;
	first = *(UMD12_RESOURCE *)args->pResources[0];
	for (i = 0; i + 1 < args->Resources; i++) {
		UMD12_RESOURCE *to = (UMD12_RESOURCE *)args->pResources[i];
		const UMD12_RESOURCE *from = (const UMD12_RESOURCE *)args->pResources[i + 1];

		to->allocation = from->allocation;
		to->kernel_resource = from->kernel_resource;
		to->inner = from->inner;
		to->display = from->display;
		to->surface_token = from->surface_token;
	}
	{
		UMD12_RESOURCE *last = (UMD12_RESOURCE *)args->pResources[i];

		last->allocation = first.allocation;
		last->kernel_resource = first.kernel_resource;
		last->inner = first.inner;
		last->display = first.display;
		last->surface_token = first.surface_token;
	}
	umd12_tr_rotated(args->Resources, (void *const *)args->pResources);
	return S_OK;
}

static HRESULT APIENTRY dxgi_set_display_mode12(DXGI_DDI_ARG_SETDISPLAYMODE *args)
{
	UMD12_DEVICE *dev = dxgi_dev12(args->hDevice);
	UMD12_RESOURCE *r = (UMD12_RESOURCE *)args->hResource;
	D3DDDICB_SETDISPLAYMODE cb;

	if (!dev || !r || !r->allocation || !dev->kt || !dev->kt->pfnSetDisplayModeCb)
		return E_INVALIDARG;
	umd_zero(&cb, sizeof(cb));
	cb.hPrimaryAllocation = r->allocation;
	return dev->kt->pfnSetDisplayModeCb((HANDLE)dev->runtime.handle, &cb);
}

static HRESULT APIENTRY dxgi_query_residency12(DXGI_DDI_ARG_QUERYRESOURCERESIDENCY *args)
{
	UINT i;

	for (i = 0; i < args->Resources; i++)
		args->pStatus[i] = DXGI_DDI_RESIDENCY_FULLY_RESIDENT;
	return S_OK;
}

static HRESULT APIENTRY dxgi_gamma_caps12(DXGI_DDI_ARG_GET_GAMMA_CONTROL_CAPS *args)
{
	DXGI_GAMMA_CONTROL_CAPABILITIES *c = args->pGammaCapabilities;

	umd_zero(c, sizeof(*c));
	c->MaxConvertedValue = 1.0f;
	return S_OK;
}

static HRESULT APIENTRY dxgi_overlay_caps12(DXGI_DDI_ARG_GETMULTIPLANEOVERLAYCAPS *args)
{
	args->MultiplaneOverlayCaps.MaxPlanes = 1;
	args->MultiplaneOverlayCaps.NumCapabilityGroups = 1;
	return S_OK;
}

static HRESULT APIENTRY dxgi_overlay_group_caps12(
	DXGI_DDI_ARG_GETMULTIPLANEOVERLAYGROUPCAPS *args)
{
	DXGI_DDI_MULTIPLANE_OVERLAY_GROUP_CAPS *c = &args->MultiplaneOverlayGroupCaps;

	if (args->GroupIndex != 0)
		return E_INVALIDARG;
	umd_zero(c, sizeof(*c));
	c->NumPlanes = 1;
	c->MaxStretchFactor = 1.0f;
	c->MaxShrinkFactor = 1.0f;
	c->OverlayCaps = DXGI_DDI_MULTIPLANE_OVERLAY_FEATURE_CAPS_RGB;
	return S_OK;
}

// The only place a swap chain's colour space reaches this driver: an
// ordinary flip-model present carries none (SetColorSpace1 is the
// compositor's). Said once if anything but sRGB (G22 P709) is asked about;
// buffers shown through a BGRA8 companion are clamped to 0..1 whatever
// the colour space (umd12_present_convert.c).
static HRESULT APIENTRY dxgi_overlay_colour_space12(DXGI_DDI_ARG_CHECKMULTIPLANEOVERLAYCOLORSPACESUPPORT *args)
{
	static volatile LONG said;

	if (!args)
		return E_INVALIDARG;
	args->Supported = args->ColorSpace == D3DDDI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
	if (!args->Supported && !InterlockedExchange(&said, 1))
		umd_logf("umd12 a colour space other than sRGB asked about: %u, format %u (shown clamped as sRGB)",
			 (ULONG64)args->ColorSpace, (ULONG64)args->Format);
	return S_OK;
}

void umd12_fill_dxgi(void *table, SIZE_T bytes)
{
	DXGI_DDI_BASE_FUNCTIONS *f = table;

	if (!table || !bytes)
		return;
	umd_fill_dxgi_stubs(table, bytes);
	f->pfnPresent = dxgi_present12;
	f->pfnRotateResourceIdentities = dxgi_rotate12;
	f->pfnSetDisplayMode = dxgi_set_display_mode12;
	f->pfnQueryResourceResidency = dxgi_query_residency12;
	f->pfnGetGammaCaps = dxgi_gamma_caps12;
	if (bytes >= RTL_SIZEOF_THROUGH_FIELD(DXGI1_3_DDI_BASE_FUNCTIONS, pfnPresent1))
		((DXGI1_3_DDI_BASE_FUNCTIONS *)table)->pfnPresent1 = dxgi_present1_12;
	if (bytes >= RTL_SIZEOF_THROUGH_FIELD(DXGI1_3_DDI_BASE_FUNCTIONS, pfnGetMultiplaneOverlayCaps)) {
		((DXGI1_3_DDI_BASE_FUNCTIONS *)table)->pfnGetMultiplaneOverlayCaps = dxgi_overlay_caps12;
		((DXGI1_3_DDI_BASE_FUNCTIONS *)table)->pfnGetMultiplaneOverlayGroupCaps =
			dxgi_overlay_group_caps12;
	}
	umd_install_trim(table, bytes, umd12_trim_residency);
	if (bytes >= RTL_SIZEOF_THROUGH_FIELD(DXGI1_4_DDI_BASE_FUNCTIONS, pfnCheckMultiplaneOverlayColorSpaceSupport))
		((DXGI1_4_DDI_BASE_FUNCTIONS *)table)->pfnCheckMultiplaneOverlayColorSpaceSupport =
			dxgi_overlay_colour_space12;
}
