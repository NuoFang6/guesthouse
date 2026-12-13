// SPDX-License-Identifier: MIT
//
// d3d12more's pipechurn test (only when named: it takes a while). What a
// game's start does to the device's object numbers: PIPELINES graphics
// pipelines, each with its own root signature, made in batches of BATCH.
// Each takes a depth-stencil state from a set of DEPTH_KINDS and a static
// sampler from a set of SAMPLER_KINDS, and writes one sampler descriptor
// (from the same set) into a sampler heap. Only every tenth pipeline is
// drawn with; then the batch is released.
//
// Expected: each drawn batch draws the left half red (vs_half, ps_red,
// depth on at z = 0 against a clear of 1). Where the process's winemetal
// has a census of its live objects (RuxnObjectCensus), it is as high at the
// end as after the first batch, give or take SLACK; where it has none only
// the pictures are checked.

#include "d3d12more.h"
#include "sm6/sm6_draws.h"

#define SIDE 16
#define ROW_PITCH 256
#define PIPELINES 30000
#define BATCH 500
#define USE_EVERY 10
#define DEPTH_KINDS 8
#define SAMPLER_KINDS 4
#define SLACK 64	// a few states and helpers the first draws make
#define CODE(a) { a, sizeof(a) }

// The census of winemetal in this process: its live object count, or
// -1 when there is none. The whole line is printed.
static long census(const char *when)
{
	HMODULE wm = GetModuleHandleA("winemetal.dll");
	unsigned(__cdecl *say)(char *, unsigned);
	char text[480];
	long live = -1;

	if (!wm)
		wm = GetModuleHandleA("winemetal32.dll");
	say = wm ? (unsigned(__cdecl *)(char *, unsigned))(void *)GetProcAddress(wm, "RuxnObjectCensus") : NULL;
	if (say && say(text, sizeof(text)) && sscanf(text, "%ld", &live) == 1)
		printf("pipechurn census %s: %s\n", when, text);
	else
		printf("pipechurn census %s: no winemetal census in this process\n", when);
	return live;
}

static void sampler_kind(D3D12_SAMPLER_DESC *s, UINT kind)
{
	static const D3D12_FILTER filters[2] = { D3D12_FILTER_MIN_MAG_MIP_POINT, D3D12_FILTER_MIN_MAG_MIP_LINEAR };
	static const D3D12_TEXTURE_ADDRESS_MODE modes[2] = { D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
							     D3D12_TEXTURE_ADDRESS_MODE_WRAP };

	memset(s, 0, sizeof(*s));
	s->Filter = filters[kind % 2];
	s->AddressU = s->AddressV = s->AddressW = modes[(kind / 2) % 2];
	s->MaxAnisotropy = 1;
	s->ComparisonFunc = D3D12_COMPARISON_FUNC_NEVER;
	s->MaxLOD = D3D12_FLOAT32_MAX;
}

// A root signature with one static sampler of kind `kind`.
static int root_signature(struct ctx *c, UINT kind, ID3D12RootSignature **out)
{
	D3D12_VERSIONED_ROOT_SIGNATURE_DESC desc;
	D3D12_STATIC_SAMPLER_DESC st;
	D3D12_SAMPLER_DESC s;
	ID3DBlob *blob = NULL, *err = NULL;
	HRESULT hr;

	sampler_kind(&s, kind);
	memset(&st, 0, sizeof(st));
	st.Filter = s.Filter;
	st.AddressU = st.AddressV = st.AddressW = s.AddressU;
	st.MaxAnisotropy = 1;
	st.ComparisonFunc = D3D12_COMPARISON_FUNC_NEVER;
	st.BorderColor = D3D12_STATIC_BORDER_COLOR_OPAQUE_BLACK;
	st.MaxLOD = D3D12_FLOAT32_MAX;
	st.ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;
	memset(&desc, 0, sizeof(desc));
	desc.Version = D3D_ROOT_SIGNATURE_VERSION_1_0;
	desc.Desc_1_0.NumStaticSamplers = 1;
	desc.Desc_1_0.pStaticSamplers = &st;
	desc.Desc_1_0.Flags = D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT;
	CHECK("SerializeRootSignature", more_serialize_rs(&desc, &blob, &err));
	hr = ID3D12Device_CreateRootSignature(c->dev, 0, ID3D10Blob_GetBufferPointer(blob), ID3D10Blob_GetBufferSize(blob),
					      &IID_ID3D12RootSignature, (void **)out);
	ID3D10Blob_Release(blob);
	if (err)
		ID3D10Blob_Release(err);
	CHECK("CreateRootSignature", hr);
	return 0;
}

