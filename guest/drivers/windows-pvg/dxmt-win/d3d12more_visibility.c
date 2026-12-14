// SPDX-License-Identifier: MIT
//
// Mirror a red depth occluder between two frames. Each of four white
// quadrants behind it has its own query (counts below, binary above).
// Check the pixels even on the default all-visible query path.

#include "d3d12more.h"
#include "sm6/sm6_shaders.h"
#include "sm6/sm6_draws.h"
#include <stddef.h>

enum { SIDE = 64, AREA = SIDE * SIDE };

struct visibility_readback {
	UINT pixels[2][AREA];
	UINT64 words[2][6]; // guard, left/right counts, left/right binary, guard
};

static int check_visibility(const struct visibility_readback *rb, BOOL counted)
{
	const UINT64 guard = 0xa5a5a5a5a5a5a5a5ull;
	UINT pass, i, pixels = 0, guards = 0, wrong = 0;

	for (pass = 0; pass < 2; pass++) {
		for (i = 0; i < AREA; i++) {
			BOOL hidden = (i % SIDE) / (SIDE / 2) == pass;
			pixels += rb->pixels[pass][i] != (hidden ? 0xff0000ffu : 0xffffffffu);
		}
		guards += rb->words[pass][0] != guard;
		guards += rb->words[pass][5] != guard;
	}
	printf("visibility v=1 mode=%s pixels=%u pixel_errors=%u guard_errors=%u\n",
	       counted ? "counted" : "standin", 2 * AREA, pixels, guards);
	for (pass = 0; pass < 2; pass++) {
		const UINT64 *q = &rb->words[pass][1];
		printf("visibility pass=%u count_left=%llu count_right=%llu binary_left=%llu binary_right=%llu\n",
		       pass + 1, (unsigned long long)q[0], (unsigned long long)q[1],
		       (unsigned long long)q[2], (unsigned long long)q[3]);
		for (i = 0; i < 2; i++) {
			UINT visible = i != pass;
			wrong += q[i] != (counted ? visible * (AREA / 4) : 65536u);
			wrong += q[i + 2] != (counted ? visible : 1u);
		}
	}
	if (pixels || guards || wrong)
		return 1;
	printf("visibility result=%s\n", counted ? "COUNTED" : "STANDIN");
	return 0;
}

struct scene {
	ID3D12DescriptorHeap *rtv_heap, *dsv_heap;
	ID3D12QueryHeap *queries;
	ID3D12Resource *rt, *ds, *rb;
	ID3D12RootSignature *rs;
	ID3D12PipelineState *red, *white;
	ID3D12CommandAllocator *alloc;
	ID3D12GraphicsCommandList *cl;
};

