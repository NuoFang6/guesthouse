// SPDX-License-Identifier: MIT
//
// The DDI 0082 tables: D3D12DDI_DEVICE_FUNCS_CORE_0080 and
// D3D12DDI_COMMAND_LIST_FUNCS_3D_0074, the newest of each at or below 0082
// (shader model 6.6 needs 0082). Both keep the 0022 tables' slots in the
// same places, some with newer argument types, and add slots at the end.
// So the 0022 fill runs first on the same memory, and the slots whose
// types changed are written again here. A newer argument struct that only
// grew at its end is passed to the 0022 function as its older self.
//
// New slots left as logged stubs (umd12_stubs.c), each matched by a cap we
// report as absent: scheduling groups, meta commands, ray tracing state
// objects, sampler feedback, mesh and amplification shaders, depth bounds,
// programmable sample positions, protected sessions, view instancing,
// shading rate, WriteBufferImmediate. ResolveSubresourceRegion is the one
// an application may call regardless; it is logged when first called and
// does nothing.

#include "umd12.h"
#include <stddef.h>

// Each slot the 0022 fill writes must sit where the newer table has it.
#define SAME_SLOT(old, new, field) \
	_Static_assert(offsetof(old, field) == offsetof(new, field), #field " moved")

SAME_SLOT(D3D12DDI_DEVICE_FUNCS_CORE_0022, D3D12DDI_DEVICE_FUNCS_CORE_0080, pfnCreateVertexShader);
SAME_SLOT(D3D12DDI_DEVICE_FUNCS_CORE_0022, D3D12DDI_DEVICE_FUNCS_CORE_0080, pfnCreatePipelineState);
SAME_SLOT(D3D12DDI_DEVICE_FUNCS_CORE_0022, D3D12DDI_DEVICE_FUNCS_CORE_0080, pfnCreateCommandList);
SAME_SLOT(D3D12DDI_DEVICE_FUNCS_CORE_0022, D3D12DDI_DEVICE_FUNCS_CORE_0080, pfnCreateHeapAndResource);
SAME_SLOT(D3D12DDI_DEVICE_FUNCS_CORE_0022, D3D12DDI_DEVICE_FUNCS_CORE_0080, pfnCheckResourceAllocationInfo);
SAME_SLOT(D3D12DDI_DEVICE_FUNCS_CORE_0022, D3D12DDI_DEVICE_FUNCS_CORE_0080, pfnRetrieveShaderComment);
SAME_SLOT(D3D12DDI_COMMAND_LIST_FUNCS_3D_0022, D3D12DDI_COMMAND_LIST_FUNCS_3D_0074, pfnPresent);
SAME_SLOT(D3D12DDI_COMMAND_LIST_FUNCS_3D_0022, D3D12DDI_COMMAND_LIST_FUNCS_3D_0074, pfnAtomicCopyBufferRegion);

// Newer argument structs that are an older one with fields added at the end.
#define GREW_FROM(old, new, last) \
	_Static_assert(offsetof(old, last) == offsetof(new, last) && sizeof(old) <= sizeof(new), \
		       #new " is not " #old " grown")

GREW_FROM(D3D12DDIARG_CREATE_SHADER_0010, D3D12DDIARG_CREATE_SHADER_0026, LibraryReference);
GREW_FROM(D3D12DDIARG_CREATE_PIPELINE_STATE_0010, D3D12DDIARG_CREATE_PIPELINE_STATE_0075, LibraryReference);
GREW_FROM(D3D12DDIARG_CREATERESOURCE_0003, D3D12DDIARG_CREATERESOURCE_0075, pRowMajorLayout);

// --- Depth-stencil state (0025: per-face enables, depth bounds) ---

static SIZE_T APIENTRY calc_ds_size(D3D12DDI_HDEVICE h, const D3D12DDI_DEPTH_STENCIL_DESC_0025 *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return sizeof(UMD12_DEPTH_STENCIL_STATE);
}

static void copy_face(D3D12_DEPTH_STENCILOP_DESC *out, const D3D12DDI_DEPTH_STENCILOP_DESC *in, BOOL enabled)
{
	if (!enabled) {
		out->StencilFailOp = D3D12_STENCIL_OP_KEEP;
		out->StencilDepthFailOp = D3D12_STENCIL_OP_KEEP;
		out->StencilPassOp = D3D12_STENCIL_OP_KEEP;
		out->StencilFunc = D3D12_COMPARISON_FUNC_ALWAYS;
		return;
	}
	out->StencilFailOp = (D3D12_STENCIL_OP)in->StencilFailOp;
	out->StencilDepthFailOp = (D3D12_STENCIL_OP)in->StencilDepthFailOp;
	out->StencilPassOp = (D3D12_STENCIL_OP)in->StencilPassOp;
	out->StencilFunc = (D3D12_COMPARISON_FUNC)in->StencilFunc;
}

// Depth bounds are not reported (DepthBoundsTestSupported FALSE), so
// DepthBoundsTestEnable is never set.
static void APIENTRY create_ds(D3D12DDI_HDEVICE h, const D3D12DDI_DEPTH_STENCIL_DESC_0025 *args,
			       D3D12DDI_HDEPTHSTENCILSTATE hds)
{
	UMD12_DEPTH_STENCIL_STATE *ds = hds.pDrvPrivate;

	UNREFERENCED_PARAMETER(h);
	if (!ds || !args)
		return;
	umd_zero(ds, sizeof(*ds));
	ds->desc.DepthEnable = args->DepthEnable;
	ds->desc.DepthWriteMask = (D3D12_DEPTH_WRITE_MASK)args->DepthWriteMask;
	ds->desc.DepthFunc = (D3D12_COMPARISON_FUNC)args->DepthFunc;
	ds->desc.StencilEnable = args->StencilEnable;
	ds->desc.StencilReadMask = args->StencilReadMask;
	ds->desc.StencilWriteMask = args->StencilWriteMask;
	copy_face(&ds->desc.FrontFace, &args->FrontFace, args->FrontEnable);
	copy_face(&ds->desc.BackFace, &args->BackFace, args->BackEnable);
}

// --- Shaders (0026: a shader-cache hash and mesh signatures added) ---

static SIZE_T APIENTRY calc_shader_size(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATE_SHADER_0026 *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return sizeof(UMD12_SHADER);
}

#define SHADER_0026(name, pixel, ddi) \
	static void APIENTRY name(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATE_SHADER_0026 *args, \
				  D3D12DDI_HSHADER hs) \
	{ \
		umd12_create_shader(h, (const D3D12DDIARG_CREATE_SHADER_0010 *)args, hs, pixel, ddi); \
	}

SHADER_0026(create_vs, FALSE, "CreateVertexShader")
SHADER_0026(create_ps, TRUE, "CreatePixelShader")
SHADER_0026(create_gs, FALSE, "CreateGeometryShader")
SHADER_0026(create_cs, FALSE, "CreateComputeShader")
SHADER_0026(create_hs, FALSE, "CreateHullShader")
SHADER_0026(create_domain, FALSE, "CreateDomainShader")

// --- Command queues (0050: handles passed beside the arguments) ---

static SIZE_T APIENTRY calc_queue_size(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATECOMMANDQUEUE_0050 *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return sizeof(UMD12_COMMAND_QUEUE);
}

static HRESULT APIENTRY create_queue(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATECOMMANDQUEUE_0050 *args,
				     D3D12DDI_HCOMMANDQUEUE hq, D3D12DDI_HRTCOMMANDQUEUE hrt)
{
	D3D12DDIARG_CREATECOMMANDQUEUE_0001 old;

	if (!args)
		return umd12_ret("CreateCommandQueue", E_INVALIDARG);
	old.hDrvCommandQueue = hq;
	old.hRTCommandQueue = hrt;
	old.QueueFlags = args->QueueFlags;
	old.NodeMask = args->NodeMask;
	return umd12_create_queue(h, &old);
}

// --- Pipeline states (0075: view instancing, mesh and amplification) ---

static SIZE_T APIENTRY calc_pso_size(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATE_PIPELINE_STATE_0075 *args)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(args);
	return sizeof(UMD12_PIPELINE_STATE);
}

static HRESULT APIENTRY create_pso(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATE_PIPELINE_STATE_0075 *args,
				   D3D12DDI_HPIPELINESTATE hpso, D3D12DDI_HRTPIPELINESTATE hrt)
{
	if (args && (args->hMeshShader.pDrvPrivate || args->hAmplificationShader.pDrvPrivate))
		return umd12_ret("CreatePipelineState (mesh shaders are not reported)", E_INVALIDARG);
	return umd12_create_pso(h, (const D3D12DDIARG_CREATE_PIPELINE_STATE_0010 *)args, hpso, hrt);
}

// --- Heaps and resources (0075: sampler feedback mip region; 0043:
// protected sessions, which are not reported) ---

static D3D12DDI_HEAP_AND_RESOURCE_SIZES APIENTRY calc_heap_res_sizes(
	D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATEHEAP_0001 *heap_args,
	const D3D12DDIARG_CREATERESOURCE_0075 *res_args, D3D12DDI_HPROTECTEDRESOURCESESSION_0030 session)
{
	UNREFERENCED_PARAMETER(session);
	return umd12_calc_heap_res_sizes(h, heap_args, (const D3D12DDIARG_CREATERESOURCE_0003 *)res_args);
}

static HRESULT APIENTRY create_heap_res(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATEHEAP_0001 *heap_args,
					D3D12DDI_HHEAP hheap, D3D12DDI_HRTRESOURCE hrt,
					const D3D12DDIARG_CREATERESOURCE_0075 *res_args,
					const D3D12DDI_CLEAR_VALUES *cv,
					D3D12DDI_HPROTECTEDRESOURCESESSION_0030 session, D3D12DDI_HRESOURCE hres)
{
	if (session.pDrvPrivate)
		return umd12_ret("CreateHeapAndResource (protected session)", E_INVALIDARG);
	return umd12_create_heap_res(h, heap_args, hheap, hrt, (const D3D12DDIARG_CREATERESOURCE_0003 *)res_args,
				     cv, hres);
}

static D3D12DDI_HEAP_AND_RESOURCE_SIZES APIENTRY calc_opened_sizes(
	D3D12DDI_HDEVICE h, const D3D12DDIARG_OPENHEAP_0003 *args, D3D12DDI_HPROTECTEDRESOURCESESSION_0030 session)
{
	UNREFERENCED_PARAMETER(session);
	return umd12_calc_opened_sizes(h, args);
}

static HRESULT APIENTRY open_heap_res(D3D12DDI_HDEVICE h, const D3D12DDIARG_OPENHEAP_0003 *args,
				      D3D12DDI_HHEAP hheap, D3D12DDI_HRTRESOURCE hrt,
				      D3D12DDI_HPROTECTEDRESOURCESESSION_0030 session, D3D12DDI_HRESOURCE hres)
{
	UNREFERENCED_PARAMETER(session);
	return umd12_open_heap_res(h, args, hheap, hrt, hres);
}

static void APIENTRY check_res_alloc_info(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATERESOURCE_0075 *res,
					  D3D12DDI_RESOURCE_OPTIMIZATION_FLAGS flags, UINT32 align_rest,
					  UINT node_mask, D3D12DDI_RESOURCE_ALLOCATION_INFO_0022 *out)
{
	umd12_check_res_alloc_info(h, (const D3D12DDIARG_CREATERESOURCE_0003 *)res, flags, align_rest,
				   node_mask, out);
}

// --- Present (0051: contexts and hardware queues passed apart) ---

static void APIENTRY present(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HCOMMANDQUEUE hq,
			     const D3D12DDIARG_PRESENT_0001 *args, D3D12DDI_PRESENT_0051 *out,
			     D3D12DDI_PRESENT_CONTEXTS_0051 *contexts, D3D12DDI_PRESENT_HWQUEUES_0051 *queues)
{
	D3D12DDI_PRESENT_0003 old;

	umd12_cl_present(hcl, hq, args, &old);
	if (out) {
		umd_zero(out, sizeof(*out));
		out->BroadcastSrcAllocation[0] = old.hSrcAllocation;
		out->BroadcastDstAllocation[0] = old.hDstAllocation;
		out->AddedGpuWork = old.AddedGpuWork;
		out->BackBufferMultiplicity = old.BackBufferMultiplicity;
	}
	if (contexts) {
		umd_zero(contexts, sizeof(*contexts));
		contexts->hContext = old.hContext;
	}
	if (queues)
		umd_zero(queues, sizeof(*queues));
}

// --- Meta commands: none ---

static HRESULT APIENTRY enum_meta_commands(D3D12DDI_HDEVICE h, UINT *count, D3D12DDIARG_META_COMMAND_DESC *descs)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(descs);
	if (!count)
		return umd12_ret("EnumerateMetaCommands", E_INVALIDARG);
	*count = 0;
	return S_OK;
}

