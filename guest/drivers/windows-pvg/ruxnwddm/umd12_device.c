// SPDX-License-Identifier: MIT
//
// WDDM Direct3D 12 device lifecycle, caps/format queries, fences, command
// queues, command allocators, descriptor heaps, views, query heaps, and
// command signatures.

#include "umd12_trace.h"
#include "umd_monitor.h"

static UMD12_DEVICE *dev_of(D3D12DDI_HDEVICE h)
{
	return h.pDrvPrivate;
}

SIZE_T APIENTRY umd12_calc_private_device_size(D3D12DDI_HADAPTER adapter,
						const D3D12DDIARG_CALCPRIVATEDEVICESIZE *args)
{
	UNREFERENCED_PARAMETER(adapter);
	UNREFERENCED_PARAMETER(args);
	return sizeof(UMD12_DEVICE);
}

HRESULT APIENTRY umd12_create_device(D3D12DDI_HADAPTER adapter,
				     const D3D12DDIARG_CREATEDEVICE_0003 *args)
{
	UMD12_ADAPTER *a = adapter.pDrvPrivate;
	UMD12_DEVICE *dev;
	HRESULT hr;

	if (!a || !args || !args->hDrvDevice.pDrvPrivate)
		return umd12_ret("CreateDevice", E_INVALIDARG);
	dev = args->hDrvDevice.pDrvPrivate;
	umd_zero(dev, sizeof(*dev));
	dev->adapter = a;
	dev->runtime = args->hRTDevice;
	dev->kt = args->pKTCallbacks;
	dev->core = args->p12UMCallbacks_0022;
	dev->interface_version = args->Interface;
	dev->runtime_version = args->Version;
	a->ddi_version = ((UINT64)args->Interface << 32) | (UINT64)args->Version;
	InitializeCriticalSection(&dev->lock);
	dev->lock_ready = TRUE;

	umd_logf("umd12 CreateDevice: DDI interface %x build version %x flags %x",
		 (ULONG64)args->Interface, (ULONG64)args->Version, (ULONG64)args->Flags);
	umd12_stats_init();
	umd12_async_init();
	umd12_trace_init();
	hr = umd12_inner_create_device(dev);
	if (FAILED(hr)) {
		DeleteCriticalSection(&dev->lock);
		dev->lock_ready = FALSE;
		return umd12_ret("CreateDevice", hr);
	}
	umd_monitor_device(KOSM_FEED_API_D3D12, args->Interface);
	return S_OK;
}

void APIENTRY umd12_destroy_device(D3D12DDI_HDEVICE h)
{
	UMD12_DEVICE *dev = dev_of(h);

	if (!dev)
		return;
	umd_log("umd12 DestroyDevice", 0);
	umd12_blt_trim(dev, NULL);
	umd12_query_destroy(dev);
	if (dev->inner) {
		ID3D12Device_Release(dev->inner);
		dev->inner = NULL;
	}
	if (dev->lock_ready) {
		DeleteCriticalSection(&dev->lock);
		dev->lock_ready = FALSE;
	}
}

static void APIENTRY check_format_support12(D3D12DDI_HDEVICE h, DXGI_FORMAT format, UINT *caps)
{
	D3D10DDI_HDEVICE h10 = { NULL };
	UINT c = 0;

	UNREFERENCED_PARAMETER(h);
	if (!caps)
		return;
	umd_check_format_support(h10, format, &c);
	if (c & D3D11_1DDI_FORMAT_SUPPORT_DISPLAY) {
		c &= ~(UINT)D3D11_1DDI_FORMAT_SUPPORT_DISPLAY;
		c |= D3D12DDI_FORMAT_SUPPORT_DISPLAY;
	}
	switch (format) {
	// Typed UAV loads: R32 always; the rest is the "additional formats"
	// set that TypedUAVLoadAdditionalFormats promises, which is also what
	// Metal's read-write texture tier 2 reads.
	case DXGI_FORMAT_R32_FLOAT:
	case DXGI_FORMAT_R32_UINT:
	case DXGI_FORMAT_R32_SINT:
	case DXGI_FORMAT_R32G32B32A32_FLOAT:
	case DXGI_FORMAT_R32G32B32A32_UINT:
	case DXGI_FORMAT_R32G32B32A32_SINT:
	case DXGI_FORMAT_R16G16B16A16_FLOAT:
	case DXGI_FORMAT_R16G16B16A16_UINT:
	case DXGI_FORMAT_R16G16B16A16_SINT:
	case DXGI_FORMAT_R8G8B8A8_UNORM:
	case DXGI_FORMAT_R8G8B8A8_UINT:
	case DXGI_FORMAT_R8G8B8A8_SINT:
	case DXGI_FORMAT_R16_FLOAT:
	case DXGI_FORMAT_R16_UINT:
	case DXGI_FORMAT_R16_SINT:
	case DXGI_FORMAT_R8_UNORM:
	case DXGI_FORMAT_R8_UINT:
	case DXGI_FORMAT_R8_SINT:
		c |= D3D12DDI_FORMAT_SUPPORT_UAV_WRITES | D3D12DDI_FORMAT_SUPPORT_UAV_READS;
		break;
	case DXGI_FORMAT_R16G16B16A16_UNORM:
	case DXGI_FORMAT_R16G16B16A16_SNORM:
	case DXGI_FORMAT_R32G32_FLOAT:
	case DXGI_FORMAT_R32G32_UINT:
	case DXGI_FORMAT_R32G32_SINT:
	case DXGI_FORMAT_R10G10B10A2_UNORM:
	case DXGI_FORMAT_R10G10B10A2_UINT:
	case DXGI_FORMAT_R11G11B10_FLOAT:
	case DXGI_FORMAT_R8G8B8A8_SNORM:
	case DXGI_FORMAT_R16G16_FLOAT:
	case DXGI_FORMAT_R16G16_UNORM:
	case DXGI_FORMAT_R16G16_UINT:
	case DXGI_FORMAT_R16G16_SNORM:
	case DXGI_FORMAT_R16G16_SINT:
	case DXGI_FORMAT_R8G8_UNORM:
	case DXGI_FORMAT_R8G8_UINT:
	case DXGI_FORMAT_R8G8_SNORM:
	case DXGI_FORMAT_R8G8_SINT:
	case DXGI_FORMAT_R16_UNORM:
	case DXGI_FORMAT_R16_SNORM:
	case DXGI_FORMAT_R8_SNORM:
	case DXGI_FORMAT_B8G8R8A8_UNORM:
		c |= D3D12DDI_FORMAT_SUPPORT_UAV_WRITES;
		break;
	default:
		break;
	}
	*caps = c;
}

