// SPDX-License-Identifier: MIT
//
// Swap chain buffers of a format the display cannot show, presented through
// a conversion on the GPU.
//
// The display's surfaces are four bytes a pixel read as BGRA8. A swap
// chain buffer of another format lay over no surface at all (fits_surface12
// in umd12_resource.c takes only BGRA8 and one-byte formats for a primary):
// the Wukong benchmark's R10G10B10A2 buffers had surface token 0 (r144,
// "CreateCommitted primary/shared/token 0x0001000000000000"), so what its
// presents showed was no surface's. Nor would laying it over one do: the
// device takes an RGB10A2, BGR10A2 or RGBA8 texture over a BGRA surface and
// writes that format's own bytes there, which the display reads as BGRA8
// (harness scenes surf-rgb10a2, surf-bgr10a2, surf-rgba8, 2026-12-01: a
// clear to 1 0.5 0.25 1 shows as r g b a 8 3 255 208, 248 1 0 255 and
// 64 128 255 255).
//
// So such a buffer stays an ordinary texture of its own format, and beside
// it the driver makes a BGRA8 texture over a new surface (its token is the
// buffer's kernel allocation's, as a BGRA8 buffer's own is). At each present
// one draw on the GPU loads every pixel of the buffer into that texture
// (present/present.hlsl), on the driver's own command list run on the
// present's queue (umd12_probe.c), before the kernel shows the surface. No
// CPU copy. Values are clamped to 0..1 by the BGRA8 target: an HDR colour
// space is not converted.

#include "umd12.h"
#include "ruxnwddm_escape.h"
#include "umd12_present_shaders.h"
#include "umd_blt_shaders.h"

#define UMD12_BLT_CACHE		8
#define UMD12_BLT_ASK_EVERY	30

struct umd12_blt_dst {
	ULONG64 token;
	UINT width, height, format;
	ID3D12Resource *res;
	UMD12_DEVICE *owner;
	ULONG last_used, previous_trim;
};

struct umd12_blt_hint {
	ULONG64 src_token, dst_token;
	UINT width, height, format;
	RECT src_rect, dst_rect;
	ULONG asks;
};

static SRWLOCK blt_lock = SRWLOCK_INIT;
static struct umd12_blt_dst blt_dsts[UMD12_BLT_CACHE];
static struct umd12_blt_hint blt_hints[UMD12_BLT_CACHE];
static ULONG blt_clock;
static UINT blt_desc_slot;
static UMD12_DEVICE *blt_made_for;
static ID3D12RootSignature *blt_root;
static ID3D12PipelineState *blt_pso;
static ID3D12DescriptorHeap *blt_srv_heap, *blt_rtv_heap;

static UMD12_DEVICE *made_for;
// The last conversion's, for RuxnPresentCompanionTexels (the present tests).
static UMD12_DEVICE *last_dev;
static UMD12_COMMAND_QUEUE *last_queue;
static ID3D12Resource *last_display, *texel_readback;
static ID3D12RootSignature *root;
static ID3D12PipelineState *pipeline;
static ID3D12DescriptorHeap *srv_heap, *rtv_heap;

// The typed format a buffer is read as, or UNKNOWN when it is not converted.
static DXGI_FORMAT read_format(DXGI_FORMAT f)
{
	switch (f) {
	case DXGI_FORMAT_R10G10B10A2_UNORM:
	case DXGI_FORMAT_R10G10B10A2_TYPELESS:
		return DXGI_FORMAT_R10G10B10A2_UNORM;
	case DXGI_FORMAT_R8G8B8A8_UNORM:
	case DXGI_FORMAT_R8G8B8A8_TYPELESS:
		return DXGI_FORMAT_R8G8B8A8_UNORM;
	case DXGI_FORMAT_R8G8B8A8_UNORM_SRGB:
		return DXGI_FORMAT_R8G8B8A8_UNORM_SRGB;
	case DXGI_FORMAT_R16G16B16A16_FLOAT:
	case DXGI_FORMAT_R16G16B16A16_TYPELESS:
		return DXGI_FORMAT_R16G16B16A16_FLOAT;
	case DXGI_FORMAT_B8G8R8X8_UNORM:
	case DXGI_FORMAT_B8G8R8X8_TYPELESS:
	case DXGI_FORMAT_B8G8R8A8_UNORM_SRGB:
	case DXGI_FORMAT_B8G8R8A8_TYPELESS:
		return DXGI_FORMAT_B8G8R8A8_UNORM;
	default:
		return DXGI_FORMAT_UNKNOWN;
	}
}