static HRESULT APIENTRY enum_meta_command_params(D3D12DDI_HDEVICE h, GUID id, D3D12DDI_META_COMMAND_PARAMETER_STAGE stage,
						 UINT *count, D3D12DDIARG_META_COMMAND_PARAMETER_DESC *descs)
{
	UNREFERENCED_PARAMETER(h);
	UNREFERENCED_PARAMETER(id);
	UNREFERENCED_PARAMETER(stage);
	UNREFERENCED_PARAMETER(descs);
	if (count)
		*count = 0;
	return umd12_ret("EnumerateMetaCommandParameters (no meta commands)", E_INVALIDARG);
}

void umd12_fill_device_core_0080(D3D12DDI_DEVICE_FUNCS_CORE_0080 *f)
{
	umd12_fill_device_core((D3D12DDI_DEVICE_FUNCS_CORE_0022 *)f);

	f->pfnCalcPrivateDepthStencilStateSize = calc_ds_size;
	f->pfnCreateDepthStencilState = create_ds;

	f->pfnCalcPrivateShaderSize = calc_shader_size;
	f->pfnCalcPrivateTessellationShaderSize = calc_shader_size;
	f->pfnCreateVertexShader = create_vs;
	f->pfnCreatePixelShader = create_ps;
	f->pfnCreateGeometryShader = create_gs;
	f->pfnCreateComputeShader = create_cs;
	f->pfnCreateHullShader = create_hs;
	f->pfnCreateDomainShader = create_domain;

	f->pfnCalcPrivateCommandQueueSize = calc_queue_size;
	f->pfnCreateCommandQueue = create_queue;

	f->pfnCalcPrivatePipelineStateSize = calc_pso_size;
	f->pfnCreatePipelineState = create_pso;

	f->pfnCalcPrivateHeapAndResourceSizes = calc_heap_res_sizes;
	f->pfnCreateHeapAndResource = create_heap_res;
	f->pfnCalcPrivateOpenedHeapAndResourceSizes = calc_opened_sizes;
	f->pfnOpenHeapAndResource = open_heap_res;
	f->pfnCheckResourceAllocationInfo = check_res_alloc_info;

	umd12_fill_pools_0080(f);

	f->pfnEnumerateMetaCommands = enum_meta_commands;
	f->pfnEnumerateMetaCommandParameters = enum_meta_command_params;
}