static void APIENTRY check_msaa12(D3D12DDI_HDEVICE h, DXGI_FORMAT format, UINT samples,
				  D3D12DDI_MULTISAMPLE_QUALITY_LEVEL_FLAGS flags, UINT *levels)
{
	UNREFERENCED_PARAMETER(h);
	if (!levels)
		return;
	if (flags & D3D12DDI_MULTISAMPLE_QUALITY_LEVEL_FLAG_TILED_RESOURCE) {
		*levels = 0;
		return;
	}
	*levels = (samples == 1 || umd_multisamples(format, samples)) ? 1 : 0;
}

static UINT APIENTRY get_implicit_phys_adapter_mask12(D3D12DDI_HDEVICE h)
{
	UNREFERENCED_PARAMETER(h);
	return 1;
}

static UINT APIENTRY get_present_priv_size12(D3D12DDI_HDEVICE h, const D3D12DDIARG_PRESENT_0001 *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return 0;
}

static void APIENTRY query_node_map12(D3D12DDI_HDEVICE h, UINT count, UINT *map)
{
	UINT i;

	UNREFERENCED_PARAMETER(h);
	for (i = 0; i < count && map; i++)
		map[i] = 0;
}

static HRESULT APIENTRY retrieve_shader_comment12(D3D12DDI_HDEVICE h, D3D12DDI_HPIPELINESTATE pso,
						  WCHAR *buf, SIZE_T *chars)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(pso);
	UNREFERENCED_PARAMETER(buf);
	if (chars)
		*chars = 0;
	return E_NOTIMPL;
}

// --- Fences ---

static SIZE_T APIENTRY calc_fence_size12(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATE_FENCE *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return sizeof(UMD12_FENCE);
}

static HRESULT APIENTRY create_fence12(D3D12DDI_HDEVICE h, D3D12DDI_HFENCE hf,
				       const D3D12DDIARG_CREATE_FENCE *args)
{
	UMD12_FENCE *f = hf.pDrvPrivate;

	UNREFERENCED_PARAMETER(h);
	if (!f || !args || !args->FenceCount || !args->Fences)
		return umd12_ret("CreateFence", E_INVALIDARG);
	umd_zero(f, sizeof(*f));
	f->ddi = args->Fences[0];
	return S_OK;
}

static void APIENTRY destroy_fence12(D3D12DDI_HDEVICE h, D3D12DDI_HFENCE hf)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(hf);
}

// --- Command Queues ---

static SIZE_T APIENTRY calc_queue_size12(D3D12DDI_HDEVICE h,
					 const D3D12DDIARG_CREATECOMMANDQUEUE_0001 *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return sizeof(UMD12_COMMAND_QUEUE);
}

HRESULT APIENTRY umd12_create_queue(D3D12DDI_HDEVICE h,
				       const D3D12DDIARG_CREATECOMMANDQUEUE_0001 *args)
{
	UMD12_DEVICE *dev = dev_of(h);
	UMD12_COMMAND_QUEUE *q;
	D3D12_COMMAND_QUEUE_DESC desc;
	D3DDDICB_CREATECONTEXTVIRTUAL ctx;
	HRESULT hr;

	if (!args || !args->hDrvCommandQueue.pDrvPrivate)
		return umd12_ret("CreateCommandQueue", E_INVALIDARG);
	q = args->hDrvCommandQueue.pDrvPrivate;
	umd_zero(q, sizeof(*q));
	q->dev = dev;
	q->runtime = args->hRTCommandQueue;

	umd_zero(&desc, sizeof(desc));
	desc.Type = umd12_cl_type(D3D12DDI_COMMAND_LIST_TYPE_DIRECT, args->QueueFlags);
	q->type = desc.Type;
	desc.NodeMask = args->NodeMask ? args->NodeMask : 1;
	hr = ID3D12Device_CreateCommandQueue(dev->inner, &desc, &IID_ID3D12CommandQueue,
					     (void **)&q->inner);
	if (FAILED(hr))
		return umd12_error(dev, hr, "umd12 CreateCommandQueue inner failed");

	hr = ID3D12Device_CreateFence(dev->inner, 0, D3D12_FENCE_FLAG_NONE, &IID_ID3D12Fence,
				      (void **)&q->internal_fence);
	if (FAILED(hr)) {
		ID3D12CommandQueue_Release(q->inner);
		q->inner = NULL;
		return umd12_error(dev, hr, "umd12 CreateCommandQueue fence failed");
	}
	q->internal_event = CreateEventW(NULL, FALSE, FALSE, NULL);
	if (!q->internal_event) {
		ID3D12Fence_Release(q->internal_fence);
		ID3D12CommandQueue_Release(q->inner);
		q->internal_fence = NULL;
		q->inner = NULL;
		return umd12_ret("CreateCommandQueue", E_OUTOFMEMORY);
	}

	if (dev->core && dev->core->pfnCreateContextVirtualCb) {
		umd_zero(&ctx, sizeof(ctx));
		ctx.NodeOrdinal = 0;
		ctx.EngineAffinity = 1;
		hr = dev->core->pfnCreateContextVirtualCb(args->hRTCommandQueue, &ctx);
		if (SUCCEEDED(hr))
			q->kernel_ctx = ctx.hContext;
		else
			umd_log("umd12 CreateContextVirtualCb failed", (ULONG)hr);
	}
	umd12_async_queue_start(q);
	dev->last_queue = q;
	umd_log("umd12 CreateCommandQueue type", (ULONG64)desc.Type);
	return S_OK;
}