BOOL umd12_present_convertible(const D3D12_RESOURCE_DESC *rd)
{
	return rd->Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && rd->MipLevels <= 1 &&
	       rd->DepthOrArraySize <= 1 && rd->SampleDesc.Count <= 1 && read_format(rd->Format) != DXGI_FORMAT_UNKNOWN;
}

// The BGRA8 texture over a new surface for a buffer the display cannot show;
// r->surface_token its surface's. Under umd12_lock, as the other surface
// requests are.
HRESULT umd12_present_make_display(UMD12_DEVICE *dev, UMD12_RESOURCE *r)
{
	D3D12_HEAP_PROPERTIES hp = { D3D12_HEAP_TYPE_DEFAULT, 0, 0, 1, 1 };
	D3D12_RESOURCE_DESC rd = r->desc;
	HRESULT hr;

	rd.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
	rd.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
	rd.Alignment = 0;
	if (!umd12_inner_surface_next((UINT)rd.Width, rd.Height))
		return E_FAIL;
	hr = ID3D12Device_CreateCommittedResource(dev->inner, &hp, D3D12_HEAP_FLAG_NONE, &rd,
						  D3D12_RESOURCE_STATE_RENDER_TARGET, NULL, &IID_ID3D12Resource,
						  (void **)&r->display);
	if (SUCCEEDED(hr))
		r->surface_token = umd12_inner_surface_token();
	umd_logf("umd12 present conversion: a %u x %u buffer of format %u shown through a BGRA8 texture %X over a "
		 "surface (token %X) hr=%x", r->desc.Width, (ULONG64)r->desc.Height, (ULONG64)r->desc.Format,
		 (ULONG64)(ULONG_PTR)r->display, r->surface_token, (ULONG64)(ULONG)hr);
	return hr;
}

// The root signature (one table of one texture for the pixel stage), the
// pipeline and the two one-descriptor heaps, made once for the device.
static BOOL make_pipeline(UMD12_DEVICE *dev)
{
	D3D12_DESCRIPTOR_RANGE1 range = { D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1, 0, 0,
					  D3D12_DESCRIPTOR_RANGE_FLAG_NONE, 0 };
	D3D12_ROOT_PARAMETER1 param;
	D3D12_VERSIONED_ROOT_SIGNATURE_DESC vd;
	D3D12_GRAPHICS_PIPELINE_STATE_DESC gd;
	// A descriptor per own-list slot: under RUXNUMD_ASYNC_SUBMIT=1 a
	// conversion may still be running when the next one is recorded.
	D3D12_DESCRIPTOR_HEAP_DESC hd = { D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
					  umd12_async_on ? UMD12_OWN_SLOTS : 1,
					  D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, 0 };
	D3D12_DESCRIPTOR_HEAP_DESC rh = { D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 1, D3D12_DESCRIPTOR_HEAP_FLAG_NONE, 0 };
	ID3DBlob *blob = NULL;
	HRESULT hr;

	if (made_for == dev && pipeline)
		return TRUE;
	made_for = dev;
	umd_zero(&param, sizeof(param));
	param.ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
	param.DescriptorTable.NumDescriptorRanges = 1;
	param.DescriptorTable.pDescriptorRanges = &range;
	param.ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;
	umd_zero(&vd, sizeof(vd));
	vd.Version = D3D_ROOT_SIGNATURE_VERSION_1_1;
	vd.Desc_1_1.NumParameters = 1;
	vd.Desc_1_1.pParameters = &param;
	hr = umd12_inner_serialize_rootsig(&vd, &blob);
	if (SUCCEEDED(hr) && blob) {
		hr = ID3D12Device_CreateRootSignature(dev->inner, 1, ID3D10Blob_GetBufferPointer(blob),
						      ID3D10Blob_GetBufferSize(blob), &IID_ID3D12RootSignature,
						      (void **)&root);
		ID3D10Blob_Release(blob);
	}
	if (SUCCEEDED(hr)) {
		umd_zero(&gd, sizeof(gd));
		gd.pRootSignature = root;
		gd.VS.pShaderBytecode = present_vs;
		gd.VS.BytecodeLength = sizeof(present_vs);
		gd.PS.pShaderBytecode = present_ps;
		gd.PS.BytecodeLength = sizeof(present_ps);
		gd.BlendState.RenderTarget[0].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL;
		gd.SampleMask = 0xffffffffu;
		gd.RasterizerState.FillMode = D3D12_FILL_MODE_SOLID;
		gd.RasterizerState.CullMode = D3D12_CULL_MODE_NONE;
		gd.RasterizerState.DepthClipEnable = TRUE;
		gd.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
		gd.NumRenderTargets = 1;
		gd.RTVFormats[0] = DXGI_FORMAT_B8G8R8A8_UNORM;
		gd.SampleDesc.Count = 1;
		hr = ID3D12Device_CreateGraphicsPipelineState(dev->inner, &gd, &IID_ID3D12PipelineState,
							      (void **)&pipeline);
	}
	if (SUCCEEDED(hr))
		hr = ID3D12Device_CreateDescriptorHeap(dev->inner, &hd, &IID_ID3D12DescriptorHeap, (void **)&srv_heap);
	if (SUCCEEDED(hr))
		hr = ID3D12Device_CreateDescriptorHeap(dev->inner, &rh, &IID_ID3D12DescriptorHeap, (void **)&rtv_heap);
	if (FAILED(hr)) {
		umd_logf("umd12 FAIL present conversion: its pipeline hr=%x", (ULONG64)(ULONG)hr);
		pipeline = NULL;
		return FALSE;
	}
	return TRUE;
}