void umd12_fill_cmdlist_3d_0074(D3D12DDI_COMMAND_LIST_FUNCS_3D_0074 *f)
{
	umd12_fill_cmdlist_3d((D3D12DDI_COMMAND_LIST_FUNCS_3D_0022 *)f);
	umd12_fill_reset_0074(f);
	umd12_fill_cmdlist_extras_0074(f);
	f->pfnPresent = present;
}

// --- DDI 0088 / 0089: Enhanced Barriers ---

static D3D12_RESOURCE_STATES barrier_layout_to_state(D3D12DDI_BARRIER_LAYOUT layout)
{
	switch (layout) {
	case D3D12DDI_BARRIER_LAYOUT_GENERIC_READ:
	case D3D12DDI_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ:
	case D3D12DDI_BARRIER_LAYOUT_COMPUTE_QUEUE_GENERIC_READ:
	case D3D12DDI_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ_COMPUTE_QUEUE_ACCESSIBLE:
		return D3D12_RESOURCE_STATE_GENERIC_READ;
	case D3D12DDI_BARRIER_LAYOUT_RENDER_TARGET:
		return D3D12_RESOURCE_STATE_RENDER_TARGET;
	case D3D12DDI_BARRIER_LAYOUT_UNORDERED_ACCESS:
	case D3D12DDI_BARRIER_LAYOUT_DIRECT_QUEUE_UNORDERED_ACCESS:
	case D3D12DDI_BARRIER_LAYOUT_COMPUTE_QUEUE_UNORDERED_ACCESS:
		return D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
	case D3D12DDI_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE:
		return D3D12_RESOURCE_STATE_DEPTH_WRITE;
	case D3D12DDI_BARRIER_LAYOUT_DEPTH_STENCIL_READ:
		return D3D12_RESOURCE_STATE_DEPTH_READ;
	case D3D12DDI_BARRIER_LAYOUT_SHADER_RESOURCE:
	case D3D12DDI_BARRIER_LAYOUT_DIRECT_QUEUE_SHADER_RESOURCE:
	case D3D12DDI_BARRIER_LAYOUT_COMPUTE_QUEUE_SHADER_RESOURCE:
	case D3D12DDI_BARRIER_LAYOUT_LEGACY_SHADER_RESOURCE:
		return D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE |
		       D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
	case D3D12DDI_BARRIER_LAYOUT_LEGACY_PIXEL_SHADER_RESOURCE:
		return D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
	case D3D12DDI_BARRIER_LAYOUT_COPY_SOURCE:
	case D3D12DDI_BARRIER_LAYOUT_DIRECT_QUEUE_COPY_SOURCE:
	case D3D12DDI_BARRIER_LAYOUT_COMPUTE_QUEUE_COPY_SOURCE:
	case D3D12DDI_BARRIER_LAYOUT_LEGACY_COPY_SOURCE:
		return D3D12_RESOURCE_STATE_COPY_SOURCE;
	case D3D12DDI_BARRIER_LAYOUT_COPY_DEST:
	case D3D12DDI_BARRIER_LAYOUT_DIRECT_QUEUE_COPY_DEST:
	case D3D12DDI_BARRIER_LAYOUT_COMPUTE_QUEUE_COPY_DEST:
	case D3D12DDI_BARRIER_LAYOUT_LEGACY_COPY_DEST:
		return D3D12_RESOURCE_STATE_COPY_DEST;
	case D3D12DDI_BARRIER_LAYOUT_RESOLVE_SOURCE:
		return D3D12_RESOURCE_STATE_RESOLVE_SOURCE;
	case D3D12DDI_BARRIER_LAYOUT_RESOLVE_DEST:
		return D3D12_RESOURCE_STATE_RESOLVE_DEST;
	default:
		return D3D12_RESOURCE_STATE_COMMON;
	}
}