static void APIENTRY destroy_queue12(D3D12DDI_HDEVICE h, D3D12DDI_HCOMMANDQUEUE hq)
{
	UMD12_DEVICE *dev = dev_of(h);
	UMD12_COMMAND_QUEUE *q = hq.pDrvPrivate;

	if (!q)
		return;
	umd12_queue_drain(q);
	umd12_q_write_release_all(q);
	umd12_async_queue_stop(q);
	umd_frame_cap_end(&q->frame_cap);
	for (UINT i = 0; i < UMD12_OWN_SLOTS; i++)
		if (q->overlay[i].upload)
			ID3D12Resource_Release(q->overlay[i].upload);
	if (q->tiles)
		umd12_tiles_queue_free(q);
	if (dev && dev->last_queue == q)
		dev->last_queue = NULL;
	if (q->kernel_ctx && dev && dev->core && dev->core->pfnDestroyContextCb) {
		D3DDDICB_DESTROYCONTEXT dc;

		umd_zero(&dc, sizeof(dc));
		dc.hContext = q->kernel_ctx;
		dev->core->pfnDestroyContextCb(q->runtime, &dc);
		q->kernel_ctx = NULL;
	}
	if (q->internal_event) {
		CloseHandle(q->internal_event);
		q->internal_event = NULL;
	}
	if (q->internal_fence) {
		ID3D12Fence_Release(q->internal_fence);
		q->internal_fence = NULL;
	}
	if (q->inner) {
		ID3D12CommandQueue_Release(q->inner);
		q->inner = NULL;
	}
}

// --- Command Allocators ---

static SIZE_T APIENTRY calc_alloc_size12(D3D12DDI_HDEVICE h,
					 const D3D12DDIARG_CREATECOMMANDALLOCATOR *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return sizeof(UMD12_COMMAND_ALLOCATOR);
}

static HRESULT APIENTRY create_alloc12(D3D12DDI_HDEVICE h,
				       const D3D12DDIARG_CREATECOMMANDALLOCATOR *args)
{
	UMD12_DEVICE *dev = dev_of(h);
	UMD12_COMMAND_ALLOCATOR *ca;
	D3D12_COMMAND_LIST_TYPE type;
	HRESULT hr;

	if (!args || !args->hDrvCommandAllocator.pDrvPrivate)
		return umd12_ret("CreateCommandAllocator", E_INVALIDARG);
	ca = args->hDrvCommandAllocator.pDrvPrivate;
	umd_zero(ca, sizeof(*ca));
	type = umd12_cl_type(args->Type, args->QueueFlags);
	ca->type = type;
	hr = ID3D12Device_CreateCommandAllocator(dev->inner, type, &IID_ID3D12CommandAllocator,
						 (void **)&ca->inner);
	if (FAILED(hr))
		return umd12_error(dev, hr, "umd12 CreateCommandAllocator failed");
	return S_OK;
}

static void APIENTRY destroy_alloc12(D3D12DDI_HDEVICE h, D3D12DDI_HCOMMANDALLOCATOR hca)
{
	UMD12_COMMAND_ALLOCATOR *ca = hca.pDrvPrivate;

	UNREFERENCED_PARAMETER(h);
	if (ca && ca->inner) {
		ID3D12CommandAllocator_Release(ca->inner);
		ca->inner = NULL;
	}
}

static void APIENTRY reset_alloc12(D3D12DDI_HCOMMANDALLOCATOR hca)
{
	UMD12_COMMAND_ALLOCATOR *ca = hca.pDrvPrivate;

	if (ca && ca->inner)
		ID3D12CommandAllocator_Reset(ca->inner);
}

// --- Descriptor Heaps & Views ---

static SIZE_T APIENTRY calc_descheap_size12(D3D12DDI_HDEVICE h,
					     const D3D12DDIARG_CREATE_DESCRIPTOR_HEAP_0001 *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return sizeof(UMD12_DESCRIPTOR_HEAP);
}

static HRESULT APIENTRY create_descheap12(D3D12DDI_HDEVICE h,
					  const D3D12DDIARG_CREATE_DESCRIPTOR_HEAP_0001 *args,
					  D3D12DDI_HDESCRIPTORHEAP hdh)
{
	UMD12_DEVICE *dev = dev_of(h);
	UMD12_DESCRIPTOR_HEAP *dh = hdh.pDrvPrivate;
	D3D12_DESCRIPTOR_HEAP_DESC d;
	HRESULT hr;

	if (!dh || !args)
		return umd12_ret("CreateDescriptorHeap", E_INVALIDARG);
	umd_zero(dh, sizeof(*dh));
	d.Type = (D3D12_DESCRIPTOR_HEAP_TYPE)args->Type;
	d.NumDescriptors = args->NumDescriptors;
	d.Flags = (D3D12_DESCRIPTOR_HEAP_FLAGS)(args->Flags & D3D12DDI_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE
						? D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE : D3D12_DESCRIPTOR_HEAP_FLAG_NONE);
	d.NodeMask = args->NodeMask ? args->NodeMask : 1;
	hr = ID3D12Device_CreateDescriptorHeap(dev->inner, &d, &IID_ID3D12DescriptorHeap,
					       (void **)&dh->inner);
	umd_logf("umd12 CreateDescriptorHeap type %u count %u flags %x hr=%x", (ULONG64)d.Type,
		 (ULONG64)d.NumDescriptors, (ULONG64)args->Flags, (ULONG64)(ULONG)hr);
	if (FAILED(hr))
		return umd12_error(dev, hr, "umd12 CreateDescriptorHeap failed");
	dh->type = d.Type;
	dh->increment = ID3D12Device_GetDescriptorHandleIncrementSize(dev->inner, d.Type);
	ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(dh->inner, &dh->cpu_start);
	ID3D12DescriptorHeap_GetGPUDescriptorHandleForHeapStart(dh->inner, &dh->gpu_start);
	umd12_views_heap_made(dh, d.NumDescriptors, (d.Flags & D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE) != 0);
	return S_OK;
}

static void APIENTRY destroy_descheap12(D3D12DDI_HDEVICE h, D3D12DDI_HDESCRIPTORHEAP hdh)
{
	UMD12_DESCRIPTOR_HEAP *dh = hdh.pDrvPrivate;

	UNREFERENCED_PARAMETER(h);
	umd12_views_heap_gone(dh);
	if (dh && dh->inner) {
		ID3D12DescriptorHeap_Release(dh->inner);
		dh->inner = NULL;
	}
}

