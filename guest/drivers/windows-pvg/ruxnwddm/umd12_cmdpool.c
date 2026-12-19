// SPDX-License-Identifier: MIT
//
// Command pools, command recorders and command lists as DDI 0040 and later
// have them. The application's ID3D12CommandAllocator is a pool here, with
// no list type; a list is created without an allocator, and each
// ID3D12GraphicsCommandList::Reset names a recorder whose target pool the
// list records into. The inner DXMT device keeps the API's model, so a pool
// holds one inner allocator per list type, and a list's inner list is made
// at its first reset.

#include "umd12_trace.h"

static UMD12_DEVICE *dev_of(D3D12DDI_HDEVICE h)
{
	return h.pDrvPrivate;
}

// --- Pools ---

static SIZE_T APIENTRY calc_pool_size(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATE_COMMAND_POOL_0040 *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return sizeof(UMD12_COMMAND_POOL);
}

static HRESULT APIENTRY create_pool(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATE_COMMAND_POOL_0040 *args,
				    D3D12DDI_HCOMMANDPOOL_0040 hpool)
{
	UMD12_COMMAND_POOL *pool = hpool.pDrvPrivate;

	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	if (!pool)
		return umd12_ret("CreateCommandPool", E_INVALIDARG);
	umd_zero(pool, sizeof(*pool));
	return S_OK;
}

static void APIENTRY destroy_pool(D3D12DDI_HDEVICE h, D3D12DDI_HCOMMANDPOOL_0040 hpool)
{
	UMD12_COMMAND_POOL *pool = hpool.pDrvPrivate;
	UINT i;

	UNREFERENCED_PARAMETER(h);
	if (!pool)
		return;
	for (i = 0; i < UMD12_LIST_TYPES; i++) {
		if (pool->by_type[i])
			ID3D12CommandAllocator_Release(pool->by_type[i]);
		pool->by_type[i] = NULL;
	}
}

static void APIENTRY reset_pool(D3D12DDI_HDEVICE h, D3D12DDI_HCOMMANDPOOL_0040 hpool)
{
	UMD12_COMMAND_POOL *pool = hpool.pDrvPrivate;
	UINT i;
	HRESULT first = S_OK;

	if (!pool)
		return;
	for (i = 0; i < UMD12_LIST_TYPES; i++) {
		HRESULT hr;

		if (!pool->by_type[i])
			continue;
		hr = ID3D12CommandAllocator_Reset(pool->by_type[i]);
		if (FAILED(hr)) {
			umd_logf("umd12 FAIL ResetCommandPool type %u hr=%x", (ULONG64)i, (ULONG64)(ULONG)hr);
			if (SUCCEEDED(first))
				first = hr;
		}
	}
	if (FAILED(first))
		umd12_error(dev_of(h), first, "umd12 ResetCommandPool");
}

// The pool's inner allocator for a list type, made on first use.
static HRESULT pool_allocator(UMD12_DEVICE *dev, UMD12_COMMAND_POOL *pool, D3D12_COMMAND_LIST_TYPE type,
			      ID3D12CommandAllocator **out)
{
	ID3D12CommandAllocator *alloc;
	HRESULT hr;

	if (!pool || (UINT)type >= UMD12_LIST_TYPES)
		return E_INVALIDARG;
	alloc = pool->by_type[type];
	if (!alloc) {
		hr = ID3D12Device_CreateCommandAllocator(dev->inner, type, &IID_ID3D12CommandAllocator,
							 (void **)&alloc);
		if (FAILED(hr))
			return umd12_error(dev, hr, "umd12 command pool: CreateCommandAllocator");
		pool->by_type[type] = alloc;
	}
	*out = alloc;
	return S_OK;
}

// --- Recorders ---

static SIZE_T APIENTRY calc_recorder_size(D3D12DDI_HDEVICE h,
					  const D3D12DDIARG_CREATE_COMMAND_RECORDER_0040 *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return sizeof(UMD12_COMMAND_RECORDER);
}

static HRESULT APIENTRY create_recorder(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATE_COMMAND_RECORDER_0040 *args,
					D3D12DDI_HCOMMANDRECORDER_0040 hrec)
{
	UMD12_COMMAND_RECORDER *rec = hrec.pDrvPrivate;

	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	if (!rec)
		return umd12_ret("CreateCommandRecorder", E_INVALIDARG);
	umd_zero(rec, sizeof(*rec));
	return S_OK;
}

