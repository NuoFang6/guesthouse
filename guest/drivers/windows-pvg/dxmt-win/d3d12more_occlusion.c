// SPDX-License-Identifier: MIT
//
// d3d12more's occlusion queries (see d3d12more.c for the program): on a
// 64x64 target with a depth buffer, an occluder covers the left half at
// depth 0.5; then, each rectangle in its own query,
//   0 occlusion  the whole target at 0.75: only the right half passes, 2048
//   2 binary     the left half at 0.75: hidden behind the occluder, 0
//   3 binary     the right half at 0.6: in front of query 0's 0.75, 1
//   1 occlusion  the whole target at 0.25: in front of everything, 4096
//   4 occlusion  the left half, a copy (which ends the render pass), the
//                right half, both at 0.1: one query over two passes. The
//                driver answers such a query visible (at least 2^24);
//                RUXNUMD_OCCLUSION=raw shows what the device wrote: 4096 if
//                it adds a later pass's count, 2048 if it overwrites.
//   39999        the whole target at 0.05 in a heap of 40000 queries, past
//                the 32768 one visibility buffer holds: 4096
// The counts are exact: no multisampling, rectangle edges on pixel edges.
// They are checked under RUXNUMD_OCCLUSION=real (or =raw), the counting
// path. By default the driver answers every query visible, and the
// test checks that: every count non-zero, every binary answer 1.

#include "d3d12more.h"
#include "sm6/sm6_shaders.h"
#include <stddef.h>

#define SIZE 64

struct rect {
	float x0, y0, x1, y1, z;
};

static int make_pipeline(struct ctx *c, ID3D12RootSignature **rs, ID3D12PipelineState **pso)
{
	D3D12_ROOT_PARAMETER param;
	D3D12_GRAPHICS_PIPELINE_STATE_DESC pd;

	memset(&param, 0, sizeof(param));
	param.ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
	param.Constants.Num32BitValues = sizeof(struct rect) / 4;
	param.ShaderVisibility = D3D12_SHADER_VISIBILITY_VERTEX;
	if (more_root_sig(c, &param, 1, rs))
		return 1;
	memset(&pd, 0, sizeof(pd));
	pd.pRootSignature = *rs;
	pd.VS.pShaderBytecode = sm6_vs_rect;
	pd.VS.BytecodeLength = sizeof(sm6_vs_rect);
	pd.PS.pShaderBytecode = sm6_ps_rect;
	pd.PS.BytecodeLength = sizeof(sm6_ps_rect);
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
	CHECK("occlusion PSO", ID3D12Device_CreateGraphicsPipelineState(c->dev, &pd, &IID_ID3D12PipelineState, (void **)pso));
	return 0;
}

static int target(struct ctx *c, DXGI_FORMAT format, D3D12_RESOURCE_FLAGS flags, D3D12_RESOURCE_STATES state,
		  const D3D12_CLEAR_VALUE *clear, ID3D12Resource **out)
{
	D3D12_RESOURCE_DESC rd;

	memset(&rd, 0, sizeof(rd));
	rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
	rd.Width = SIZE;
	rd.Height = SIZE;
	rd.DepthOrArraySize = 1;
	rd.MipLevels = 1;
	rd.Format = format;
	rd.SampleDesc.Count = 1;
	rd.Flags = flags;
	CHECK("target", ID3D12Device_CreateCommittedResource(c->dev, &util_default_heap, D3D12_HEAP_FLAG_NONE, &rd,
							     state, clear, &IID_ID3D12Resource, (void **)out));
	return 0;
}

static void draw(ID3D12GraphicsCommandList *cl, const struct rect *r)
{
	ID3D12GraphicsCommandList_SetGraphicsRoot32BitConstants(cl, 0, sizeof(*r) / 4, r, 0);
	ID3D12GraphicsCommandList_DrawInstanced(cl, 4, 1, 0, 0);
}