static UINT APIENTRY get_desc_size12(D3D12DDI_HDEVICE h, D3D12DDI_DESCRIPTOR_HEAP_TYPE type)
{
	UMD12_DEVICE *dev = dev_of(h);

	return ID3D12Device_GetDescriptorHandleIncrementSize(dev->inner,
							     (D3D12_DESCRIPTOR_HEAP_TYPE)type);
}

static D3D12DDI_CPU_DESCRIPTOR_HANDLE APIENTRY get_cpu_heap_start12(D3D12DDI_HDEVICE h,
								    D3D12DDI_HDESCRIPTORHEAP hdh)
{
	UMD12_DESCRIPTOR_HEAP *dh = hdh.pDrvPrivate;
	D3D12DDI_CPU_DESCRIPTOR_HANDLE r = { 0 };

	UNREFERENCED_PARAMETER(h);
	if (dh)
		r.ptr = (SIZE_T)dh->cpu_start.ptr;
	return r;
}

static D3D12DDI_GPU_DESCRIPTOR_HANDLE APIENTRY get_gpu_heap_start12(D3D12DDI_HDEVICE h,
								    D3D12DDI_HDESCRIPTORHEAP hdh)
{
	UMD12_DESCRIPTOR_HEAP *dh = hdh.pDrvPrivate;
	D3D12DDI_GPU_DESCRIPTOR_HANDLE r = { 0 };

	UNREFERENCED_PARAMETER(h);
	if (dh)
		r.ptr = (UINT64)dh->gpu_start.ptr;
	return r;
}

static void APIENTRY create_cbv12(D3D12DDI_HDEVICE h, const D3D12DDI_CONSTANT_BUFFER_VIEW_DESC *args,
				  D3D12DDI_CPU_DESCRIPTOR_HANDLE dst)
{
	UMD12_DEVICE *dev = dev_of(h);
	D3D12_CONSTANT_BUFFER_VIEW_DESC d;
	D3D12_CPU_DESCRIPTOR_HANDLE hdst = { dst.ptr };

	d.BufferLocation = args ? args->BufferLocation : 0;
	d.SizeInBytes = args ? args->SizeInBytes : 0;
	ID3D12Device_CreateConstantBufferView(dev->inner, args ? &d : NULL, hdst);
	umd12_views_set((SIZE_T)dst.ptr, UMD12_VIEW_OTHER, NULL, 0, 0, 0);
}

static void APIENTRY create_srv12(D3D12DDI_HDEVICE h,
				  const D3D12DDIARG_CREATE_SHADER_RESOURCE_VIEW_0002 *args,
				  D3D12DDI_CPU_DESCRIPTOR_HANDLE dst)
{
	UMD12_DEVICE *dev = dev_of(h);
	UMD12_RESOURCE *r;
	D3D12_SHADER_RESOURCE_VIEW_DESC d;
	D3D12_CPU_DESCRIPTOR_HANDLE hdst = { dst.ptr };

	if (!args)
		return;
	r = args->hDrvResource.pDrvPrivate;
	umd_zero(&d, sizeof(d));
	d.Format = args->Format;
	d.Shader4ComponentMapping = args->Shader4ComponentMapping;
	switch (args->ResourceDimension) {
	case D3D12DDI_RD_BUFFER:
		d.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
		d.Buffer.FirstElement = args->Buffer.FirstElement;
		d.Buffer.NumElements = args->Buffer.NumElements;
		d.Buffer.StructureByteStride = args->Buffer.StructureByteStride;
		d.Buffer.Flags = (D3D12_BUFFER_SRV_FLAGS)args->Buffer.Flags;
		break;
	case D3D12DDI_RD_TEXTURE1D:
		if (args->Tex1D.ArraySize > 1 || args->Tex1D.FirstArraySlice > 0) {
			d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE1DARRAY;
			d.Texture1DArray.MostDetailedMip = args->Tex1D.MostDetailedMip;
			d.Texture1DArray.MipLevels = args->Tex1D.MipLevels;
			d.Texture1DArray.FirstArraySlice = args->Tex1D.FirstArraySlice;
			d.Texture1DArray.ArraySize = args->Tex1D.ArraySize;
			d.Texture1DArray.ResourceMinLODClamp = args->Tex1D.ResourceMinLODClamp;
		} else {
			d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE1D;
			d.Texture1D.MostDetailedMip = args->Tex1D.MostDetailedMip;
			d.Texture1D.MipLevels = args->Tex1D.MipLevels;
			d.Texture1D.ResourceMinLODClamp = args->Tex1D.ResourceMinLODClamp;
		}
		break;
	case D3D12DDI_RD_TEXTURE2D:
		if (r && r->desc.SampleDesc.Count > 1) {
			if (args->Tex2D.ArraySize > 1 || args->Tex2D.FirstArraySlice > 0) {
				d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2DMSARRAY;
				d.Texture2DMSArray.FirstArraySlice = args->Tex2D.FirstArraySlice;
				d.Texture2DMSArray.ArraySize = args->Tex2D.ArraySize;
			} else {
				d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2DMS;
			}
		} else if (args->Tex2D.ArraySize > 1 || args->Tex2D.FirstArraySlice > 0) {
			d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2DARRAY;
			d.Texture2DArray.MostDetailedMip = args->Tex2D.MostDetailedMip;
			d.Texture2DArray.MipLevels = args->Tex2D.MipLevels;
			d.Texture2DArray.FirstArraySlice = args->Tex2D.FirstArraySlice;
			d.Texture2DArray.ArraySize = args->Tex2D.ArraySize;
			d.Texture2DArray.PlaneSlice = args->Tex2D.PlaneSlice;
			d.Texture2DArray.ResourceMinLODClamp = args->Tex2D.ResourceMinLODClamp;
		} else {
			// The DDI does not say whether the application asked for a
			// Texture2D or a one-slice Texture2DArray view; Metal's
			// texture types differ. Counted where it matters: a view of
			// an array resource made as a plain 2D view.
			if (r && r->desc.DepthOrArraySize > 1) {
				umd12_count(UMD12_ST_VIEW_ONE_SLICE, 1);
				umd12_first(UMD12_ST_VIEW_ONE_SLICE, "SRV made 2D of an array resource: slices, format",
					    r->desc.DepthOrArraySize, args->Format);
			}
			d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
			d.Texture2D.MostDetailedMip = args->Tex2D.MostDetailedMip;
			d.Texture2D.MipLevels = args->Tex2D.MipLevels;
			d.Texture2D.PlaneSlice = args->Tex2D.PlaneSlice;
			d.Texture2D.ResourceMinLODClamp = args->Tex2D.ResourceMinLODClamp;
		}
		break;
	case D3D12DDI_RD_TEXTURE3D:
		d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE3D;
		d.Texture3D.MostDetailedMip = args->Tex3D.MostDetailedMip;
		d.Texture3D.MipLevels = args->Tex3D.MipLevels;
		d.Texture3D.ResourceMinLODClamp = args->Tex3D.ResourceMinLODClamp;
		break;
	case D3D12DDI_RD_TEXTURECUBE:
		if (args->TexCube.NumCubes > 1 || args->TexCube.First2DArrayFace > 0) {
			d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURECUBEARRAY;
			d.TextureCubeArray.MostDetailedMip = args->TexCube.MostDetailedMip;
			d.TextureCubeArray.MipLevels = args->TexCube.MipLevels;
			d.TextureCubeArray.First2DArrayFace = args->TexCube.First2DArrayFace;
			d.TextureCubeArray.NumCubes = args->TexCube.NumCubes;
			d.TextureCubeArray.ResourceMinLODClamp = args->TexCube.ResourceMinLODClamp;
		} else {
			d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURECUBE;
			d.TextureCube.MostDetailedMip = args->TexCube.MostDetailedMip;
			d.TextureCube.MipLevels = args->TexCube.MipLevels;
			d.TextureCube.ResourceMinLODClamp = args->TexCube.ResourceMinLODClamp;
		}
		break;
	default:
		return;
	}
	ID3D12Device_CreateShaderResourceView(dev->inner, r ? r->inner : NULL, &d, hdst);
	umd12_views_set((SIZE_T)dst.ptr, UMD12_VIEW_SRV, r, args->Format,
			args->ResourceDimension == D3D12DDI_RD_TEXTURE2D ? args->Tex2D.MostDetailedMip : 0,
			args->ResourceDimension == D3D12DDI_RD_TEXTURE2D ? args->Tex2D.FirstArraySlice : 0);
}