// Depth on against a clear of 1, z = 0: every kind here passes.
static void depth_kind(D3D12_DEPTH_STENCIL_DESC *d, UINT kind)
{
	static const D3D12_COMPARISON_FUNC funcs[4] = { D3D12_COMPARISON_FUNC_LESS, D3D12_COMPARISON_FUNC_LESS_EQUAL,
							D3D12_COMPARISON_FUNC_ALWAYS, D3D12_COMPARISON_FUNC_NOT_EQUAL };

	memset(d, 0, sizeof(*d));
	d->DepthEnable = TRUE;
	d->DepthFunc = funcs[kind % 4];
	d->DepthWriteMask = (kind / 4) % 2 ? D3D12_DEPTH_WRITE_MASK_ALL : D3D12_DEPTH_WRITE_MASK_ZERO;
}

static int make_pipeline(struct ctx *c, ID3D12RootSignature *rs, UINT n, ID3D12PipelineState **pso)
{
	D3D12_GRAPHICS_PIPELINE_STATE_DESC pd;

	memset(&pd, 0, sizeof(pd));
	pd.pRootSignature = rs;
	pd.VS = (D3D12_SHADER_BYTECODE)CODE(sm6_draws_vs_half);
	pd.PS = (D3D12_SHADER_BYTECODE)CODE(sm6_draws_ps_red);
	pd.BlendState.RenderTarget[0].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL;
	pd.SampleMask = UINT_MAX;
	pd.RasterizerState.FillMode = D3D12_FILL_MODE_SOLID;
	pd.RasterizerState.CullMode = D3D12_CULL_MODE_NONE;
	pd.RasterizerState.DepthClipEnable = TRUE;
	depth_kind(&pd.DepthStencilState, n % DEPTH_KINDS);
	pd.DSVFormat = DXGI_FORMAT_D32_FLOAT;
	pd.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
	pd.NumRenderTargets = 1;
	pd.RTVFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
	pd.SampleDesc.Count = 1;
	return FAILED(ID3D12Device_CreateGraphicsPipelineState(c->dev, &pd, &IID_ID3D12PipelineState, (void **)pso));
}

struct target {
	ID3D12Resource *rt, *depth, *rb;
	D3D12_CPU_DESCRIPTOR_HANDLE rtv, dsv;
};