static void res_0088_to_0003(const D3D12DDIARG_CREATERESOURCE_0088 *in,
			     D3D12DDIARG_CREATERESOURCE_0003 *out)
{
	umd_zero(out, sizeof(*out));
	out->ReuseBufferGPUVA = in->ReuseBufferGPUVA;
	out->ResourceType = in->ResourceType;
	out->Width = in->Width;
	out->Height = in->Height;
	out->DepthOrArraySize = in->DepthOrArraySize;
	out->MipLevels = in->MipLevels;
	out->Format = in->Format;
	out->SampleDesc = in->SampleDesc;
	out->Layout = in->Layout;
	out->Flags = in->Flags;
	out->InitialResourceState = (D3D12DDI_RESOURCE_STATES)barrier_layout_to_state(in->InitialBarrierLayout);
	out->pRowMajorLayout = in->pRowMajorLayout;
}

static D3D12DDI_HEAP_AND_RESOURCE_SIZES APIENTRY calc_heap_res_sizes_0088(
	D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATEHEAP_0001 *heap_args,
	const D3D12DDIARG_CREATERESOURCE_0088 *res_args, D3D12DDI_HPROTECTEDRESOURCESESSION_0030 session)
{
	D3D12DDIARG_CREATERESOURCE_0003 old;

	UNREFERENCED_PARAMETER(session);
	if (res_args)
		res_0088_to_0003(res_args, &old);
	return umd12_calc_heap_res_sizes(h, heap_args, res_args ? &old : NULL);
}