static void APIENTRY create_uav12(D3D12DDI_HDEVICE h,
				  const D3D12DDIARG_CREATE_UNORDERED_ACCESS_VIEW_0002 *args,
				  D3D12DDI_CPU_DESCRIPTOR_HANDLE dst)
{
	UMD12_DEVICE *dev = dev_of(h);
	UMD12_RESOURCE *r, *ctr = NULL;
	D3D12_UNORDERED_ACCESS_VIEW_DESC d;
	D3D12_CPU_DESCRIPTOR_HANDLE hdst = { dst.ptr };

	if (!args)
		return;
	r = args->hDrvResource.pDrvPrivate;
	umd_zero(&d, sizeof(d));
	d.Format = args->Format;
	switch (args->ResourceDimension) {
	case D3D12DDI_RD_BUFFER:
		ctr = args->Buffer.hDrvCounterResource.pDrvPrivate;
		d.ViewDimension = D3D12_UAV_DIMENSION_BUFFER;
		d.Buffer.FirstElement = args->Buffer.FirstElement;
		d.Buffer.NumElements = args->Buffer.NumElements;
		d.Buffer.StructureByteStride = args->Buffer.StructureByteStride;
		d.Buffer.CounterOffsetInBytes = args->Buffer.CounterOffsetInBytes;
		d.Buffer.Flags = (D3D12_BUFFER_UAV_FLAGS)args->Buffer.Flags;
		break;
	case D3D12DDI_RD_TEXTURE1D:
		if (args->Tex1D.ArraySize > 1 || args->Tex1D.FirstArraySlice > 0) {
			d.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE1DARRAY;
			d.Texture1DArray.MipSlice = args->Tex1D.MipSlice;
			d.Texture1DArray.FirstArraySlice = args->Tex1D.FirstArraySlice;
			d.Texture1DArray.ArraySize = args->Tex1D.ArraySize;
		} else {
			d.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE1D;
			d.Texture1D.MipSlice = args->Tex1D.MipSlice;
		}
		break;
	case D3D12DDI_RD_TEXTURE2D:
		if (args->Tex2D.ArraySize > 1 || args->Tex2D.FirstArraySlice > 0) {
			d.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2DARRAY;
			d.Texture2DArray.MipSlice = args->Tex2D.MipSlice;
			d.Texture2DArray.FirstArraySlice = args->Tex2D.FirstArraySlice;
			d.Texture2DArray.ArraySize = args->Tex2D.ArraySize;
			d.Texture2DArray.PlaneSlice = args->Tex2D.PlaneSlice;
		} else {
			if (r && r->desc.DepthOrArraySize > 1) {
				umd12_count(UMD12_ST_VIEW_ONE_SLICE, 1);
				umd12_first(UMD12_ST_VIEW_ONE_SLICE, "UAV made 2D of an array resource: slices, format",
					    r->desc.DepthOrArraySize, args->Format);
			}
			d.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
			d.Texture2D.MipSlice = args->Tex2D.MipSlice;
			d.Texture2D.PlaneSlice = args->Tex2D.PlaneSlice;
		}
		break;
	case D3D12DDI_RD_TEXTURE3D:
		d.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE3D;
		d.Texture3D.MipSlice = args->Tex3D.MipSlice;
		d.Texture3D.FirstWSlice = args->Tex3D.FirstW;
		d.Texture3D.WSize = args->Tex3D.WSize;
		break;
	default:
		return;
	}
	ID3D12Device_CreateUnorderedAccessView(dev->inner, r ? r->inner : NULL,
					       ctr ? ctr->inner : NULL, &d, hdst);
	umd12_views_set((SIZE_T)dst.ptr, UMD12_VIEW_UAV, r, args->Format,
			args->ResourceDimension == D3D12DDI_RD_TEXTURE2D ? args->Tex2D.MipSlice : 0, 0);
}