static int prepare(struct ctx *c, struct scene *s)
{
	D3D12_DESCRIPTOR_HEAP_DESC hd = { D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 1, 0, 0 };
	D3D12_QUERY_HEAP_DESC qd = { D3D12_QUERY_HEAP_TYPE_OCCLUSION, 8, 0 };
	D3D12_RESOURCE_DESC rd = { 0 };
	D3D12_ROOT_PARAMETER param = { 0 };
	D3D12_GRAPHICS_PIPELINE_STATE_DESC pd = { 0 };

	CHECK("RTV heap", ID3D12Device_CreateDescriptorHeap(c->dev, &hd, &IID_ID3D12DescriptorHeap, (void **)&s->rtv_heap));
	hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_DSV;
	CHECK("DSV heap", ID3D12Device_CreateDescriptorHeap(c->dev, &hd, &IID_ID3D12DescriptorHeap, (void **)&s->dsv_heap));
	CHECK("query heap", ID3D12Device_CreateQueryHeap(c->dev, &qd, &IID_ID3D12QueryHeap, (void **)&s->queries));
	rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
	rd.Width = rd.Height = SIDE;
	rd.DepthOrArraySize = rd.MipLevels = rd.SampleDesc.Count = 1;
	rd.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
	rd.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
	CHECK("color", ID3D12Device_CreateCommittedResource(c->dev, &util_default_heap, D3D12_HEAP_FLAG_NONE, &rd,
			D3D12_RESOURCE_STATE_RENDER_TARGET, NULL, &IID_ID3D12Resource, (void **)&s->rt));
	rd.Format = DXGI_FORMAT_D32_FLOAT;
	rd.Flags = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
	CHECK("depth", ID3D12Device_CreateCommittedResource(c->dev, &util_default_heap, D3D12_HEAP_FLAG_NONE, &rd,
			D3D12_RESOURCE_STATE_DEPTH_WRITE, NULL, &IID_ID3D12Resource, (void **)&s->ds));
	param.ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
	param.Constants.Num32BitValues = 5;
	param.ShaderVisibility = D3D12_SHADER_VISIBILITY_VERTEX;
	if (more_root_sig(c, &param, 1, &s->rs))
		return 1;
	pd.pRootSignature = s->rs;
	pd.VS = (D3D12_SHADER_BYTECODE){ sm6_vs_rect, sizeof(sm6_vs_rect) };
	pd.PS = (D3D12_SHADER_BYTECODE){ sm6_draws_ps_red, sizeof(sm6_draws_ps_red) };
	pd.BlendState.RenderTarget[0].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL;
	pd.SampleMask = UINT_MAX;
	pd.RasterizerState.FillMode = D3D12_FILL_MODE_SOLID;
	pd.RasterizerState.CullMode = D3D12_CULL_MODE_NONE;
	pd.RasterizerState.DepthClipEnable = TRUE;
	pd.DepthStencilState.DepthEnable = TRUE;
	pd.DepthStencilState.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ALL;
	pd.DepthStencilState.DepthFunc = D3D12_COMPARISON_FUNC_LESS;
	pd.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
	pd.NumRenderTargets = 1;
	pd.RTVFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
	pd.DSVFormat = DXGI_FORMAT_D32_FLOAT;
	pd.SampleDesc.Count = 1;
	CHECK("red PSO", ID3D12Device_CreateGraphicsPipelineState(c->dev, &pd, &IID_ID3D12PipelineState, (void **)&s->red));
	pd.PS = (D3D12_SHADER_BYTECODE){ sm6_ps_rect, sizeof(sm6_ps_rect) };
	CHECK("white PSO", ID3D12Device_CreateGraphicsPipelineState(c->dev, &pd, &IID_ID3D12PipelineState, (void **)&s->white));
	return util_buffer(c, &util_readback_heap, sizeof(struct visibility_readback), D3D12_RESOURCE_FLAG_NONE,
			   D3D12_RESOURCE_STATE_COPY_DEST, &s->rb) ||
	       util_list(c, D3D12_COMMAND_LIST_TYPE_DIRECT, &s->alloc, &s->cl);
}

static void draw(ID3D12GraphicsCommandList *cl, float x, float y, float height, float z)
{
	float rect[5] = { x, y, x + 1, y + height, z };
	ID3D12GraphicsCommandList_SetGraphicsRoot32BitConstants(cl, 0, 5, rect, 0);
	ID3D12GraphicsCommandList_DrawInstanced(cl, 4, 1, 0, 0);
}