static HRESULT APIENTRY create_heap_res_0088(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATEHEAP_0001 *heap_args,
					     D3D12DDI_HHEAP hheap, D3D12DDI_HRTRESOURCE hrt,
					     const D3D12DDIARG_CREATERESOURCE_0088 *res_args,
					     const D3D12DDI_CLEAR_VALUES *cv,
					     D3D12DDI_HPROTECTEDRESOURCESESSION_0030 session,
					     D3D12DDI_HRESOURCE hres)
{
	D3D12DDIARG_CREATERESOURCE_0003 old;

	if (session.pDrvPrivate)
		return umd12_ret("CreateHeapAndResource (protected session)", E_INVALIDARG);
	if (res_args) {
		res_0088_to_0003(res_args, &old);
		// Enhanced Barriers has no per-buffer layout; D3D12Core may pass
		// GENERIC_READ/UNDEFINED for buffers on UPLOAD/READBACK heaps, while
		// the inner legacy CreateCommittedResource/CreatePlacedResource
		// requires GENERIC_READ on UPLOAD and COPY_DEST on READBACK.
		if (heap_args) {
			if (heap_args->CPUPageProperty == D3D12DDI_CPU_PAGE_PROPERTY_WRITE_COMBINE)
				old.InitialResourceState = (D3D12DDI_RESOURCE_STATES)D3D12_RESOURCE_STATE_GENERIC_READ;
			else if (heap_args->CPUPageProperty == D3D12DDI_CPU_PAGE_PROPERTY_WRITE_BACK)
				old.InitialResourceState = (D3D12DDI_RESOURCE_STATES)D3D12_RESOURCE_STATE_COPY_DEST;
		} else {
			UMD12_HEAP *ph = hheap.pDrvPrivate;

			if (!ph && res_args->ReuseBufferGPUVA.BaseAddress.UMD.hResource.pDrvPrivate) {
				void *p = res_args->ReuseBufferGPUVA.BaseAddress.UMD.hResource.pDrvPrivate;

				if (((UMD12_HEAP *)p)->magic == UMD12_HEAP_MAGIC)
					ph = p;
				else if (((UMD12_RESOURCE *)p)->heap &&
					 ((UMD12_RESOURCE *)p)->heap->magic == UMD12_HEAP_MAGIC)
					ph = ((UMD12_RESOURCE *)p)->heap;
			}
			if (ph) {
				if (ph->desc.Properties.Type == D3D12_HEAP_TYPE_UPLOAD)
					old.InitialResourceState = (D3D12DDI_RESOURCE_STATES)D3D12_RESOURCE_STATE_GENERIC_READ;
				else if (ph->desc.Properties.Type == D3D12_HEAP_TYPE_READBACK)
					old.InitialResourceState = (D3D12DDI_RESOURCE_STATES)D3D12_RESOURCE_STATE_COPY_DEST;
			}
		}
	}
	return umd12_create_heap_res(h, heap_args, hheap, hrt, res_args ? &old : NULL, cv, hres);
}