int test_occlusion(struct ctx *c)
{
	static const struct rect occluder = { -1, -1, 0, 1, 0.5f };
	static const struct rect behind = { -1, -1, 1, 1, 0.75f };
	static const struct rect left_hidden = { -1, -1, 0, 1, 0.75f };
	static const struct rect right_front = { 0, -1, 1, 1, 0.6f };
	static const struct rect front = { -1, -1, 1, 1, 0.25f };
	static const struct rect left_near = { -1, -1, 0, 1, 0.1f };
	static const struct rect right_near = { 0, -1, 1, 1, 0.1f };
	static const struct rect nearest = { -1, -1, 1, 1, 0.05f };
	static const UINT64 want[4] = { 2048, 4096, 0, 1 };
	D3D12_DESCRIPTOR_HEAP_DESC rtv_hd = { D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 1, 0, 0 };
	D3D12_DESCRIPTOR_HEAP_DESC dsv_hd = { D3D12_DESCRIPTOR_HEAP_TYPE_DSV, 1, 0, 0 };
	D3D12_QUERY_HEAP_DESC qd = { D3D12_QUERY_HEAP_TYPE_OCCLUSION, 40000, 0 };
	D3D12_CLEAR_VALUE depth_clear;
	D3D12_VIEWPORT vp = { 0, 0, SIZE, SIZE, 0, 1 };
	D3D12_RECT sc = { 0, 0, SIZE, SIZE };
	const float black[4] = { 0, 0, 0, 1 };
	ID3D12DescriptorHeap *rtv_heap, *dsv_heap;
	ID3D12Resource *rt, *ds, *rb, *scratch, *source;
	ID3D12QueryHeap *queries;
	ID3D12RootSignature *rs;
	ID3D12PipelineState *pso;
	ID3D12CommandAllocator *alloc;
	ID3D12GraphicsCommandList *cl;
	D3D12_CPU_DESCRIPTOR_HANDLE rtv, dsv;
	UINT64 got[6];
	void *p;
	int i, wrong = 0;

	memset(&depth_clear, 0, sizeof(depth_clear));
	depth_clear.Format = DXGI_FORMAT_D32_FLOAT;
	depth_clear.DepthStencil.Depth = 1.0f;
	CHECK("RTV heap", ID3D12Device_CreateDescriptorHeap(c->dev, &rtv_hd, &IID_ID3D12DescriptorHeap, (void **)&rtv_heap));
	CHECK("DSV heap", ID3D12Device_CreateDescriptorHeap(c->dev, &dsv_hd, &IID_ID3D12DescriptorHeap, (void **)&dsv_heap));
	CHECK("query heap", ID3D12Device_CreateQueryHeap(c->dev, &qd, &IID_ID3D12QueryHeap, (void **)&queries));
	if (target(c, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
		   D3D12_RESOURCE_STATE_RENDER_TARGET, NULL, &rt) ||
	    target(c, DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_STATE_DEPTH_WRITE,
		   &depth_clear, &ds) ||
	    util_buffer(c, &util_readback_heap, sizeof(got), D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, &rb) ||
	    util_buffer(c, &util_default_heap, 256, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, &scratch) ||
	    util_buffer(c, &util_upload_heap, 256, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ, &source) ||
	    make_pipeline(c, &rs, &pso) || util_list(c, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &cl))
		return 1;
	rtv = ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(rtv_heap);
	dsv = ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(dsv_heap);
	ID3D12Device_CreateRenderTargetView(c->dev, rt, NULL, rtv);
	ID3D12Device_CreateDepthStencilView(c->dev, ds, NULL, dsv);

	ID3D12GraphicsCommandList_SetPipelineState(cl, pso);
	ID3D12GraphicsCommandList_SetGraphicsRootSignature(cl, rs);
	ID3D12GraphicsCommandList_RSSetViewports(cl, 1, &vp);
	ID3D12GraphicsCommandList_RSSetScissorRects(cl, 1, &sc);
	ID3D12GraphicsCommandList_OMSetRenderTargets(cl, 1, &rtv, FALSE, &dsv);
	ID3D12GraphicsCommandList_ClearRenderTargetView(cl, rtv, black, 0, NULL);
	ID3D12GraphicsCommandList_ClearDepthStencilView(cl, dsv, D3D12_CLEAR_FLAG_DEPTH, 1.0f, 0, 0, NULL);
	ID3D12GraphicsCommandList_IASetPrimitiveTopology(cl, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
	draw(cl, &occluder);
	ID3D12GraphicsCommandList_BeginQuery(cl, queries, D3D12_QUERY_TYPE_OCCLUSION, 0);
	draw(cl, &behind);
	ID3D12GraphicsCommandList_EndQuery(cl, queries, D3D12_QUERY_TYPE_OCCLUSION, 0);
	ID3D12GraphicsCommandList_BeginQuery(cl, queries, D3D12_QUERY_TYPE_BINARY_OCCLUSION, 2);
	draw(cl, &left_hidden);
	ID3D12GraphicsCommandList_EndQuery(cl, queries, D3D12_QUERY_TYPE_BINARY_OCCLUSION, 2);
	ID3D12GraphicsCommandList_BeginQuery(cl, queries, D3D12_QUERY_TYPE_BINARY_OCCLUSION, 3);
	draw(cl, &right_front);
	ID3D12GraphicsCommandList_EndQuery(cl, queries, D3D12_QUERY_TYPE_BINARY_OCCLUSION, 3);
	ID3D12GraphicsCommandList_BeginQuery(cl, queries, D3D12_QUERY_TYPE_OCCLUSION, 1);
	draw(cl, &front);
	ID3D12GraphicsCommandList_EndQuery(cl, queries, D3D12_QUERY_TYPE_OCCLUSION, 1);
	ID3D12GraphicsCommandList_BeginQuery(cl, queries, D3D12_QUERY_TYPE_OCCLUSION, 4);
	draw(cl, &left_near);
	ID3D12GraphicsCommandList_CopyBufferRegion(cl, scratch, 0, source, 0, 8);	// a copy: the pass ends
	draw(cl, &right_near);
	ID3D12GraphicsCommandList_EndQuery(cl, queries, D3D12_QUERY_TYPE_OCCLUSION, 4);
	ID3D12GraphicsCommandList_BeginQuery(cl, queries, D3D12_QUERY_TYPE_OCCLUSION, 39999);
	draw(cl, &nearest);
	ID3D12GraphicsCommandList_EndQuery(cl, queries, D3D12_QUERY_TYPE_OCCLUSION, 39999);
	ID3D12GraphicsCommandList_ResolveQueryData(cl, queries, D3D12_QUERY_TYPE_OCCLUSION, 0, 2, rb, 0);
	ID3D12GraphicsCommandList_ResolveQueryData(cl, queries, D3D12_QUERY_TYPE_BINARY_OCCLUSION, 2, 2, rb, 16);
	ID3D12GraphicsCommandList_ResolveQueryData(cl, queries, D3D12_QUERY_TYPE_OCCLUSION, 4, 1, rb, 32);
	ID3D12GraphicsCommandList_ResolveQueryData(cl, queries, D3D12_QUERY_TYPE_OCCLUSION, 39999, 1, rb, 40);
	if (util_run(c, cl))
		return 1;
	CHECK("map", ID3D12Resource_Map(rb, 0, NULL, &p));
	memcpy(got, p, sizeof(got));
	ID3D12Resource_Unmap(rb, 0, NULL);
	if (!util_occlusion_counted()) {
		for (i = 0; i < 6; i++)
			wrong += i == 2 || i == 3 ? got[i] != 1 : got[i] == 0;
		printf("occlusion queries (stand-in, all visible): %llu %llu, binary %llu %llu, %llu, %llu\n",
		       (unsigned long long)got[0], (unsigned long long)got[1], (unsigned long long)got[2],
		       (unsigned long long)got[3], (unsigned long long)got[4], (unsigned long long)got[5]);
		return wrong != 0;
	}
	for (i = 0; i < 4; i++)
		wrong += got[i] != want[i];
	printf("occlusion queries: %llu %llu, binary %llu %llu (want 2048 4096, 0 1); over two passes %llu "
	       "(visible: at least 16777216, raw: 4096 adds, 2048 overwrites); query 39999 %llu (want 4096)\n",
	       (unsigned long long)got[0], (unsigned long long)got[1], (unsigned long long)got[2],
	       (unsigned long long)got[3], (unsigned long long)got[4], (unsigned long long)got[5]);
	return wrong != 0 || got[4] < 2048 || got[5] != 4096;
}

// Each signed width is a separate render pass. Negative strips lie behind
// the cleared depth. Unequal widths distinguish a first-pass result from
// an overwrite even when both passes draw visible geometry.
static const int strips[][3] = {
	{ 16, 32 }, { 32, 16 }, { 16, -32 }, { -16, 32 }, { -16, -32 }, { 8, 16, 32 }
};
enum { CASES = ARRAYSIZE(strips), QUERIES = CASES * 2 };
static const UINT64 markers[2] = { 0x13572468abcdef01ull, 0xfedcba9876543210ull };

struct multipass_record {
	UINT64 left, result, right, split[2];
};

struct multipass_readback {
	UINT pixels[QUERIES][SIZE * SIZE];
	struct multipass_record records[QUERIES];
};

static int check_multipass(const struct multipass_readback *rb, BOOL real)
{
	// Each bit covers eight consecutive columns of the 64-pixel image.
	static const UINT masks[CASES] = { 0x3f, 0x3f, 0x03, 0x3c, 0, 0x7f };
	static const UINT counts[][CASES] = {
		{ 3072, 3072, 1024, 2048, 0, 3584 },
		{ 2048, 1024, 0, 2048, 0, 2048 },
		{ 1024, 2048, 1024, 0, 0, 512 }
	};
	static const char *names[] = { "ADD", "LAST", "FIRST" };
	const UINT64 guard = 0xa5a5a5a5a5a5a5a5ull;
	UINT pixels = 0, guards = 0, splits = 0, i, j;

	for (i = 0; i < QUERIES; i++) {
		const struct multipass_record *record = &rb->records[i];
		for (j = 0; j < SIZE * SIZE; j++) {
			UINT mask = 1u << ((j % SIZE) / 8);
			pixels += rb->pixels[i][j] != ((masks[i / 2] & mask) ? 0xffffffffu : 0xff000000u);
		}
		guards += record->left != guard;
		guards += record->right != guard;
		splits += record->split[0] != markers[0];
		splits += record->split[1] != (i / 2 == CASES - 1 ? markers[1] : guard);
	}
	printf("multipass v=1 mode=%s cases=%u pixels=%u pixel_errors=%u guard_errors=%u split_errors=%u\n",
	       real ? "real" : "raw", (UINT)CASES, (UINT)(QUERIES * SIZE * SIZE), pixels, guards, splits);
	for (i = 0; i < CASES; i++)
		printf("multipass case=%u count=%llu binary=%llu\n", i + 1,
		       (unsigned long long)rb->records[2 * i].result, (unsigned long long)rb->records[2 * i + 1].result);
	if (pixels || guards || splits)
		return 1;
	for (j = 0; j < ARRAYSIZE(counts); j++) {
		for (i = 0; i < CASES; i++)
			if (rb->records[2 * i].result != counts[j][i] ||
			    rb->records[2 * i + 1].result != (counts[j][i] != 0))
				break;
		if (i == CASES) {
			// Raw classifies the device. Real must add every pass.
			if (real && j != 0)
				return 1;
			printf("multipass result=%s\n", names[j]);
			return 0;
		}
	}
	return 1;
}

struct multipass_scene {
	ID3D12DescriptorHeap *rtv_heap, *dsv_heap;
	ID3D12Resource *rt, *ds, *rb, *source;
	ID3D12QueryHeap *queries;
	ID3D12RootSignature *rs;
	ID3D12PipelineState *pso;
	ID3D12CommandAllocator *alloc;
	ID3D12GraphicsCommandList *cl;
};

static int run_multipass(struct ctx *c, struct multipass_scene *s, BOOL real)
{
	D3D12_DESCRIPTOR_HEAP_DESC hd = { D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 1, 0, 0 };
	D3D12_QUERY_HEAP_DESC qd = { D3D12_QUERY_HEAP_TYPE_OCCLUSION, QUERIES, 0 };
	D3D12_VIEWPORT vp = { 0, 0, SIZE, SIZE, 0, 1 };
	D3D12_RECT sc = { 0, 0, SIZE, SIZE };
	const float black[4] = { 0, 0, 0, 1 };
	D3D12_CPU_DESCRIPTOR_HANDLE rtv, dsv;
	D3D12_TEXTURE_COPY_LOCATION src = { 0 }, dst = { 0 };
	D3D12_RANGE empty = { 0, 0 };
	ID3D12GraphicsCommandList *cl;
	UINT i, j;
	void *p;
	int result;

	CHECK("RTV heap", ID3D12Device_CreateDescriptorHeap(c->dev, &hd, &IID_ID3D12DescriptorHeap, (void **)&s->rtv_heap));
	hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_DSV;
	CHECK("DSV heap", ID3D12Device_CreateDescriptorHeap(c->dev, &hd, &IID_ID3D12DescriptorHeap, (void **)&s->dsv_heap));
	CHECK("query heap", ID3D12Device_CreateQueryHeap(c->dev, &qd, &IID_ID3D12QueryHeap, (void **)&s->queries));
	if (target(c, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
		   D3D12_RESOURCE_STATE_RENDER_TARGET, NULL, &s->rt) ||
	    target(c, DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_STATE_DEPTH_WRITE,
		   NULL, &s->ds) ||
	    util_buffer(c, &util_readback_heap, sizeof(struct multipass_readback), D3D12_RESOURCE_FLAG_NONE,
			D3D12_RESOURCE_STATE_COPY_DEST, &s->rb) ||
	    upload(c, markers, sizeof(markers), &s->source) || make_pipeline(c, &s->rs, &s->pso) ||
	    util_list(c, D3D12_COMMAND_LIST_TYPE_DIRECT, &s->alloc, &s->cl))
		return 1;
	CHECK("seed", ID3D12Resource_Map(s->rb, 0, &empty, &p));
	memset(p, 0xa5, sizeof(struct multipass_readback));
	ID3D12Resource_Unmap(s->rb, 0, NULL);
	rtv = ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(s->rtv_heap);
	dsv = ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(s->dsv_heap);
	ID3D12Device_CreateRenderTargetView(c->dev, s->rt, NULL, rtv);
	ID3D12Device_CreateDepthStencilView(c->dev, s->ds, NULL, dsv);
	src.pResource = s->rt;
	src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
	dst.pResource = s->rb;
	dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
	dst.PlacedFootprint.Footprint = (D3D12_SUBRESOURCE_FOOTPRINT){ DXGI_FORMAT_R8G8B8A8_UNORM, SIZE, SIZE, 1, SIZE * 4 };
	cl = s->cl;
	ID3D12GraphicsCommandList_SetPipelineState(cl, s->pso);
	ID3D12GraphicsCommandList_SetGraphicsRootSignature(cl, s->rs);
	ID3D12GraphicsCommandList_RSSetViewports(cl, 1, &vp);
	ID3D12GraphicsCommandList_RSSetScissorRects(cl, 1, &sc);
	ID3D12GraphicsCommandList_IASetPrimitiveTopology(cl, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
	for (i = 0; i < QUERIES; i++) {
		D3D12_QUERY_TYPE type = i & 1 ? D3D12_QUERY_TYPE_BINARY_OCCLUSION : D3D12_QUERY_TYPE_OCCLUSION;
		UINT64 base = offsetof(struct multipass_readback, records) + i * sizeof(struct multipass_record);
		float x = -1;

		if (i)
			util_transition(cl, s->rt, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
		ID3D12GraphicsCommandList_OMSetRenderTargets(cl, 1, &rtv, FALSE, &dsv);
		ID3D12GraphicsCommandList_ClearRenderTargetView(cl, rtv, black, 0, NULL);
		ID3D12GraphicsCommandList_ClearDepthStencilView(cl, dsv, D3D12_CLEAR_FLAG_DEPTH, 0.5f, 0, 0, NULL);
		ID3D12GraphicsCommandList_BeginQuery(cl, s->queries, type, i);
		for (j = 0; j < ARRAYSIZE(strips[0]) && strips[i / 2][j]; j++) {
			int width = strips[i / 2][j];
			struct rect r = { x, -1, x + abs(width) * (2.0f / SIZE), 1, width > 0 ? 0.25f : 0.75f };

			if (j) {
				UINT64 offset = (j - 1) * sizeof(UINT64);
				// The intervening blit ends the render pass and leaves a marker.
				ID3D12GraphicsCommandList_CopyBufferRegion(cl, s->rb,
					base + offsetof(struct multipass_record, split) + offset, s->source, offset, sizeof(UINT64));
			}
			draw(cl, &r);
			x = r.x1;
		}
		ID3D12GraphicsCommandList_EndQuery(cl, s->queries, type, i);
		ID3D12GraphicsCommandList_ResolveQueryData(cl, s->queries, type, i, 1, s->rb,
							 base + offsetof(struct multipass_record, result));
		util_transition(cl, s->rt, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
		dst.PlacedFootprint.Offset = i * SIZE * SIZE * sizeof(UINT);
		ID3D12GraphicsCommandList_CopyTextureRegion(cl, &dst, 0, 0, 0, &src, NULL);
	}
	if (util_run(c, cl))
		return 1;
	CHECK("multipass device", ID3D12Device_GetDeviceRemovedReason(c->dev));
	CHECK("map", ID3D12Resource_Map(s->rb, 0, NULL, &p));
	result = check_multipass(p, real);
	ID3D12Resource_Unmap(s->rb, 0, &empty);
	return result;
}

int test_multipass(struct ctx *c)
{
	struct multipass_scene s = { 0 };
	char value[16];
	DWORD n = GetEnvironmentVariableA("RUXNUMD_OCCLUSION", value, sizeof(value));
	BOOL real = n == 4 && !lstrcmpiA(value, "real");
	int failed;

	if (!real && (n != 3 || lstrcmpiA(value, "raw"))) {
		printf("multipass requires RUXNUMD_OCCLUSION=raw or real\n");
		return 1;
	}
	failed = run_multipass(c, &s, real);
	if (s.cl) ID3D12GraphicsCommandList_Release(s.cl);
	if (s.alloc) ID3D12CommandAllocator_Release(s.alloc);
	if (s.pso) ID3D12PipelineState_Release(s.pso);
	if (s.rs) ID3D12RootSignature_Release(s.rs);
	if (s.queries) ID3D12QueryHeap_Release(s.queries);
	if (s.source) ID3D12Resource_Release(s.source);
	if (s.rt) ID3D12Resource_Release(s.rt);
	if (s.ds) ID3D12Resource_Release(s.ds);
	if (s.rb) ID3D12Resource_Release(s.rb);
	if (s.rtv_heap) ID3D12DescriptorHeap_Release(s.rtv_heap);
	if (s.dsv_heap) ID3D12DescriptorHeap_Release(s.dsv_heap);
	if (failed)
		printf("multipass result=FAIL\n");
	return failed;
}