static int render(struct ctx *c, struct scene *s)
{
	D3D12_CPU_DESCRIPTOR_HANDLE rtv = ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(s->rtv_heap);
	D3D12_CPU_DESCRIPTOR_HANDLE dsv = ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(s->dsv_heap);
	D3D12_VIEWPORT vp = { 0, 0, SIDE, SIDE, 0, 1 };
	D3D12_RECT sc = { 0, 0, SIDE, SIDE };
	D3D12_TEXTURE_COPY_LOCATION src = { 0 }, dst = { 0 };
	D3D12_RANGE empty = { 0, 0 };
	const float black[4] = { 0, 0, 0, 1 };
	ID3D12GraphicsCommandList *cl = s->cl;
	UINT pass, i;
	void *p;
	int result;

	// An unwritten hidden query must not look like a valid zero.
	CHECK("seed", ID3D12Resource_Map(s->rb, 0, &empty, &p));
	memset(p, 0xa5, sizeof(struct visibility_readback));
	ID3D12Resource_Unmap(s->rb, 0, NULL);
	src.pResource = s->rt;
	src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
	dst.pResource = s->rb;
	dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
	dst.PlacedFootprint.Footprint = (D3D12_SUBRESOURCE_FOOTPRINT){ DXGI_FORMAT_R8G8B8A8_UNORM, SIDE, SIDE, 1, SIDE * 4 };
	ID3D12Device_CreateRenderTargetView(c->dev, s->rt, NULL, rtv);
	ID3D12Device_CreateDepthStencilView(c->dev, s->ds, NULL, dsv);
	ID3D12GraphicsCommandList_SetGraphicsRootSignature(cl, s->rs);
	ID3D12GraphicsCommandList_RSSetViewports(cl, 1, &vp);
	ID3D12GraphicsCommandList_RSSetScissorRects(cl, 1, &sc);
	ID3D12GraphicsCommandList_IASetPrimitiveTopology(cl, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
	for (pass = 0; pass < 2; pass++) {
		UINT64 offset = offsetof(struct visibility_readback, words) + (6 * pass + 1) * sizeof(UINT64);
		if (pass)
			util_transition(cl, s->rt, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
		ID3D12GraphicsCommandList_OMSetRenderTargets(cl, 1, &rtv, FALSE, &dsv);
		ID3D12GraphicsCommandList_ClearRenderTargetView(cl, rtv, black, 0, NULL);
		ID3D12GraphicsCommandList_ClearDepthStencilView(cl, dsv, D3D12_CLEAR_FLAG_DEPTH, 1.0f, 0, 0, NULL);
		ID3D12GraphicsCommandList_SetPipelineState(cl, s->red);
		draw(cl, pass ? 0 : -1, -1, 2, 0.25f);
		ID3D12GraphicsCommandList_SetPipelineState(cl, s->white);
		for (i = 0; i < 4; i++) {
			D3D12_QUERY_TYPE type = i < 2 ? D3D12_QUERY_TYPE_OCCLUSION : D3D12_QUERY_TYPE_BINARY_OCCLUSION;
			ID3D12GraphicsCommandList_BeginQuery(cl, s->queries, type, 4 * pass + i);
			draw(cl, (i & 1) ? 0 : -1, i < 2 ? -1 : 0, 1, 0.75f);
			ID3D12GraphicsCommandList_EndQuery(cl, s->queries, type, 4 * pass + i);
		}
		ID3D12GraphicsCommandList_ResolveQueryData(cl, s->queries, D3D12_QUERY_TYPE_OCCLUSION,
							   4 * pass, 2, s->rb, offset);
		ID3D12GraphicsCommandList_ResolveQueryData(cl, s->queries, D3D12_QUERY_TYPE_BINARY_OCCLUSION,
							   4 * pass + 2, 2, s->rb, offset + 2 * sizeof(UINT64));
		util_transition(cl, s->rt, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
		dst.PlacedFootprint.Offset = pass * AREA * sizeof(UINT);
		ID3D12GraphicsCommandList_CopyTextureRegion(cl, &dst, 0, 0, 0, &src, NULL);
	}
	if (util_run(c, cl))
		return 1;
	CHECK("visibility device", ID3D12Device_GetDeviceRemovedReason(c->dev));
	CHECK("readback", ID3D12Resource_Map(s->rb, 0, NULL, &p));
	result = check_visibility(p, util_occlusion_counted());
	ID3D12Resource_Unmap(s->rb, 0, &empty);
	return result;
}

int test_visibility(struct ctx *c)
{
	struct scene s = { 0 };
	int failed = prepare(c, &s) || render(c, &s);

	if (s.cl) ID3D12GraphicsCommandList_Release(s.cl);
	if (s.alloc) ID3D12CommandAllocator_Release(s.alloc);
	if (s.red) ID3D12PipelineState_Release(s.red);
	if (s.white) ID3D12PipelineState_Release(s.white);
	if (s.rs) ID3D12RootSignature_Release(s.rs);
	if (s.queries) ID3D12QueryHeap_Release(s.queries);
	if (s.rt) ID3D12Resource_Release(s.rt);
	if (s.ds) ID3D12Resource_Release(s.ds);
	if (s.rb) ID3D12Resource_Release(s.rb);
	if (s.rtv_heap) ID3D12DescriptorHeap_Release(s.rtv_heap);
	if (s.dsv_heap) ID3D12DescriptorHeap_Release(s.dsv_heap);
	if (failed)
		printf("visibility result=FAIL\n");
	return failed;
}