static void APIENTRY check_res_alloc_info_0088(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATERESOURCE_0088 *res,
					       D3D12DDI_RESOURCE_OPTIMIZATION_FLAGS flags, UINT32 align_rest,
					       UINT node_mask, D3D12DDI_RESOURCE_ALLOCATION_INFO_0022 *out)
{
	D3D12DDIARG_CREATERESOURCE_0003 old;

	if (res)
		res_0088_to_0003(res, &old);
	umd12_check_res_alloc_info(h, res ? &old : NULL, flags, align_rest, node_mask, out);
}

static void APIENTRY cl_barrier_0088(D3D12DDI_HCOMMANDLIST hcl, UINT32 count,
				     const D3D12DDIARG_BARRIER_0088 *barriers)
{
	UMD12_COMMAND_LIST *cl = hcl.pDrvPrivate;
	D3D12_RESOURCE_BARRIER batch[32];
	UINT pending = 0;
	UINT32 i;

	if (!cl || !cl->inner || !barriers || !count)
		return;
	for (i = 0; i < count; i++) {
		const D3D12DDIARG_BARRIER_0088 *s = &barriers[i];
		D3D12_RESOURCE_BARRIER *d = &batch[pending];

		umd_zero(d, sizeof(*d));
		if (s->Type == D3D12DDI_BARRIER_TYPE_GLOBAL) {
			if (s->GlobalBarrier.SyncAfter == D3D12DDI_BARRIER_SYNC_NONE)
				continue;
			d->Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
			d->UAV.pResource = NULL;
		} else if (s->Type == D3D12DDI_BARRIER_TYPE_BUFFER) {
			UMD12_RESOURCE *r = s->BufferBarrier.hResource.pDrvPrivate;

			if (!r || !r->inner || s->BufferBarrier.SyncAfter == D3D12DDI_BARRIER_SYNC_NONE)
				continue;
			d->Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
			d->UAV.pResource = r->inner;
		} else if (s->Type == D3D12DDI_BARRIER_TYPE_TEXTURE) {
			UMD12_RESOURCE *r = s->TextureBarrier.hResource.pDrvPrivate;
			D3D12_RESOURCE_STATES before, after;

			if (!r || !r->inner)
				continue;
			before = barrier_layout_to_state(s->TextureBarrier.LayoutBefore);
			after = barrier_layout_to_state(s->TextureBarrier.LayoutAfter);
			umd12_cl_note_transition(cl, r, before, after);
			if (r->surface_token && (s->TextureBarrier.AccessAfter &
						 (D3D12DDI_BARRIER_ACCESS_RENDER_TARGET |
						  D3D12DDI_BARRIER_ACCESS_COPY_DEST |
						  D3D12DDI_BARRIER_ACCESS_RESOLVE_DEST |
						  D3D12DDI_BARRIER_ACCESS_UNORDERED_ACCESS)))
				umd12_cl_note_write(cl, r->surface_token);
			if (before != after) {
				d->Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
				d->Transition.pResource = r->inner;
				d->Transition.StateBefore = before;
				d->Transition.StateAfter = after;
				d->Transition.Subresource =
					(s->TextureBarrier.Subresources.NumMipLevels == 0 &&
					 s->TextureBarrier.Subresources.IndexOrFirstMipLevel != 0xffffffffu)
					? s->TextureBarrier.Subresources.IndexOrFirstMipLevel
					: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
			} else if (s->TextureBarrier.SyncAfter != D3D12DDI_BARRIER_SYNC_NONE) {
				d->Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
				d->UAV.pResource = r->inner;
			} else {
				continue;
			}
		} else if (s->Type == D3D12DDI_BARRIER_TYPE_RANGED) {
			UMD12_RESOURCE *r = s->RangedBarrier.hResource.pDrvPrivate;

			if (!r || !r->inner || s->RangedBarrier.SyncAfter == D3D12DDI_BARRIER_SYNC_NONE)
				continue;
			d->Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
			d->UAV.pResource = r->inner;
		} else {
			continue;
		}
		if (++pending == ARRAYSIZE(batch)) {
			ID3D12GraphicsCommandList_ResourceBarrier(cl->inner, pending, batch);
			pending = 0;
		}
	}
	if (pending)
		ID3D12GraphicsCommandList_ResourceBarrier(cl->inner, pending, batch);
}