// At the present: the buffer drawn into its BGRA8 texture, and waited for;
// under RUXNUMD_ASYNC_SUBMIT=1 not waited for, the present behind it in the
// queue's kernel context (umd12_async.c).
BOOL umd12_present_convert(UMD12_DEVICE *dev, UMD12_COMMAND_QUEUE *q, UMD12_RESOURCE *src)
{
	static volatile LONG said;
	D3D12_SHADER_RESOURCE_VIEW_DESC sv;
	D3D12_CPU_DESCRIPTOR_HANDLE srv, rtv;
	D3D12_GPU_DESCRIPTOR_HANDLE table;
	D3D12_VIEWPORT vp;
	D3D12_RECT sc;
	ID3D12GraphicsCommandList *l;
	UINT slot, step;
	BOOL ok;

	if (!src || !src->inner || !src->display || !make_pipeline(dev))
		return FALSE;
	l = umd12_own_list_begin(dev);
	if (!l)
		return FALSE;
	slot = umd12_async_on ? umd12_own_list_slot() : 0;
	step = ID3D12Device_GetDescriptorHandleIncrementSize(dev->inner, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
	ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(srv_heap, &srv);
	ID3D12DescriptorHeap_GetGPUDescriptorHandleForHeapStart(srv_heap, &table);
	ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(rtv_heap, &rtv);
	srv.ptr += (SIZE_T)slot * step;
	table.ptr += (UINT64)slot * step;
	umd_zero(&sv, sizeof(sv));
	sv.Format = read_format(src->desc.Format);
	sv.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
	sv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
	sv.Texture2D.MipLevels = 1;
	ID3D12Device_CreateShaderResourceView(dev->inner, src->inner, &sv, srv);
	ID3D12Device_CreateRenderTargetView(dev->inner, src->display, NULL, rtv);
	vp.TopLeftX = vp.TopLeftY = 0;
	vp.Width = (FLOAT)(UINT)src->desc.Width;
	vp.Height = (FLOAT)src->desc.Height;
	vp.MinDepth = 0;
	vp.MaxDepth = 1;
	sc.left = sc.top = 0;
	sc.right = (LONG)src->desc.Width;
	sc.bottom = (LONG)src->desc.Height;
	ID3D12GraphicsCommandList_SetDescriptorHeaps(l, 1, &srv_heap);
	ID3D12GraphicsCommandList_SetGraphicsRootSignature(l, root);
	ID3D12GraphicsCommandList_SetGraphicsRootDescriptorTable(l, 0, table);
	ID3D12GraphicsCommandList_SetPipelineState(l, pipeline);
	ID3D12GraphicsCommandList_RSSetViewports(l, 1, &vp);
	ID3D12GraphicsCommandList_RSSetScissorRects(l, 1, &sc);
	ID3D12GraphicsCommandList_OMSetRenderTargets(l, 1, &rtv, FALSE, NULL);
	ID3D12GraphicsCommandList_IASetPrimitiveTopology(l, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
	ID3D12GraphicsCommandList_DrawInstanced(l, 3, 1, 0, 0);
	ok = umd12_own_list_run_marked(q);
	last_dev = dev;
	last_queue = q;
	last_display = src->display;
	if (!InterlockedExchange(&said, 1))
		umd_logf("umd12 present conversion: first present of format %u through its BGRA8 texture: %s",
			 (ULONG64)src->desc.Format, UMD_S(ok ? "drawn" : "FAILED to run"));
	return ok;
}

// A companion going: no longer the last one drawn.
void umd12_present_forget(ID3D12Resource *display)
{
	if (display && display == last_display)
		last_display = NULL;
}

// For d3d12more's present tests: two texels of the BGRA8 companion the last
// present drew (what the display was handed), as BGRA8 words in out[0] and
// out[1]. 0 when no present here went through a companion. A GPU copy and a
// CPU read of 8 bytes, for a test only.
__declspec(dllexport) unsigned __cdecl RuxnPresentCompanionTexels(unsigned x0, unsigned y0, unsigned x1, unsigned y1,
								  unsigned *out)
{
	D3D12_HEAP_PROPERTIES hp = { D3D12_HEAP_TYPE_READBACK, 0, 0, 1, 1 };
	const unsigned at[2][2] = { { x0, y0 }, { x1, y1 } };
	ID3D12GraphicsCommandList *l;
	D3D12_RESOURCE_DESC rd;
	BYTE *p;
	UINT i;

	if (!out || !last_display || !last_dev || !last_queue)
		return 0;
	if (!texel_readback) {
		umd_zero(&rd, sizeof(rd));
		rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
		rd.Width = 2 * 512;
		rd.Height = 1;
		rd.DepthOrArraySize = 1;
		rd.MipLevels = 1;
		rd.SampleDesc.Count = 1;
		rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
		if (FAILED(ID3D12Device_CreateCommittedResource(last_dev->inner, &hp, D3D12_HEAP_FLAG_NONE, &rd,
								D3D12_RESOURCE_STATE_COPY_DEST, NULL, &IID_ID3D12Resource,
								(void **)&texel_readback)))
			return 0;
	}
	l = umd12_own_list_begin(last_dev);
	if (!l)
		return 0;
	for (i = 0; i < 2; i++) {
		D3D12_TEXTURE_COPY_LOCATION dst, from;
		D3D12_BOX box = { at[i][0], at[i][1], 0, at[i][0] + 1, at[i][1] + 1, 1 };

		umd_zero(&dst, sizeof(dst));
		umd_zero(&from, sizeof(from));
		dst.pResource = texel_readback;
		dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
		dst.PlacedFootprint.Offset = (UINT64)i * 512;
		dst.PlacedFootprint.Footprint.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
		dst.PlacedFootprint.Footprint.Width = 1;
		dst.PlacedFootprint.Footprint.Height = 1;
		dst.PlacedFootprint.Footprint.Depth = 1;
		dst.PlacedFootprint.Footprint.RowPitch = 256;
		from.pResource = last_display;
		from.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
		ID3D12GraphicsCommandList_CopyTextureRegion(l, &dst, 0, 0, 0, &from, &box);
	}
	if (!umd12_own_list_run(last_queue) || FAILED(ID3D12Resource_Map(texel_readback, 0, NULL, (void **)&p)))
		return 0;
	umd_copy(&out[0], p, 4);
	umd_copy(&out[1], p + 512, 4);
	ID3D12Resource_Unmap(texel_readback, 0, NULL);
	return 1;
}

static UINT concrete_blt_format(UINT f)
{
	switch (f) {
	case DXGI_FORMAT_B8G8R8A8_TYPELESS:
	case DXGI_FORMAT_B8G8R8X8_TYPELESS:
	case DXGI_FORMAT_B8G8R8X8_UNORM:
	case DXGI_FORMAT_B8G8R8A8_UNORM_SRGB:
	case DXGI_FORMAT_B8G8R8X8_UNORM_SRGB:
		return DXGI_FORMAT_B8G8R8A8_UNORM;
	case DXGI_FORMAT_R8G8B8A8_TYPELESS:
		return DXGI_FORMAT_R8G8B8A8_UNORM;
	case DXGI_FORMAT_R10G10B10A2_TYPELESS:
		return DXGI_FORMAT_R10G10B10A2_UNORM;
	case DXGI_FORMAT_R16G16B16A16_TYPELESS:
		return DXGI_FORMAT_R16G16B16A16_FLOAT;
	default:
		return f ? f : DXGI_FORMAT_B8G8R8A8_UNORM;
	}
}

static void set_barrier(D3D12_RESOURCE_BARRIER *b, ID3D12Resource *res,
			D3D12_RESOURCE_STATES before, D3D12_RESOURCE_STATES after)
{
	umd_zero(b, sizeof(*b));
	b->Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
	b->Transition.pResource = res;
	b->Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
	b->Transition.StateBefore = before;
	b->Transition.StateAfter = after;
}

static BOOL make_blt_pipeline(UMD12_DEVICE *dev)
{
	D3D12_DESCRIPTOR_RANGE1 range = { D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1, 0, 0,
					  D3D12_DESCRIPTOR_RANGE_FLAG_NONE, 0 };
	D3D12_ROOT_PARAMETER1 params[2];
	D3D12_STATIC_SAMPLER_DESC samp;
	D3D12_VERSIONED_ROOT_SIGNATURE_DESC vd;
	D3D12_GRAPHICS_PIPELINE_STATE_DESC gd;
	D3D12_DESCRIPTOR_HEAP_DESC sh = { D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, UMD12_BLT_CACHE,
					  D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, 0 };
	D3D12_DESCRIPTOR_HEAP_DESC rh = { D3D12_DESCRIPTOR_HEAP_TYPE_RTV, UMD12_BLT_CACHE,
					  D3D12_DESCRIPTOR_HEAP_FLAG_NONE, 0 };
	ID3DBlob *blob = NULL;
	HRESULT hr;

	if (blt_made_for == dev && blt_pso)
		return TRUE;
	blt_made_for = dev;
	umd_zero(params, sizeof(params));
	params[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
	params[0].Constants.ShaderRegister = 0;
	params[0].Constants.Num32BitValues = 4;
	params[0].ShaderVisibility = D3D12_SHADER_VISIBILITY_VERTEX;
	params[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
	params[1].DescriptorTable.NumDescriptorRanges = 1;
	params[1].DescriptorTable.pDescriptorRanges = &range;
	params[1].ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;
	umd_zero(&samp, sizeof(samp));
	samp.Filter = D3D12_FILTER_MIN_MAG_MIP_LINEAR;
	samp.AddressU = samp.AddressV = samp.AddressW = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
	samp.MaxLOD = D3D12_FLOAT32_MAX;
	samp.ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;
	umd_zero(&vd, sizeof(vd));
	vd.Version = D3D_ROOT_SIGNATURE_VERSION_1_1;
	vd.Desc_1_1.NumParameters = 2;
	vd.Desc_1_1.pParameters = params;
	vd.Desc_1_1.NumStaticSamplers = 1;
	vd.Desc_1_1.pStaticSamplers = &samp;
	hr = umd12_inner_serialize_rootsig(&vd, &blob);
	if (SUCCEEDED(hr) && blob) {
		hr = ID3D12Device_CreateRootSignature(dev->inner, 1, ID3D10Blob_GetBufferPointer(blob),
						      ID3D10Blob_GetBufferSize(blob), &IID_ID3D12RootSignature,
						      (void **)&blt_root);
		ID3D10Blob_Release(blob);
	}
	if (SUCCEEDED(hr)) {
		umd_zero(&gd, sizeof(gd));
		gd.pRootSignature = blt_root;
		gd.VS.pShaderBytecode = g_blt_vs_dxbc;
		gd.VS.BytecodeLength = sizeof(g_blt_vs_dxbc);
		gd.PS.pShaderBytecode = g_blt_ps_dxbc;
		gd.PS.BytecodeLength = sizeof(g_blt_ps_dxbc);
		gd.BlendState.RenderTarget[0].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL;
		gd.SampleMask = 0xffffffffu;
		gd.RasterizerState.FillMode = D3D12_FILL_MODE_SOLID;
		gd.RasterizerState.CullMode = D3D12_CULL_MODE_NONE;
		gd.RasterizerState.DepthClipEnable = TRUE;
		gd.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
		gd.NumRenderTargets = 1;
		gd.RTVFormats[0] = DXGI_FORMAT_B8G8R8A8_UNORM;
		gd.SampleDesc.Count = 1;
		hr = ID3D12Device_CreateGraphicsPipelineState(dev->inner, &gd, &IID_ID3D12PipelineState,
							      (void **)&blt_pso);
	}
	if (SUCCEEDED(hr))
		hr = ID3D12Device_CreateDescriptorHeap(dev->inner, &sh, &IID_ID3D12DescriptorHeap,
						       (void **)&blt_srv_heap);
	if (SUCCEEDED(hr))
		hr = ID3D12Device_CreateDescriptorHeap(dev->inner, &rh, &IID_ID3D12DescriptorHeap,
						       (void **)&blt_rtv_heap);
	if (FAILED(hr)) {
		umd_logf("umd12 FAIL blt pipeline hr=%x", (ULONG64)(ULONG)hr);
		blt_pso = NULL;
		return FALSE;
	}
	return TRUE;
}

static struct umd12_blt_hint *query_blt_hint(UMD12_DEVICE *dev, ULONG64 src_tok)
{
	struct umd12_blt_hint *h = NULL, *oldest = &blt_hints[0];
	struct ruxnwddm_escape_blt_dest q;
	D3DDDICB_ESCAPE esc;
	UINT i;
	static volatile LONG ask_logged;

	for (i = 0; i < UMD12_BLT_CACHE; i++) {
		if (blt_hints[i].src_token == src_tok) {
			h = &blt_hints[i];
			break;
		}
		if (!blt_hints[i].src_token)
			oldest = &blt_hints[i];
	}
	if (!h) {
		h = oldest;
		umd_zero(h, sizeof(*h));
		h->src_token = src_tok;
	}
	if (!h->dst_token || ++h->asks % UMD12_BLT_ASK_EVERY == 0) {
		if (!dev->adapter || !dev->kt || !dev->kt->pfnEscapeCb)
			return h->dst_token ? h : NULL;
		umd_zero(&q, sizeof(q));
		q.header.magic = RUXNWDDM_ESCAPE_MAGIC;
		q.header.version = RUXNWDDM_ESCAPE_VERSION;
		q.header.command = RUXNWDDM_ESCAPE_BLT_DEST;
		q.src_token = src_tok;
		umd_zero(&esc, sizeof(esc));
		esc.pPrivateDriverData = &q;
		esc.PrivateDriverDataSize = sizeof(q);
		if (SUCCEEDED(dev->kt->pfnEscapeCb(dev->adapter->runtime.handle, &esc))) {
			// A successful lookup can also report that the mapping is gone.
			h->dst_token = q.dst_token;
			if (!q.dst_token)
				return NULL;
			h->width = q.width;
			h->height = q.height;
			h->format = concrete_blt_format(q.format);
			h->src_rect = (RECT){ q.src_left, q.src_top, q.src_right, q.src_bottom };
			h->dst_rect = (RECT){ q.dst_left, q.dst_top, q.dst_right, q.dst_bottom };
			if (!InterlockedExchange(&ask_logged, 1))
				umd_logf("umd12 blt: src %X -> dst %X (%u x %u fmt %u)", src_tok, q.dst_token,
					 (ULONG64)q.width, (ULONG64)q.height, (ULONG64)h->format);
		}
	}
	return h->dst_token ? h : NULL;
}

static ID3D12Resource *get_blt_dst(UMD12_DEVICE *dev, ULONG64 dst_tok, UINT w, UINT h, UINT fmt)
{
	struct umd12_blt_dst *slot = &blt_dsts[0];
	D3D12_HEAP_PROPERTIES hp = { D3D12_HEAP_TYPE_DEFAULT, 0, 0, 1, 1 };
	D3D12_RESOURCE_DESC rd;
	ID3D12Resource *old_res = NULL, *res = NULL;
	HRESULT hr;
	UINT i;

	for (i = 0; i < UMD12_BLT_CACHE; i++) {
		if (blt_dsts[i].owner == dev && blt_dsts[i].token == dst_tok && blt_dsts[i].res &&
		    blt_dsts[i].width == w && blt_dsts[i].height == h && blt_dsts[i].format == fmt) {
			blt_dsts[i].last_used = ++blt_clock;
			return blt_dsts[i].res;
		}
		// Forgetting a destination can leave a hole before a cache hit.
		if (slot->res && (!blt_dsts[i].res || blt_dsts[i].last_used < slot->last_used))
			slot = &blt_dsts[i];
	}
	old_res = slot->res;
	umd_zero(slot, sizeof(*slot));
	if (old_res)
		ID3D12Resource_Release(old_res);
	umd_zero(&rd, sizeof(rd));
	rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
	rd.Width = w;
	rd.Height = h;
	rd.DepthOrArraySize = 1;
	rd.MipLevels = 1;
	rd.SampleDesc.Count = 1;
	rd.Format = (DXGI_FORMAT)fmt;
	rd.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
	umd12_lock(dev);
	hr = umd12_inner_surface_import_next(dst_tok, w, h)
		     ? ID3D12Device_CreateCommittedResource(dev->inner, &hp, D3D12_HEAP_FLAG_NONE, &rd,
							    D3D12_RESOURCE_STATE_COMMON, NULL, &IID_ID3D12Resource,
							    (void **)&res)
		     : E_FAIL;
	umd12_unlock(dev);
	if (FAILED(hr) || !res)
		return NULL;
	slot->token = dst_tok;
	slot->width = w;
	slot->height = h;
	slot->format = fmt;
	slot->res = res;
	slot->owner = dev;
	slot->last_used = ++blt_clock;
	return res;
}

static BOOL record_blt(UMD12_DEVICE *dev, ID3D12GraphicsCommandList *l, UMD12_RESOURCE *src,
		       const struct umd12_blt_hint *h, ID3D12Resource *dst_res)
{
	ID3D12Resource *src_res = src->display ? src->display : src->inner;
	UINT src_w = (UINT)src->desc.Width, src_h = src->desc.Height;
	DXGI_FORMAT src_tex_fmt = src->display ? DXGI_FORMAT_B8G8R8A8_UNORM : src->desc.Format;
	RECT sr = { 0, 0, (LONG)src_w, (LONG)src_h };
	RECT dr = { 0, 0, (LONG)h->width, (LONG)h->height };
	LONG sw, sh, dw, dh;
	D3D12_RESOURCE_BARRIER b[2];
	UINT nb;

	if (!src_res || !src_w || !src_h || !h->width || !h->height)
		return FALSE;
	if (h->src_rect.right > h->src_rect.left && h->src_rect.bottom > h->src_rect.top) {
		sr.left = h->src_rect.left < 0 ? 0 : h->src_rect.left;
		sr.top = h->src_rect.top < 0 ? 0 : h->src_rect.top;
		sr.right = h->src_rect.right > (LONG)src_w ? (LONG)src_w : h->src_rect.right;
		sr.bottom = h->src_rect.bottom > (LONG)src_h ? (LONG)src_h : h->src_rect.bottom;
	}
	if (h->dst_rect.right > h->dst_rect.left && h->dst_rect.bottom > h->dst_rect.top) {
		dr.left = h->dst_rect.left < 0 ? 0 : h->dst_rect.left;
		dr.top = h->dst_rect.top < 0 ? 0 : h->dst_rect.top;
		dr.right = h->dst_rect.right > (LONG)h->width ? (LONG)h->width : h->dst_rect.right;
		dr.bottom = h->dst_rect.bottom > (LONG)h->height ? (LONG)h->height : h->dst_rect.bottom;
	}
	sw = sr.right - sr.left;
	sh = sr.bottom - sr.top;
	dw = dr.right - dr.left;
	dh = dr.bottom - dr.top;
	if (sw <= 0 || sh <= 0 || dw <= 0 || dh <= 0)
		return FALSE;

	if (sw == dw && sh == dh && src_tex_fmt == (DXGI_FORMAT)h->format) {
		D3D12_TEXTURE_COPY_LOCATION dloc, sloc;
		D3D12_BOX box = { (UINT)sr.left, (UINT)sr.top, 0, (UINT)sr.right, (UINT)sr.bottom, 1 };

		nb = 0;
		if (src->display)
			set_barrier(&b[nb++], src->display, D3D12_RESOURCE_STATE_RENDER_TARGET,
				    D3D12_RESOURCE_STATE_COPY_SOURCE);
		set_barrier(&b[nb++], dst_res, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST);
		ID3D12GraphicsCommandList_ResourceBarrier(l, nb, b);
		umd_zero(&dloc, sizeof(dloc));
		umd_zero(&sloc, sizeof(sloc));
		dloc.pResource = dst_res;
		dloc.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
		sloc.pResource = src_res;
		sloc.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
		ID3D12GraphicsCommandList_CopyTextureRegion(l, &dloc, (UINT)dr.left, (UINT)dr.top, 0, &sloc, &box);
		nb = 0;
		set_barrier(&b[nb++], dst_res, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON);
		if (src->display)
			set_barrier(&b[nb++], src->display, D3D12_RESOURCE_STATE_COPY_SOURCE,
				    D3D12_RESOURCE_STATE_RENDER_TARGET);
		ID3D12GraphicsCommandList_ResourceBarrier(l, nb, b);
		return TRUE;
	}

	if (!make_blt_pipeline(dev))
		return FALSE;
	{
		UINT slot = (blt_desc_slot++) & (UMD12_BLT_CACHE - 1);
		UINT sstep = ID3D12Device_GetDescriptorHandleIncrementSize(
			dev->inner, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
		UINT rstep = ID3D12Device_GetDescriptorHandleIncrementSize(dev->inner, D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
		D3D12_CPU_DESCRIPTOR_HANDLE srv, rtv;
		D3D12_GPU_DESCRIPTOR_HANDLE table;
		D3D12_SHADER_RESOURCE_VIEW_DESC sv;
		D3D12_VIEWPORT vp = { (FLOAT)dr.left, (FLOAT)dr.top, (FLOAT)dw, (FLOAT)dh, 0.0f, 1.0f };
		D3D12_RECT sc = { dr.left, dr.top, dr.right, dr.bottom };
		float uv[4] = { (float)sr.left / src_w, (float)sr.top / src_h, (float)sw / src_w, (float)sh / src_h };

		ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(blt_srv_heap, &srv);
		ID3D12DescriptorHeap_GetGPUDescriptorHandleForHeapStart(blt_srv_heap, &table);
		ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(blt_rtv_heap, &rtv);
		srv.ptr += (SIZE_T)slot * sstep;
		table.ptr += (UINT64)slot * sstep;
		rtv.ptr += (SIZE_T)slot * rstep;
		umd_zero(&sv, sizeof(sv));
		sv.Format = (DXGI_FORMAT)concrete_blt_format(src_tex_fmt);
		sv.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
		sv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
		sv.Texture2D.MipLevels = 1;
		ID3D12Device_CreateShaderResourceView(dev->inner, src_res, &sv, srv);
		ID3D12Device_CreateRenderTargetView(dev->inner, dst_res, NULL, rtv);
		nb = 0;
		if (src->display)
			set_barrier(&b[nb++], src->display, D3D12_RESOURCE_STATE_RENDER_TARGET,
				    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
		set_barrier(&b[nb++], dst_res, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_RENDER_TARGET);
		ID3D12GraphicsCommandList_ResourceBarrier(l, nb, b);
		ID3D12GraphicsCommandList_SetDescriptorHeaps(l, 1, &blt_srv_heap);
		ID3D12GraphicsCommandList_SetGraphicsRootSignature(l, blt_root);
		ID3D12GraphicsCommandList_SetGraphicsRoot32BitConstants(l, 0, 4, uv, 0);
		ID3D12GraphicsCommandList_SetGraphicsRootDescriptorTable(l, 1, table);
		ID3D12GraphicsCommandList_SetPipelineState(l, blt_pso);
		ID3D12GraphicsCommandList_RSSetViewports(l, 1, &vp);
		ID3D12GraphicsCommandList_RSSetScissorRects(l, 1, &sc);
		ID3D12GraphicsCommandList_OMSetRenderTargets(l, 1, &rtv, FALSE, NULL);
		ID3D12GraphicsCommandList_IASetPrimitiveTopology(l, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
		ID3D12GraphicsCommandList_DrawInstanced(l, 3, 1, 0, 0);
		nb = 0;
		set_barrier(&b[nb++], dst_res, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COMMON);
		if (src->display)
			set_barrier(&b[nb++], src->display, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
				    D3D12_RESOURCE_STATE_RENDER_TARGET);
		ID3D12GraphicsCommandList_ResourceBarrier(l, nb, b);
	}
	return TRUE;
}

// A blt holds the lock through its queue drain. Do not wait on a busy
// copier from a trim callback. Destruction (NULL args) must forget the
// device before the runtime can reuse its address.
UINT umd12_blt_trim(UMD12_DEVICE *dev, const DXGI_DDI_ARG_TRIMRESIDENCYSET *args)
{
	UINT i, dropped = 0;

	if (!args)
		AcquireSRWLockExclusive(&blt_lock);
	else if (!TryAcquireSRWLockExclusive(&blt_lock))
		return 0;
	for (i = 0; i < UMD12_BLT_CACHE; i++) {
		struct umd12_blt_dst *p = &blt_dsts[i];

		if (p->owner != dev || !p->res)
			continue;
		if (!args || umd_trim_import(args, p->last_used, &p->previous_trim)) {
			ID3D12Resource_Release(p->res);
			umd_zero(p, sizeof(*p));
			dropped++;
		}
	}
	ReleaseSRWLockExclusive(&blt_lock);
	return dropped;
}

void umd12_blt_forget(ULONG64 token)
{
	UINT i;

	if (!token)
		return;
	AcquireSRWLockExclusive(&blt_lock);
	for (i = 0; i < UMD12_BLT_CACHE; i++) {
		if (blt_dsts[i].token == token && blt_dsts[i].res) {
			ID3D12Resource_Release(blt_dsts[i].res);
			umd_zero(&blt_dsts[i], sizeof(blt_dsts[i]));
		}
		if (blt_hints[i].src_token == token || blt_hints[i].dst_token == token)
			umd_zero(&blt_hints[i], sizeof(blt_hints[i]));
	}
	ReleaseSRWLockExclusive(&blt_lock);
}

BOOL umd12_blt_copy_queue(UMD12_DEVICE *dev, UMD12_COMMAND_QUEUE *q, UMD12_RESOURCE *src)
{
	struct umd12_blt_hint *h;
	ID3D12Resource *dst_res;
	ID3D12GraphicsCommandList *l;
	BOOL ok = FALSE;

	if (!dev || !dev->inner || !q || !src || !src->surface_token)
		return FALSE;
	AcquireSRWLockExclusive(&blt_lock);
	h = query_blt_hint(dev, src->surface_token);
	if (h && h->width && h->height) {
		dst_res = get_blt_dst(dev, h->dst_token, h->width, h->height, h->format);
		if (dst_res && (l = umd12_own_list_begin(dev))) {
			ok = record_blt(dev, l, src, h, dst_res);
			if (ok) {
				ok = umd12_own_list_run(q);
			} else {
				// Reset requires a closed list even when the blt was clipped away.
				ID3D12GraphicsCommandList_Close(l);
			}
		}
	}
	ReleaseSRWLockExclusive(&blt_lock);
	return ok;
}