static void APIENTRY create_rtv12(D3D12DDI_HDEVICE h,
				  const D3D12DDIARG_CREATE_RENDER_TARGET_VIEW_0002 *args,
				  D3D12DDI_CPU_DESCRIPTOR_HANDLE dst)
{
	UMD12_DEVICE *dev = dev_of(h);
	UMD12_RESOURCE *r;
	D3D12_RENDER_TARGET_VIEW_DESC d;
	D3D12_CPU_DESCRIPTOR_HANDLE hdst = { dst.ptr };

	if (!args)
		return;
	r = args->hDrvResource.pDrvPrivate;
	umd_zero(&d, sizeof(d));
	d.Format = args->Format;
	switch (args->ResourceDimension) {
	case D3D12DDI_RD_BUFFER:
		d.ViewDimension = D3D12_RTV_DIMENSION_BUFFER;
		d.Buffer.FirstElement = args->Buffer.FirstElement;
		d.Buffer.NumElements = args->Buffer.NumElements;
		break;
	case D3D12DDI_RD_TEXTURE1D:
		if (args->Tex1D.ArraySize > 1 || args->Tex1D.FirstArraySlice > 0) {
			d.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE1DARRAY;
			d.Texture1DArray.MipSlice = args->Tex1D.MipSlice;
			d.Texture1DArray.FirstArraySlice = args->Tex1D.FirstArraySlice;
			d.Texture1DArray.ArraySize = args->Tex1D.ArraySize;
		} else {
			d.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE1D;
			d.Texture1D.MipSlice = args->Tex1D.MipSlice;
		}
		break;
	case D3D12DDI_RD_TEXTURE2D:
		if (r && r->desc.SampleDesc.Count > 1) {
			if (args->Tex2D.ArraySize > 1 || args->Tex2D.FirstArraySlice > 0) {
				d.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2DMSARRAY;
				d.Texture2DMSArray.FirstArraySlice = args->Tex2D.FirstArraySlice;
				d.Texture2DMSArray.ArraySize = args->Tex2D.ArraySize;
			} else {
				d.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2DMS;
			}
		} else if (args->Tex2D.ArraySize > 1 || args->Tex2D.FirstArraySlice > 0) {
			d.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2DARRAY;
			d.Texture2DArray.MipSlice = args->Tex2D.MipSlice;
			d.Texture2DArray.FirstArraySlice = args->Tex2D.FirstArraySlice;
			d.Texture2DArray.ArraySize = args->Tex2D.ArraySize;
			d.Texture2DArray.PlaneSlice = args->Tex2D.PlaneSlice;
		} else {
			d.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2D;
			d.Texture2D.MipSlice = args->Tex2D.MipSlice;
			d.Texture2D.PlaneSlice = args->Tex2D.PlaneSlice;
		}
		break;
	case D3D12DDI_RD_TEXTURE3D:
		d.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE3D;
		d.Texture3D.MipSlice = args->Tex3D.MipSlice;
		d.Texture3D.FirstWSlice = args->Tex3D.FirstW;
		d.Texture3D.WSize = args->Tex3D.WSize;
		break;
	default:
		return;
	}
	ID3D12Device_CreateRenderTargetView(dev->inner, r ? r->inner : NULL, &d, hdst);
	umd12_surf_rtv_set(dev, (SIZE_T)dst.ptr, r ? r->surface_token : 0);
	umd12_views_set((SIZE_T)dst.ptr, UMD12_VIEW_RTV, r, args->Format,
			args->ResourceDimension == D3D12DDI_RD_TEXTURE2D ? args->Tex2D.MipSlice : 0,
			args->ResourceDimension == D3D12DDI_RD_TEXTURE2D ? args->Tex2D.FirstArraySlice : 0);
}

static void APIENTRY create_dsv12(D3D12DDI_HDEVICE h,
				  const D3D12DDIARG_CREATE_DEPTH_STENCIL_VIEW *args,
				  D3D12DDI_CPU_DESCRIPTOR_HANDLE dst)
{
	UMD12_DEVICE *dev = dev_of(h);
	UMD12_RESOURCE *r;
	D3D12_DEPTH_STENCIL_VIEW_DESC d;
	D3D12_CPU_DESCRIPTOR_HANDLE hdst = { dst.ptr };

	if (!args)
		return;
	r = args->hDrvResource.pDrvPrivate;
	umd_zero(&d, sizeof(d));
	d.Format = args->Format;
	d.Flags = (D3D12_DSV_FLAGS)args->Flags;
	switch (args->ResourceDimension) {
	case D3D12DDI_RD_TEXTURE1D:
		if (args->Tex1D.ArraySize > 1 || args->Tex1D.FirstArraySlice > 0) {
			d.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE1DARRAY;
			d.Texture1DArray.MipSlice = args->Tex1D.MipSlice;
			d.Texture1DArray.FirstArraySlice = args->Tex1D.FirstArraySlice;
			d.Texture1DArray.ArraySize = args->Tex1D.ArraySize;
		} else {
			d.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE1D;
			d.Texture1D.MipSlice = args->Tex1D.MipSlice;
		}
		break;
	case D3D12DDI_RD_TEXTURE2D:
		if (r && r->desc.SampleDesc.Count > 1) {
			if (args->Tex2D.ArraySize > 1 || args->Tex2D.FirstArraySlice > 0) {
				d.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE2DMSARRAY;
				d.Texture2DMSArray.FirstArraySlice = args->Tex2D.FirstArraySlice;
				d.Texture2DMSArray.ArraySize = args->Tex2D.ArraySize;
			} else {
				d.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE2DMS;
			}
		} else if (args->Tex2D.ArraySize > 1 || args->Tex2D.FirstArraySlice > 0) {
			d.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE2DARRAY;
			d.Texture2DArray.MipSlice = args->Tex2D.MipSlice;
			d.Texture2DArray.FirstArraySlice = args->Tex2D.FirstArraySlice;
			d.Texture2DArray.ArraySize = args->Tex2D.ArraySize;
		} else {
			d.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE2D;
			d.Texture2D.MipSlice = args->Tex2D.MipSlice;
		}
		break;
	default:
		return;
	}
	ID3D12Device_CreateDepthStencilView(dev->inner, r ? r->inner : NULL, &d, hdst);
	umd12_views_set((SIZE_T)dst.ptr, UMD12_VIEW_DSV, r, args->Format,
			args->ResourceDimension == D3D12DDI_RD_TEXTURE2D ? args->Tex2D.MipSlice : 0,
			args->ResourceDimension == D3D12DDI_RD_TEXTURE2D ? args->Tex2D.FirstArraySlice : 0);
}