void umd12_fill_device_core_0088(D3D12DDI_DEVICE_FUNCS_CORE_0088 *f)
{
	umd12_fill_device_core_0080((D3D12DDI_DEVICE_FUNCS_CORE_0080 *)f);
	f->pfnCalcPrivateHeapAndResourceSizes = calc_heap_res_sizes_0088;
	f->pfnCreateHeapAndResource = create_heap_res_0088;
	f->pfnCheckResourceAllocationInfo = check_res_alloc_info_0088;
}

void umd12_fill_cmdlist_3d_0088(D3D12DDI_COMMAND_LIST_FUNCS_3D_0088 *f)
{
	umd12_fill_cmdlist_3d_0074((D3D12DDI_COMMAND_LIST_FUNCS_3D_0074 *)f);
	f->pfnBarrier = cl_barrier_0088;
}

static void APIENTRY cl_barrier_0094(D3D12DDI_HCOMMANDLIST hcl, UINT32 count,
				     const D3D12DDIARG_BARRIER_0094 *barriers)
{
	UMD12_COMMAND_LIST *cl = hcl.pDrvPrivate;
	D3D12_RESOURCE_BARRIER batch[32];
	UINT pending = 0;
	UINT32 i;

	if (!cl || !cl->inner || !barriers || !count)
		return;
	for (i = 0; i < count; i++) {
		const D3D12DDIARG_BARRIER_0094 *s = &barriers[i];
		D3D12_RESOURCE_BARRIER *d = &batch[pending];

		umd_zero(d, sizeof(*d));
		if (s->Type == D3D12DDI_BARRIER_TYPE_GLOBAL) {
			if (s->GlobalBarrier.SyncAfter == D3D12DDI_BARRIER_SYNC_NONE)
				continue;
			d->Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
			d->UAV.pResource = NULL;
		} else if (s->Type == D3D12DDI_BARRIER_TYPE_BUFFER) {
			UMD12_RESOURCE *r = s->BufferBarrier.hResource.pDrvPrivate;

			if (!r || !r->inner || s->BufferBarrier.SyncAfter == D3D12DDI_BARRIER_SYNC_NONE)
				continue;
			d->Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
			d->UAV.pResource = r->inner;
		} else if (s->Type == D3D12DDI_BARRIER_TYPE_TEXTURE) {
			UMD12_RESOURCE *r = s->TextureBarrier.hResource.pDrvPrivate;
			D3D12_RESOURCE_STATES before, after;

			if (!r || !r->inner)
				continue;
			before = barrier_layout_to_state(s->TextureBarrier.LayoutBefore);
			after = barrier_layout_to_state(s->TextureBarrier.LayoutAfter);
			umd12_cl_note_transition(cl, r, before, after);
			if (r->surface_token && (s->TextureBarrier.AccessAfter &
						 (D3D12DDI_BARRIER_ACCESS_RENDER_TARGET |
						  D3D12DDI_BARRIER_ACCESS_COPY_DEST |
						  D3D12DDI_BARRIER_ACCESS_RESOLVE_DEST |
						  D3D12DDI_BARRIER_ACCESS_UNORDERED_ACCESS)))
				umd12_cl_note_write(cl, r->surface_token);
			if (before != after) {
				d->Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
				d->Transition.pResource = r->inner;
				d->Transition.StateBefore = before;
				d->Transition.StateAfter = after;
				d->Transition.Subresource =
					(s->TextureBarrier.Subresources.NumMipLevels == 0 &&
					 s->TextureBarrier.Subresources.IndexOrFirstMipLevel != 0xffffffffu)
					? s->TextureBarrier.Subresources.IndexOrFirstMipLevel
					: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
			} else if (s->TextureBarrier.SyncAfter != D3D12DDI_BARRIER_SYNC_NONE) {
				d->Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
				d->UAV.pResource = r->inner;
			} else {
				continue;
			}
		} else if (s->Type == D3D12DDI_BARRIER_TYPE_RANGED) {
			UMD12_RESOURCE *r = s->RangedBarrier.hResource.pDrvPrivate;

			if (!r || !r->inner)
				continue;
			d->Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
			d->UAV.pResource = r->inner;
		} else {
			continue;
		}
		if (++pending == ARRAYSIZE(batch)) {
			ID3D12GraphicsCommandList_ResourceBarrier(cl->inner, pending, batch);
			pending = 0;
		}
	}
	if (pending)
		ID3D12GraphicsCommandList_ResourceBarrier(cl->inner, pending, batch);
}

void umd12_fill_cmdlist_3d_0094(D3D12DDI_COMMAND_LIST_FUNCS_3D_0094 *f)
{
	umd12_fill_cmdlist_3d_0074((D3D12DDI_COMMAND_LIST_FUNCS_3D_0074 *)f);
	f->pfnBarrier = cl_barrier_0094;
}