// Draws with `count` pipelines (each with its own root signature), copies
// the target out and checks pixel (2, 8) red and (12, 8) black.
static int draw_and_check(struct ctx *c, const struct target *t, ID3D12RootSignature *const *rs,
			  ID3D12PipelineState *const *psos, UINT count)
{
	static const D3D12_VIEWPORT vp = { 0, 0, SIDE, SIDE, 0, 1 };
	static const D3D12_RECT sc = { 0, 0, SIDE, SIDE };
	const float black[4] = { 0, 0, 0, 1 };
	ID3D12CommandAllocator *alloc;
	ID3D12GraphicsCommandList *cl;
	D3D12_TEXTURE_COPY_LOCATION dst, src;
	UINT i, left, right;
	BYTE *p;

	if (util_list(c, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &cl))
		return 1;
	ID3D12GraphicsCommandList_RSSetViewports(cl, 1, &vp);
	ID3D12GraphicsCommandList_RSSetScissorRects(cl, 1, &sc);
	ID3D12GraphicsCommandList_OMSetRenderTargets(cl, 1, &t->rtv, FALSE, &t->dsv);
	ID3D12GraphicsCommandList_ClearRenderTargetView(cl, t->rtv, black, 0, NULL);
	ID3D12GraphicsCommandList_ClearDepthStencilView(cl, t->dsv, D3D12_CLEAR_FLAG_DEPTH, 1.0f, 0, 0, NULL);
	ID3D12GraphicsCommandList_IASetPrimitiveTopology(cl, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
	for (i = 0; i < count; i++) {
		ID3D12GraphicsCommandList_SetGraphicsRootSignature(cl, rs[i]);
		ID3D12GraphicsCommandList_SetPipelineState(cl, psos[i]);
		ID3D12GraphicsCommandList_DrawInstanced(cl, 3, 1, 0, 0);
	}
	util_transition(cl, t->rt, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
	memset(&dst, 0, sizeof(dst));
	memset(&src, 0, sizeof(src));
	dst.pResource = t->rb;
	dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
	dst.PlacedFootprint.Footprint.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
	dst.PlacedFootprint.Footprint.Width = SIDE;
	dst.PlacedFootprint.Footprint.Height = SIDE;
	dst.PlacedFootprint.Footprint.Depth = 1;
	dst.PlacedFootprint.Footprint.RowPitch = ROW_PITCH;
	src.pResource = t->rt;
	src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
	ID3D12GraphicsCommandList_CopyTextureRegion(cl, &dst, 0, 0, 0, &src, NULL);
	util_transition(cl, t->rt, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
	if (util_run(c, cl))
		return 1;
	ID3D12GraphicsCommandList_Release(cl);
	ID3D12CommandAllocator_Release(alloc);
	CHECK("map", ID3D12Resource_Map(t->rb, 0, NULL, (void **)&p));
	memcpy(&left, p + 8 * ROW_PITCH + 2 * 4, 4);
	memcpy(&right, p + 8 * ROW_PITCH + 12 * 4, 4);
	ID3D12Resource_Unmap(t->rb, 0, NULL);
	return left != 0xff0000ffu || right != 0xff000000u;
}

static int make_target(struct ctx *c, struct target *t, ID3D12DescriptorHeap **rtv_heap, ID3D12DescriptorHeap **dsv_heap)
{
	D3D12_DESCRIPTOR_HEAP_DESC rh = { D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 1, 0, 0 };
	D3D12_DESCRIPTOR_HEAP_DESC dh = { D3D12_DESCRIPTOR_HEAP_TYPE_DSV, 1, 0, 0 };
	D3D12_CLEAR_VALUE clear;
	D3D12_RESOURCE_DESC rd;

	memset(&rd, 0, sizeof(rd));
	rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
	rd.Width = SIDE;
	rd.Height = SIDE;
	rd.DepthOrArraySize = 1;
	rd.MipLevels = 1;
	rd.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
	rd.SampleDesc.Count = 1;
	rd.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
	CHECK("target", ID3D12Device_CreateCommittedResource(c->dev, &util_default_heap, D3D12_HEAP_FLAG_NONE, &rd,
							     D3D12_RESOURCE_STATE_RENDER_TARGET, NULL,
							     &IID_ID3D12Resource, (void **)&t->rt));
	rd.Format = DXGI_FORMAT_D32_FLOAT;
	rd.Flags = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
	memset(&clear, 0, sizeof(clear));
	clear.Format = DXGI_FORMAT_D32_FLOAT;
	clear.DepthStencil.Depth = 1.0f;
	CHECK("depth", ID3D12Device_CreateCommittedResource(c->dev, &util_default_heap, D3D12_HEAP_FLAG_NONE, &rd,
							    D3D12_RESOURCE_STATE_DEPTH_WRITE, &clear,
							    &IID_ID3D12Resource, (void **)&t->depth));
	CHECK("RTV heap", ID3D12Device_CreateDescriptorHeap(c->dev, &rh, &IID_ID3D12DescriptorHeap, (void **)rtv_heap));
	CHECK("DSV heap", ID3D12Device_CreateDescriptorHeap(c->dev, &dh, &IID_ID3D12DescriptorHeap, (void **)dsv_heap));
	if (util_buffer(c, &util_readback_heap, ROW_PITCH * SIDE, D3D12_RESOURCE_FLAG_NONE,
			D3D12_RESOURCE_STATE_COPY_DEST, &t->rb))
		return 1;
	t->rtv = ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(*rtv_heap);
	t->dsv = ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(*dsv_heap);
	ID3D12Device_CreateRenderTargetView(c->dev, t->rt, NULL, t->rtv);
	ID3D12Device_CreateDepthStencilView(c->dev, t->depth, NULL, t->dsv);
	return 0;
}

int test_pipeline_churn(struct ctx *c)
{
	static ID3D12PipelineState *batch[BATCH], *used[BATCH];
	static ID3D12RootSignature *batch_rs[BATCH], *used_rs[BATCH];
	D3D12_DESCRIPTOR_HEAP_DESC sh = { D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, 16, 0, 0 };
	ID3D12DescriptorHeap *rtv_heap, *dsv_heap, *samplers;
	D3D12_CPU_DESCRIPTOR_HANDLE sampler_slot;
	UINT made = 0, i, n, u, wrong = 0, step;
	long first = -1, last;
	BOOL baseline = FALSE;
	struct target t;

	census("at the start");
	if (make_target(c, &t, &rtv_heap, &dsv_heap))
		return 1;
	CHECK("sampler heap", ID3D12Device_CreateDescriptorHeap(c->dev, &sh, &IID_ID3D12DescriptorHeap, (void **)&samplers));
	sampler_slot = ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(samplers);
	step = ID3D12Device_GetDescriptorHandleIncrementSize(c->dev, D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER);
	while (made < PIPELINES) {
		for (n = u = 0; n < BATCH && made < PIPELINES; n++, made++) {
			D3D12_SAMPLER_DESC s;
			D3D12_CPU_DESCRIPTOR_HANDLE slot = sampler_slot;

			sampler_kind(&s, made % SAMPLER_KINDS);
			slot.ptr += (SIZE_T)(made % 16) * step;
			ID3D12Device_CreateSampler(c->dev, &s, slot);
			if (root_signature(c, made % SAMPLER_KINDS, &batch_rs[n]) ||
			    make_pipeline(c, batch_rs[n], made, &batch[n])) {
				printf("pipechurn: pipeline %u not made\n", made);
				census("at the failure");
				return 1;
			}
			if (made % USE_EVERY == 0) {
				used[u] = batch[n];
				used_rs[u++] = batch_rs[n];
			}
		}
		if (draw_and_check(c, &t, used_rs, used, u)) {
			printf("pipechurn: the batch ending with pipeline %u did not draw the left half\n", made);
			wrong++;
		}
		for (i = 0; i < n; i++) {
			ID3D12PipelineState_Release(batch[i]);
			ID3D12RootSignature_Release(batch_rs[i]);
		}
		if (!baseline) {
			first = census("after the first batch");
			baseline = TRUE;
		}
	}
	printf("pipechurn: %u pipelines made, one in %u drawn with, all released, %u wrong pictures\n", made,
	       USE_EVERY, wrong);
	last = census("at the end");
	if (first >= 0 && last > first + SLACK) {
		printf("pipechurn: winemetal's live objects grew from %ld to %ld (more than %d)\n", first, last, SLACK);
		wrong++;
	}
	ID3D12DescriptorHeap_Release(samplers);
	return wrong != 0;
}