static void APIENTRY create_sampler12(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATE_SAMPLER *args,
				      D3D12DDI_CPU_DESCRIPTOR_HANDLE dst)
{
	UMD12_DEVICE *dev = dev_of(h);
	D3D12_SAMPLER_DESC d;
	D3D12_CPU_DESCRIPTOR_HANDLE hdst = { dst.ptr };

	if (!args || !args->pSamplerDesc)
		return;
	d.Filter = (D3D12_FILTER)args->pSamplerDesc->Filter;
	d.AddressU = (D3D12_TEXTURE_ADDRESS_MODE)args->pSamplerDesc->AddressU;
	d.AddressV = (D3D12_TEXTURE_ADDRESS_MODE)args->pSamplerDesc->AddressV;
	d.AddressW = (D3D12_TEXTURE_ADDRESS_MODE)args->pSamplerDesc->AddressW;
	d.MipLODBias = args->pSamplerDesc->MipLODBias;
	d.MaxAnisotropy = args->pSamplerDesc->MaxAnisotropy;
	d.ComparisonFunc = (D3D12_COMPARISON_FUNC)args->pSamplerDesc->ComparisonFunc;
	umd_copy(d.BorderColor, args->pSamplerDesc->BorderColor, sizeof(d.BorderColor));
	d.MinLOD = args->pSamplerDesc->MinLOD;
	d.MaxLOD = args->pSamplerDesc->MaxLOD;
	ID3D12Device_CreateSampler(dev->inner, &d, hdst);
	umd12_views_set((SIZE_T)dst.ptr, UMD12_VIEW_OTHER, NULL, 0, 0, 0);
}

static void APIENTRY copy_descriptors12(D3D12DDI_HDEVICE h, UINT num_dst,
					  const D3D12DDI_CPU_DESCRIPTOR_HANDLE *dst_starts,
					  const UINT *dst_sizes, UINT num_src,
					  const D3D12DDI_CPU_DESCRIPTOR_HANDLE *src_starts,
					  const UINT *src_sizes, D3D12DDI_DESCRIPTOR_HEAP_TYPE type)
{
	UMD12_DEVICE *dev = dev_of(h);

	_Static_assert(sizeof(D3D12DDI_CPU_DESCRIPTOR_HANDLE) == sizeof(D3D12_CPU_DESCRIPTOR_HANDLE),
		       "CPU descriptor handle size mismatch");
	umd12_count(UMD12_ST_DESC_COPY_CALLS, 1);
	if (umd12_stats_on) {
		UINT i, n = 0;

		for (i = 0; i < num_dst; i++)
			n += dst_sizes ? dst_sizes[i] : 1;
		umd12_count(UMD12_ST_DESC_COPIED, n);
	}
	umd12_first(UMD12_ST_DESC_COPY_CALLS, "CopyDescriptors ranges, type", num_dst, type);
	ID3D12Device_CopyDescriptors(dev->inner, num_dst,
				     (const D3D12_CPU_DESCRIPTOR_HANDLE *)dst_starts, dst_sizes,
				     num_src, (const D3D12_CPU_DESCRIPTOR_HANDLE *)src_starts,
				     src_sizes, (D3D12_DESCRIPTOR_HEAP_TYPE)type);
	if (umd12_views_on)
		umd12_views_copy_ranges(num_dst, dst_starts, dst_sizes, num_src, src_starts, src_sizes);
}

static void APIENTRY copy_descriptors_simple12(D3D12DDI_HDEVICE h, UINT count,
						 D3D12DDI_CPU_DESCRIPTOR_HANDLE dst,
						 D3D12DDI_CPU_DESCRIPTOR_HANDLE src,
						 D3D12DDI_DESCRIPTOR_HEAP_TYPE type)
{
	UMD12_DEVICE *dev = dev_of(h);
	D3D12_CPU_DESCRIPTOR_HANDLE hdst = { dst.ptr };
	D3D12_CPU_DESCRIPTOR_HANDLE hsrc = { src.ptr };

	umd12_count(UMD12_ST_DESC_COPY_CALLS, 1);
	umd12_count(UMD12_ST_DESC_COPIED, count);
	ID3D12Device_CopyDescriptorsSimple(dev->inner, count, hdst, hsrc,
					   (D3D12_DESCRIPTOR_HEAP_TYPE)type);
	if (type == D3D12DDI_DESCRIPTOR_HEAP_TYPE_RTV)
		umd12_surf_rtv_copy_simple(dev, (SIZE_T)dst.ptr, (SIZE_T)src.ptr, count);
	umd12_views_copy((SIZE_T)dst.ptr, 0, (SIZE_T)src.ptr, 0, count);
}

// --- Query Heaps & Command Signatures ---

static SIZE_T APIENTRY calc_queryheap_size12(D3D12DDI_HDEVICE h,
					     const D3D12DDIARG_CREATE_QUERY_HEAP_0001 *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return sizeof(UMD12_QUERY_HEAP);
}

static HRESULT APIENTRY create_queryheap12(D3D12DDI_HDEVICE h,
					   const D3D12DDIARG_CREATE_QUERY_HEAP_0001 *args,
					   D3D12DDI_HQUERYHEAP hqh)
{
	UMD12_DEVICE *dev = dev_of(h);
	UMD12_QUERY_HEAP *qh = hqh.pDrvPrivate;
	D3D12_QUERY_HEAP_DESC d;

	if (!qh || !args)
		return umd12_ret("CreateQueryHeap", E_INVALIDARG);
	umd_zero(qh, sizeof(*qh));
	d.Type = (D3D12_QUERY_HEAP_TYPE)args->Type;
	d.Count = args->Count;
	d.NodeMask = args->NodeMask ? args->NodeMask : 1;
	umd_logf("umd12 CreateQueryHeap type %u count %u", (ULONG64)d.Type, (ULONG64)d.Count);
	return umd12_ret("CreateQueryHeap", umd12_query_heap_init(dev, qh, &d));
}