static void APIENTRY destroy_recorder(D3D12DDI_HDEVICE h, D3D12DDI_HCOMMANDRECORDER_0040 hrec)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(hrec);
}

static void APIENTRY recorder_set_pool(D3D12DDI_HDEVICE h, D3D12DDI_HCOMMANDRECORDER_0040 hrec,
				       D3D12DDI_HCOMMANDPOOL_0040 hpool)
{
	UMD12_COMMAND_RECORDER *rec = hrec.pDrvPrivate;

	UNREFERENCED_PARAMETER(h);
	if (rec)
		rec->pool = hpool.pDrvPrivate;
}

// --- Command lists ---

static SIZE_T APIENTRY calc_cl_size(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATE_COMMAND_LIST_0040 *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return sizeof(UMD12_COMMAND_LIST);
}

static void set_cl_table(UMD12_COMMAND_LIST *cl)
{
	UMD12_DEVICE *dev = cl->dev;

	if (dev && dev->core && dev->core->pfnSetCommandListDDITableCb && dev->adapter &&
	    dev->adapter->cl_table.handle)
		dev->core->pfnSetCommandListDDITableCb(cl->runtime, dev->adapter->cl_table);
}

// The list is created closed, with no inner list yet: the runtime resets it
// before the first recording.
static HRESULT APIENTRY create_cl(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATE_COMMAND_LIST_0040 *args,
				  D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HRTCOMMANDLIST hrt)
{
	UMD12_COMMAND_LIST *cl = hcl.pDrvPrivate;

	if (!cl || !args)
		return umd12_ret("CreateCommandList", E_INVALIDARG);
	umd_zero(cl, sizeof(*cl));
	cl->dev = dev_of(h);
	cl->runtime = hrt;
	cl->type = umd12_cl_type(args->Type, args->QueueFlags);
	cl->node_mask = args->NodeMask;
	cl->closed = TRUE;
	set_cl_table(cl);
	return S_OK;
}

static void APIENTRY reset_cl(D3D12DDI_HCOMMANDLIST hcl, const D3D12DDIARG_RESETCOMMANDLIST_0040 *args)
{
	UMD12_COMMAND_LIST *cl = hcl.pDrvPrivate;
	UMD12_COMMAND_RECORDER *rec;
	ID3D12CommandAllocator *alloc;
	HRESULT hr;

	if (!cl)
		return;
	rec = args ? args->hDrvCommandRecorder.pDrvPrivate : NULL;
	hr = pool_allocator(cl->dev, rec ? rec->pool : NULL, cl->type, &alloc);
	if (SUCCEEDED(hr)) {
		if (!cl->inner)
			hr = ID3D12Device_CreateCommandList(cl->dev->inner, cl->node_mask, cl->type, alloc, NULL,
							    &IID_ID3D12GraphicsCommandList, (void **)&cl->inner);
		else
			hr = ID3D12GraphicsCommandList_Reset(cl->inner, alloc, NULL);
	}
	if (SUCCEEDED(hr)) {
		// The prior recording and its trace survive a rejected reset.
		cl->has_present = FALSE;
		cl->closed = FALSE;
		cl->write_token_count = 0;
		cl->release_token_count = 0;
		if (umd12_views_on)
			umd12_tr_reset(cl);
		set_cl_table(cl);
		return;
	}
	umd12_ret("ResetCommandList", hr);
	if (cl->dev && cl->dev->core && cl->dev->core->pfnSetCommandListErrorCb)
		cl->dev->core->pfnSetCommandListErrorCb(cl->runtime, hr);
}

void umd12_fill_pools_0080(D3D12DDI_DEVICE_FUNCS_CORE_0080 *f)
{
	f->pfnCalcPrivateCommandPoolSize = calc_pool_size;
	f->pfnCreateCommandPool = create_pool;
	f->pfnDestroyCommandPool = destroy_pool;
	f->pfnResetCommandPool = reset_pool;
	f->pfnCalcPrivateCommandRecorderSize = calc_recorder_size;
	f->pfnCreateCommandRecorder = create_recorder;
	f->pfnDestroyCommandRecorder = destroy_recorder;
	f->pfnCommandRecorderSetCommandPoolAsTarget = recorder_set_pool;
	f->pfnCalcPrivateCommandListSize = calc_cl_size;
	f->pfnCreateCommandList = create_cl;
	f->pfnDestroyCommandList = umd12_destroy_cl;
}

void umd12_fill_reset_0074(D3D12DDI_COMMAND_LIST_FUNCS_3D_0074 *f)
{
	f->pfnResetCommandList = reset_cl;
}
