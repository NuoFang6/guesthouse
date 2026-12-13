// SPDX-License-Identifier: MIT
//
// d3d12more's fnchurn test (only when named: it takes a while): pipelines
// made, drawn with once and released, CHURN_PIPELINES of them, each of
// which takes two function objects on the device (DXMT translates its
// vertex and pixel shader for every pipeline). A winemetal that never
// deleted a function ran out of the device's object numbers after about
// 16,000 such pipelines. The pipelines are made and drawn in batches of
// 500; the last draw of each batch is checked (the left half red: vs_half
// and ps_red), and at the end the first pipeline, kept all along, draws
// again. Prints winemetal's census of its objects (RuxnObjectCensus) at the
// start and the end, where the process's winemetal has one.

#include "d3d12more.h"
#include "sm6/sm6_draws.h"

#define SIDE 16
#define ROW_PITCH 256
#define CHURN_PIPELINES 21000
#define BATCH 500
#define CODE(a) { a, sizeof(a) }

static void say_census(const char *when)
{
	HMODULE wm = GetModuleHandleA("winemetal.dll");
	unsigned(__cdecl *census)(char *, unsigned);
	char text[400];

	if (!wm)
		wm = GetModuleHandleA("winemetal32.dll");
	census = wm ? (unsigned(__cdecl *)(char *, unsigned))(void *)GetProcAddress(wm, "RuxnObjectCensus") : NULL;
	if (census && census(text, sizeof(text)))
		printf("fnchurn census %s: %s\n", when, text);
	else
		printf("fnchurn census %s: no winemetal census in this process\n", when);
}

static int make_pipeline(struct ctx *c, ID3D12RootSignature *rs, ID3D12PipelineState **pso)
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
	pd.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
	pd.NumRenderTargets = 1;
	pd.RTVFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
	pd.SampleDesc.Count = 1;
	return FAILED(ID3D12Device_CreateGraphicsPipelineState(c->dev, &pd, &IID_ID3D12PipelineState, (void **)pso));
}

// Clears the target, draws with each pipeline (the left half), copies the
// target out and checks pixels (2, 8) red and (12, 8) black.
static int draw_and_check(struct ctx *c, ID3D12RootSignature *rs, ID3D12Resource *rt, ID3D12Resource *rb,
			  D3D12_CPU_DESCRIPTOR_HANDLE rtv, ID3D12PipelineState *const *psos, UINT count)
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
	ID3D12GraphicsCommandList_SetGraphicsRootSignature(cl, rs);
	ID3D12GraphicsCommandList_RSSetViewports(cl, 1, &vp);
	ID3D12GraphicsCommandList_RSSetScissorRects(cl, 1, &sc);
	ID3D12GraphicsCommandList_OMSetRenderTargets(cl, 1, &rtv, FALSE, NULL);
	ID3D12GraphicsCommandList_ClearRenderTargetView(cl, rtv, black, 0, NULL);
	ID3D12GraphicsCommandList_IASetPrimitiveTopology(cl, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
	for (i = 0; i < count; i++) {
		ID3D12GraphicsCommandList_SetPipelineState(cl, psos[i]);
		ID3D12GraphicsCommandList_DrawInstanced(cl, 3, 1, 0, 0);
	}
	util_transition(cl, rt, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
	memset(&dst, 0, sizeof(dst));
	memset(&src, 0, sizeof(src));
	dst.pResource = rb;
	dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
	dst.PlacedFootprint.Footprint.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
	dst.PlacedFootprint.Footprint.Width = SIDE;
	dst.PlacedFootprint.Footprint.Height = SIDE;
	dst.PlacedFootprint.Footprint.Depth = 1;
	dst.PlacedFootprint.Footprint.RowPitch = ROW_PITCH;
	src.pResource = rt;
	src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
	ID3D12GraphicsCommandList_CopyTextureRegion(cl, &dst, 0, 0, 0, &src, NULL);
	util_transition(cl, rt, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
	if (util_run(c, cl))
		return 1;
	ID3D12GraphicsCommandList_Release(cl);
	ID3D12CommandAllocator_Release(alloc);
	CHECK("map", ID3D12Resource_Map(rb, 0, NULL, (void **)&p));
	memcpy(&left, p + 8 * ROW_PITCH + 2 * 4, 4);
	memcpy(&right, p + 8 * ROW_PITCH + 12 * 4, 4);
	ID3D12Resource_Unmap(rb, 0, NULL);
	return left != 0xff0000ffu || right != 0xff000000u;
}

int test_function_churn(struct ctx *c)
{
	static ID3D12PipelineState *batch[BATCH];
	D3D12_DESCRIPTOR_HEAP_DESC hd = { D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 1, 0, 0 };
	D3D12_RESOURCE_DESC rd;
	ID3D12RootSignature *rs;
	ID3D12PipelineState *first;
	ID3D12DescriptorHeap *heap;
	ID3D12Resource *rt, *rb;
	D3D12_CPU_DESCRIPTOR_HANDLE rtv;
	UINT made = 0, i, n, wrong = 0;

	say_census("at the start");
	memset(&rd, 0, sizeof(rd));
	rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
	rd.Width = SIDE;
	rd.Height = SIDE;
	rd.DepthOrArraySize = 1;
	rd.MipLevels = 1;
	rd.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
	rd.SampleDesc.Count = 1;
	rd.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
	if (more_root_sig_ia(c, &rs) || make_pipeline(c, rs, &first))
		return 1;
	CHECK("target", ID3D12Device_CreateCommittedResource(c->dev, &util_default_heap, D3D12_HEAP_FLAG_NONE, &rd,
							     D3D12_RESOURCE_STATE_RENDER_TARGET, NULL,
							     &IID_ID3D12Resource, (void **)&rt));
	CHECK("RTV heap", ID3D12Device_CreateDescriptorHeap(c->dev, &hd, &IID_ID3D12DescriptorHeap, (void **)&heap));
	if (util_buffer(c, &util_readback_heap, ROW_PITCH * SIDE, D3D12_RESOURCE_FLAG_NONE,
			D3D12_RESOURCE_STATE_COPY_DEST, &rb))
		return 1;
	rtv = ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(heap);
	ID3D12Device_CreateRenderTargetView(c->dev, rt, NULL, rtv);
	// The first pipeline draws once now, as the others do, and again at the end.
	wrong += draw_and_check(c, rs, rt, rb, rtv, &first, 1);
	while (made < CHURN_PIPELINES) {
		for (n = 0; n < BATCH && made < CHURN_PIPELINES; n++, made++)
			if (make_pipeline(c, rs, &batch[n])) {
				printf("fnchurn: pipeline %u not made\n", made);
				say_census("at the failure");
				return 1;
			}
		if (draw_and_check(c, rs, rt, rb, rtv, batch, n)) {
			printf("fnchurn: the batch ending with pipeline %u did not draw the left half\n", made);
			wrong++;
		}
		for (i = 0; i < n; i++)
			ID3D12PipelineState_Release(batch[i]);
	}
	if (draw_and_check(c, rs, rt, rb, rtv, &first, 1)) {
		printf("fnchurn: the first pipeline did not draw again at the end\n");
		wrong++;
	}
	printf("fnchurn: %u pipelines made, drawn with and released, %u wrong pictures\n", made, wrong);
	say_census("at the end");
	return wrong != 0;
}