static void APIENTRY destroy_queryheap12(D3D12DDI_HDEVICE h, D3D12DDI_HQUERYHEAP hqh)
{
	UMD12_QUERY_HEAP *qh = hqh.pDrvPrivate;

	UNREFERENCED_PARAMETER(h);
	if (qh && qh->stamps) {
		umd_free(qh->stamps);
		qh->stamps = NULL;
	}
	if (qh && qh->inner) {
		ID3D12QueryHeap_Release(qh->inner);
		qh->inner = NULL;
	}
}

static SIZE_T APIENTRY calc_cmdsig_size12(D3D12DDI_HDEVICE h,
					  const D3D12DDIARG_CREATE_COMMAND_SIGNATURE_0001 *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return sizeof(UMD12_COMMAND_SIGNATURE);
}

static HRESULT APIENTRY create_cmdsig12(D3D12DDI_HDEVICE h,
					const D3D12DDIARG_CREATE_COMMAND_SIGNATURE_0001 *args,
					D3D12DDI_HCOMMANDSIGNATURE hcs)
{
	UMD12_DEVICE *dev = dev_of(h);
	UMD12_COMMAND_SIGNATURE *cs = hcs.pDrvPrivate;
	UMD12_ROOT_SIGNATURE *rs;
	D3D12_COMMAND_SIGNATURE_DESC d;

	if (!cs || !args)
		return umd12_ret("CreateCommandSignature", E_INVALIDARG);
	umd_zero(cs, sizeof(*cs));
	rs = args->hRootSignature.pDrvPrivate;
	d.ByteStride = args->ByteStride;
	d.NumArgumentDescs = args->NumArgumentDescs;
	{
		UINT i;

		umd_logf("umd12 CreateCommandSignature stride %u arguments %u root signature %u",
			 (ULONG64)args->ByteStride, (ULONG64)args->NumArgumentDescs, (ULONG64)(rs != NULL));
		for (i = 0; i < args->NumArgumentDescs && args->pArgumentDescs; i++)
			umd_logf("umd12   argument %u type %u", (ULONG64)i, (ULONG64)args->pArgumentDescs[i].Type);
		// Types 0-2 draw, indexed draw, dispatch; 5-8 root constant and
		// descriptors; 3 and 4 (vertex and index buffer views) are not
		// supported over pvg and the creation fails.
	}
	d.pArgumentDescs = (const D3D12_INDIRECT_ARGUMENT_DESC *)args->pArgumentDescs;
	d.NodeMask = args->NodeMask ? args->NodeMask : 1;
	return umd12_ret("CreateCommandSignature",
			 ID3D12Device_CreateCommandSignature(dev->inner, &d, rs ? rs->inner : NULL,
							     &IID_ID3D12CommandSignature,
							     (void **)&cs->inner));
}

static void APIENTRY destroy_cmdsig12(D3D12DDI_HDEVICE h, D3D12DDI_HCOMMANDSIGNATURE hcs)
{
	UMD12_COMMAND_SIGNATURE *cs = hcs.pDrvPrivate;

	UNREFERENCED_PARAMETER(h);
	if (cs && cs->inner) {
		ID3D12CommandSignature_Release(cs->inner);
		cs->inner = NULL;
	}
}

void umd12_fill_device_core(D3D12DDI_DEVICE_FUNCS_CORE_0022 *f)
{
	f->pfnCheckFormatSupport = check_format_support12;
	f->pfnCheckMultisampleQualityLevels = check_msaa12;
	umd12_fill_tiled_device(f);

	f->pfnCalcPrivateFenceSize = calc_fence_size12;
	f->pfnCreateFence = create_fence12;
	f->pfnDestroyFence = destroy_fence12;

	f->pfnCalcPrivateCommandQueueSize = calc_queue_size12;
	f->pfnCreateCommandQueue = umd12_create_queue;
	f->pfnDestroyCommandQueue = destroy_queue12;

	f->pfnCalcPrivateCommandAllocatorSize = calc_alloc_size12;
	f->pfnCreateCommandAllocator = create_alloc12;
	f->pfnDestroyCommandAllocator = destroy_alloc12;
	f->pfnResetCommandAllocator = reset_alloc12;

	f->pfnCalcPrivateDescriptorHeapSize = calc_descheap_size12;
	f->pfnCreateDescriptorHeap = create_descheap12;
	f->pfnDestroyDescriptorHeap = destroy_descheap12;
	f->pfnGetDescriptorSizeInBytes = get_desc_size12;
	f->pfnGetCPUDescriptorHandleForHeapStart = get_cpu_heap_start12;
	f->pfnGetGPUDescriptorHandleForHeapStart = get_gpu_heap_start12;
	f->pfnCreateShaderResourceView = create_srv12;
	f->pfnCreateConstantBufferView = create_cbv12;
	f->pfnCreateSampler = create_sampler12;
	f->pfnCreateUnorderedAccessView = create_uav12;
	f->pfnCreateRenderTargetView = create_rtv12;
	f->pfnCreateDepthStencilView = create_dsv12;
	f->pfnCopyDescriptors = copy_descriptors12;
	f->pfnCopyDescriptorsSimple = copy_descriptors_simple12;

	f->pfnCalcPrivateQueryHeapSize = calc_queryheap_size12;
	f->pfnCreateQueryHeap = create_queryheap12;
	f->pfnDestroyQueryHeap = destroy_queryheap12;

	f->pfnCalcPrivateCommandSignatureSize = calc_cmdsig_size12;
	f->pfnCreateCommandSignature = create_cmdsig12;
	f->pfnDestroyCommandSignature = destroy_cmdsig12;

	f->pfnGetImplicitPhysicalAdapterMask = get_implicit_phys_adapter_mask12;
	f->pfnGetPresentPrivateDriverDataSize = get_present_priv_size12;
	f->pfnQueryNodeMap = query_node_map12;
	f->pfnRetrieveShaderComment = retrieve_shader_comment12;

	umd12_fill_pipeline_library(f);

	umd12_fill_state_funcs(f);
	umd12_fill_resource_funcs(f);
	umd12_fill_cmdlist_device_funcs(f);
}
