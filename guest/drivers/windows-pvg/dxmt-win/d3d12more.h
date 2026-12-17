// SPDX-License-Identifier: MIT
//
// d3d12more's two files: the tests of d3d12more.c (ExecuteIndirect) and
// d3d12more_sync.c (queries, immediate writes, resolves, queues).

#ifndef D3D12MORE_H
#define D3D12MORE_H

#include "d3d12util.h"

#define GROUPS 4
#define WORDS (GROUPS * 64)

extern ID3D12RootSignature *uav_rs;
int bind_compute(struct ctx *c, ID3D12GraphicsCommandList *cl, ID3D12Resource *buf,
		 ID3D12DescriptorHeap **heap, ID3D12PipelineState **pso);
int read_words(ID3D12Resource *rb, UINT *words, UINT count);
int wrong_indices(const UINT *words);
int upload(struct ctx *c, const void *data, UINT bytes, ID3D12Resource **out);

int test_queries(struct ctx *c);
int test_immediate(struct ctx *c);
int test_queue_overflow(struct ctx *c);
int test_resolve(struct ctx *c);
int test_queues(struct ctx *c);
int test_copy_tiles(struct ctx *c);
int test_tile_texture(struct ctx *c, BOOL columns);
int test_tile_remap(struct ctx *c);
int test_footprints(struct ctx *c);
int test_occlusion(struct ctx *c);
int test_multipass(struct ctx *c);
int test_visibility(struct ctx *c);
int test_pipeline_library(struct ctx *c);
int test_layered(struct ctx *c);
int test_draws(struct ctx *c, const char *name);
int test_textures(struct ctx *c);
int test_placed_textures(struct ctx *c);
int place_pool(struct ctx *c);
int test_buffer_addresses(struct ctx *c);
int test_placed_buffers(struct ctx *c, BOOL upload_heap);
int test_placed_widths(struct ctx *c);
int test_indirect_routes(struct ctx *c, const char *name);
int test_function_churn(struct ctx *c);
int test_pipeline_churn(struct ctx *c);
int test_zero_fresh(struct ctx *c);
extern int more_draw_indirect;
void more_draw(struct ctx *c, ID3D12GraphicsCommandList *cl, UINT vertices, UINT instances, UINT start_vertex,
	       UINT start_instance);
int test_tessellation(struct ctx *c, const char *name);
HRESULT more_serialize_rs(const D3D12_VERSIONED_ROOT_SIGNATURE_DESC *desc, ID3DBlob **blob, ID3DBlob **err);
int more_root_sig_ia(struct ctx *c, ID3D12RootSignature **out);
HRESULT more_create_factory(REFIID riid, void **out);
unsigned long long more_ns(LARGE_INTEGER start, LARGE_INTEGER end, LARGE_INTEGER hz);
int test_present(struct ctx *c, const char *mode, const char *name);
int test_fences(struct ctx *c, const char *mode, const char *name);

// util_root_sig through d3d12more.c, whose copy of d3d12util.h's function
// pointers util_open filled.
int more_root_sig(struct ctx *c, const D3D12_ROOT_PARAMETER *params, UINT count, ID3D12RootSignature **out);

#endif
