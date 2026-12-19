// SPDX-License-Identifier: MIT
//
// WDDM Direct3D 12 user-mode driver (OpenAdapter12) for ruxnumd.dll.
// Implements D3D12DDI_SUPPORTED_0022 over DXMT's ruxnd3d12[_32].dll,
// ruxndxgi[_32].dll, and winemetal[32].dll, with zero-copy WDDM flips.

#ifndef RUXNWDDM_UMD12_H
#define RUXNWDDM_UMD12_H

#define COBJMACROS
#include "umd.h"
#include <d3d12umddi.h>
#include <d3d12.h>
#include <dxgi1_4.h>

#define UMD12_MOST_ELEMENTS	32
#ifndef RUXNUMD_VERSION
#define RUXNUMD_VERSION	"unknown"
#endif
// The feature level the inner DXMT device is made at.
#define UMD12_INNER_FEATURE_LEVEL	D3D_FEATURE_LEVEL_12_0
#define UMD12_FOURCC_DXBC	0x43425844u	// "DXBC", a whole container
#define UMD12_ASYNC_QUEUES	16	// queues of a device a present waits on (umd12_async.c)
#define UMD12_SURF_RTV_MAX	32

struct umd12_surf_rtv {
	SIZE_T cpu_ptr;
	ULONG64 token;
};

typedef struct umd12_adapter {
	D3D12DDI_HRTADAPTER runtime;
	D3DDDI_ADAPTERCALLBACKS callbacks;
	D3D12DDI_HRTTABLE cl_table;
	UINT64 ddi_version;
} UMD12_ADAPTER;

typedef struct umd12_device {
	UMD12_ADAPTER *adapter;
	D3D12DDI_HRTDEVICE runtime;
	const D3DDDI_DEVICECALLBACKS *kt;
	const D3D12DDI_CORELAYER_DEVICECALLBACKS_0022 *core;
	UINT interface_version;
	UINT runtime_version;
	ID3D12Device *inner;
	CRITICAL_SECTION lock;
	BOOL lock_ready;
	BOOL removed;
	struct umd12_command_queue *last_queue;
	ID3D12Resource *query_answers;	// umd12_query.c
	// Queues that complete fences without a drain (umd12_async.c), for a
	// present to wait on; under async_lock.
	SRWLOCK async_lock;
	struct umd12_command_queue *async_queues[UMD12_ASYNC_QUEUES];
	// RTV descriptors targeting shared display surfaces (umd_surfsync.c).
	SRWLOCK surf_rtv_lock;
	struct umd12_surf_rtv surf_rtvs[UMD12_SURF_RTV_MAX];
	volatile LONG surf_rtv_count;
	UINT rtv_inc;
} UMD12_DEVICE;

#define UMD12_HEAP_MAGIC	0x50414548u	// "HEAP", first word of a UMD12_HEAP

typedef struct umd12_heap {
	UINT magic;
	ID3D12Heap *inner;
	ID3D12Resource *mapped_buf;
	struct umd12_resource *committed_res;
	D3D12_HEAP_DESC desc;
	D3DKMT_HANDLE allocation;
	void *mapped;
	UINT map_refs;
	UINT64 next_offset;
} UMD12_HEAP;

typedef struct umd12_resource {
	ID3D12Resource *inner;
	UMD12_HEAP *heap;
	D3D12DDI_HRTRESOURCE runtime;
	D3D12_RESOURCE_DESC desc;
	D3DKMT_HANDLE allocation;
	D3DKMT_HANDLE kernel_resource;
	ULONG64 surface_token;
	BOOL primary;
	BOOL owns_inner;
	// A swap chain buffer the display cannot show as it is: the BGRA8
	// texture over its surface, drawn at each present (umd12_present_convert.c).
	ID3D12Resource *display;
	struct tile_mapping *tiles;
} UMD12_RESOURCE;

typedef struct umd12_descriptor_heap {
	ID3D12DescriptorHeap *inner;
	D3D12_DESCRIPTOR_HEAP_TYPE type;
	UINT increment;
	D3D12_CPU_DESCRIPTOR_HANDLE cpu_start;
	D3D12_GPU_DESCRIPTOR_HANDLE gpu_start;
} UMD12_DESCRIPTOR_HEAP;

typedef struct umd12_root_signature {
	ID3D12RootSignature *inner;
	ULONG64 hash;	// of the serialized blob, as the dump names it
	struct umd12_tr_rs *trace;	// its tables, under RUXNUMD_TRACE_FRAME (umd12_trace_pso.c)
} UMD12_ROOT_SIGNATURE;

typedef struct umd12_shader {
	void *dxbc;
	SIZE_T bytes;
	ULONG64 hash;	// of the runtime's code, as the log and the dump name it
} UMD12_SHADER;

typedef struct umd12_blend_state {
	D3D12_BLEND_DESC desc;
} UMD12_BLEND_STATE;

typedef struct umd12_rasterizer_state {
	D3D12_RASTERIZER_DESC desc;
} UMD12_RASTERIZER_STATE;

typedef struct umd12_depth_stencil_state {
	D3D12_DEPTH_STENCIL_DESC desc;
} UMD12_DEPTH_STENCIL_STATE;

typedef struct umd12_element_layout {
	D3D12_INPUT_ELEMENT_DESC elements[UMD12_MOST_ELEMENTS];
	UINT input_regs[UMD12_MOST_ELEMENTS];
	UINT count;
} UMD12_ELEMENT_LAYOUT;

typedef struct umd12_pipeline_state {
	ID3D12PipelineState *inner;
	struct umd12_tr_pso *trace;	// what it was made with, under RUXNUMD_TRACE_FRAME
} UMD12_PIPELINE_STATE;

typedef struct umd12_command_allocator {
	ID3D12CommandAllocator *inner;
	D3D12_COMMAND_LIST_TYPE type;
} UMD12_COMMAND_ALLOCATOR;

#define UMD12_CL_SYNC_MAX	4
#define UMD12_Q_SYNC_MAX	8

typedef struct umd12_command_list {
	ID3D12GraphicsCommandList *inner;
	UMD12_DEVICE *dev;
	D3D12DDI_HRTCOMMANDLIST runtime;
	D3D12_COMMAND_LIST_TYPE type;
	UINT node_mask;
	BOOL has_present;
	BOOL closed;
	struct umd12_tr_list *trace;	// its record and targets (umd12_trace_rec.c)
	ID3D12GraphicsCommandList2 *inner2;	// owned on first use, retained across Reset
	ULONG64 write_tokens[UMD12_CL_SYNC_MAX];
	UINT write_token_count;
	ULONG64 release_tokens[UMD12_CL_SYNC_MAX];
	UINT release_token_count;
} UMD12_COMMAND_LIST;

// DDI 0040 and later: a command pool is what an allocator was, without a
// list type; it holds an inner allocator per type, made when a list of
// that type first records into it. A recorder points a list at a pool.
#define UMD12_LIST_TYPES	4	// direct, bundle, compute, copy

typedef struct umd12_command_pool {
	ID3D12CommandAllocator *by_type[UMD12_LIST_TYPES];
} UMD12_COMMAND_POOL;

typedef struct umd12_command_recorder {
	UMD12_COMMAND_POOL *pool;
} UMD12_COMMAND_RECORDER;

#define UMD12_OWN_SLOTS	3	// own lists in flight under RUXNUMD_ASYNC_SUBMIT=1, one otherwise

struct umd12_overlay_slot {
	ID3D12Resource *upload;
	UINT capacity;
	UINT64 submitted;
};

typedef struct umd12_command_queue {
	ID3D12CommandQueue *inner;
	ID3D12Fence *internal_fence;
	HANDLE internal_event;
	UINT64 internal_value;
	HANDLE kernel_ctx;
	D3D12DDI_HRTCOMMANDQUEUE runtime;
	UMD12_DEVICE *dev;
	D3D12_COMMAND_LIST_TYPE type;
	struct tile_commands *tiles;
	struct umd12_async *async;	// NULL: drained after every submit (umd12_async.c)
	struct umd12_overlay_slot overlay[UMD12_OWN_SLOTS];
	ULONG64 active_writes[UMD12_Q_SYNC_MAX];
	UINT active_write_count;
	struct umd_frame_cap frame_cap;	// umd_framecap.c
} UMD12_COMMAND_QUEUE;

typedef struct umd12_fence {
	D3D12DDI_FENCE ddi;
	UINT64 last_value;
} UMD12_FENCE;

typedef struct umd12_query_heap {
	// With neither, resolve from the device's shared fixed answers.
	ID3D12QueryHeap *inner;	// counted occlusion or GPU timestamps
	UINT64 *stamps;		// CPU timestamp fallback only
	UINT count;
} UMD12_QUERY_HEAP;

typedef struct umd12_command_signature {
	ID3D12CommandSignature *inner;
} UMD12_COMMAND_SIGNATURE;

// umd12_stubs.c: the tables' "nothing" entries, logged by name.
enum umd12_stub_table {
	UMD12_STUBS_CORE,
	UMD12_STUBS_CL3D,
	UMD12_STUBS_QUEUE,
	UMD12_STUBS_OTHER,
};
void umd12_fill_stubs(void *table, SIZE_T bytes, enum umd12_stub_table t);
const char *umd12_caps_name(UINT type);

// umd12_diag.c: what RUXNUMD_LOG and RUXNUMD_SHADER_DUMP ask for.
HRESULT umd12_ret(const char *ddi, HRESULT hr);
ULONG64 umd12_note_rootsig(const void *blob, SIZE_T bytes);
// umd12_tiled.c: bytes per texel, or per block with *block its width.
UINT umd12_element_bytes(DXGI_FORMAT f, UINT *block);
BOOL umd12_tile_footprint(DXGI_FORMAT format, UINT w, UINT h,
			  D3D12DDIARG_PHYSICAL_SUBRESOURCE_PITCHED_LAYOUT *layout);

// umd12_stats.c: per-frame counts (RUXNUMD_FRAME_STATS=1) and first-use
// lines (RUXNUMD_LOG), both written to the RUXNUMD_LOG log.
enum umd12_stat {
	UMD12_ST_EXECUTE, UMD12_ST_LISTS, UMD12_ST_DRAW, UMD12_ST_DRAW_INDEXED, UMD12_ST_DISPATCH,
	UMD12_ST_INDIRECT, UMD12_ST_RT_SETS, UMD12_ST_RT_MOST, UMD12_ST_CLEAR_RTV, UMD12_ST_CLEAR_DSV,
	UMD12_ST_CLEAR_UAV, UMD12_ST_BARRIERS, UMD12_ST_BARRIERS_DROPPED, UMD12_ST_COPY_BUFFER,
	UMD12_ST_COPY_TEXTURE, UMD12_ST_COPY_RESOURCE, UMD12_ST_RESOLVE, UMD12_ST_SET_HEAPS,
	UMD12_ST_TABLES, UMD12_ST_PSO_SETS, UMD12_ST_DESC_COPY_CALLS, UMD12_ST_DESC_COPIED,
	UMD12_ST_SIGNALS, UMD12_ST_WAITS, UMD12_ST_DRAIN_US, UMD12_ST_VIEW_ONE_SLICE,
	UMD12_ST_MARKS, UMD12_ST_MARKS_MOST, UMD12_ST_BOUND_WAITS, UMD12_ST_BOUND_US, UMD12_ST_MARK_TIMEOUTS,
	UMD12_ST_PRESENT_ORDERS, UMD12_ST_BUFFER_TILES, UMD12_ST_TEXTURE_TILES,
	UMD12_STATS
};
extern BOOL umd12_stats_on;
extern BOOL umd12_profile_on; // Application counters without diagnostic pixel readbacks.
extern BOOL umd12_timeline_on;
void umd12_time_placement(LONG64 start, LONG64 end);

static inline LONG64 umd12_now(void)
{
	LARGE_INTEGER qpc;

	QueryPerformanceCounter(&qpc);
	return qpc.QuadPart;
}
extern volatile LONG umd12_stat_counts[UMD12_STATS];
void umd12_stats_init(void);
void umd12_stat_most(enum umd12_stat s, UINT value);
void umd12_first(enum umd12_stat s, const char *what, ULONG64 a, ULONG64 b);
// Returns whether this present's line was written; *frame its number.
BOOL umd12_stats_frame(LONG *frame);
// A time between two events, counted by bucket in the frame line (umd12_stats.c).
enum umd12_gap { UMD12_GAP_PRESENTS, UMD12_GAP_MARK_DONE, UMD12_GAP_SIGNALS, UMD12_GAP_SIGNAL_CALL, UMD12_GAP_INNER_DONE, UMD12_GAPS };
void umd12_stats_gap(enum umd12_gap kind, UINT us);
// umd12_probe.c: the presented resource and five of its texels, every 60th
// present (RUXNUMD_FRAME_STATS=1), copied by a command list of the
// driver's own, which the frame trace's readback uses too.
void umd12_probe_present(UMD12_COMMAND_LIST *cl, struct umd12_command_queue *q, UMD12_RESOURCE *src);
ID3D12GraphicsCommandList *umd12_own_list_begin(UMD12_DEVICE *dev);
BOOL umd12_own_list_run(struct umd12_command_queue *q);
// Runs it without waiting when the queue completes fences on its own
// (umd12_async.c); its slot is waited for when it comes round again.
BOOL umd12_own_list_run_marked(struct umd12_command_queue *q);
UINT umd12_own_list_slot(void);
void umd12_own_list_forget_queue(struct umd12_command_queue *q);

static inline void umd12_count(enum umd12_stat s, UINT n)
{
	if (umd12_stats_on)
		InterlockedExchangeAdd(&umd12_stat_counts[s], (LONG)n);
}

// umd12_heaplog.c: every CreateHeapAndResource and its size query, raw.
void umd12_log_heap_res_sizes(const D3D12DDIARG_CREATEHEAP_0001 *heap_args,
			      const D3D12DDIARG_CREATERESOURCE_0003 *res_args,
			      D3D12DDI_HEAP_AND_RESOURCE_SIZES sizes);
void umd12_log_heap_res_call(const D3D12DDIARG_CREATEHEAP_0001 *heap_args, D3D12DDI_HHEAP hheap,
			     D3D12DDI_HRTRESOURCE hrt, const D3D12DDIARG_CREATERESOURCE_0003 *res_args,
			     D3D12DDI_HRESOURCE hres);
void umd12_log_heap_res_result(const UMD12_HEAP *heap, const UMD12_RESOURCE *r,
			       const UMD12_HEAP *placement, HRESULT hr);

// umd12_psolog.c: a pipeline the inner device refused, described in the log.
void umd12_log_compute_made(const UMD12_ROOT_SIGNATURE *rs, const UMD12_SHADER *cs);
void umd12_log_graphics_made(const UMD12_ROOT_SIGNATURE *rs, const UMD12_SHADER *const stages[5]);
// The FAIL lines end with the inner device's reason (umd_inner_error_take).
void umd12_log_compute_fail(HRESULT hr, const UMD12_ROOT_SIGNATURE *rs, const UMD12_SHADER *cs);
void umd12_log_graphics_fail(HRESULT hr, const D3D12_GRAPHICS_PIPELINE_STATE_DESC *gd,
			     const UMD12_ROOT_SIGNATURE *rs, const UMD12_SHADER *const stages[5]);
void umd12_log_caps(const D3D12DDIARG_GETCAPS *args, HRESULT hr);

// umd12_standin.c: RUXNUMD_PSO_STANDIN=1, a pipeline that draws nothing in
// place of one the inner device refused.
extern volatile LONG umd12_standin_count;
BOOL umd12_standin_on(void);
HRESULT umd12_standin_compute(UMD12_DEVICE *dev, const D3D12_COMPUTE_PIPELINE_STATE_DESC *failed,
			      ID3D12PipelineState **out);
HRESULT umd12_standin_graphics(UMD12_DEVICE *dev, const D3D12_GRAPHICS_PIPELINE_STATE_DESC *failed,
			       ID3D12PipelineState **out);

// umd12_adapter.c
__declspec(dllexport) HRESULT APIENTRY OpenAdapter12(D3D12DDIARG_OPENADAPTER *args);

// umd12_inner.c
HRESULT umd12_inner_create_device(UMD12_DEVICE *dev);
HRESULT umd12_inner_serialize_rootsig(const D3D12_VERSIONED_ROOT_SIGNATURE_DESC *desc, ID3DBlob **blob);
BOOL umd12_inner_hdr10(void);
BOOL umd12_inner_logic_op(void);
BOOL umd12_inner_timestamps(void);
BOOL umd12_inner_surface_next(UINT width, UINT height);
BOOL umd12_inner_surface_import_next(ULONG64 token, UINT width, UINT height);
ULONG64 umd12_inner_surface_token(void);
BOOL umd12_inner_work_lost(UMD12_DEVICE *dev);
void umd12_lock(UMD12_DEVICE *dev);
void umd12_unlock(UMD12_DEVICE *dev);
HRESULT umd12_error(UMD12_DEVICE *dev, HRESULT hr, const char *what);

static inline D3D12_RESOURCE_STATES umd12_res_states(D3D12DDI_RESOURCE_STATES s)
{
	return (D3D12_RESOURCE_STATES)s;
}

// umd_dxbc.c
void *umd_dxbc_build(const UINT *code, const D3D11_1DDIARG_STAGE_IO_SIGNATURES *sig, BOOL pixel,
		     SIZE_T *bytes);

// umd12_device.c
void umd12_fill_device_core(D3D12DDI_DEVICE_FUNCS_CORE_0022 *f);
SIZE_T APIENTRY umd12_calc_private_device_size(D3D12DDI_HADAPTER adapter,
						const D3D12DDIARG_CALCPRIVATEDEVICESIZE *args);
HRESULT APIENTRY umd12_create_device(D3D12DDI_HADAPTER adapter,
				     const D3D12DDIARG_CREATEDEVICE_0003 *args);
void APIENTRY umd12_destroy_device(D3D12DDI_HDEVICE h);
HRESULT APIENTRY umd12_create_queue(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATECOMMANDQUEUE_0001 *args);

// umd12_resource.c
void umd12_fill_resource_funcs(D3D12DDI_DEVICE_FUNCS_CORE_0022 *f);
void APIENTRY umd12_check_res_alloc_info(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATERESOURCE_0003 *res,
					 D3D12DDI_RESOURCE_OPTIMIZATION_FLAGS flags, UINT32 align_rest,
					 UINT node_mask, D3D12DDI_RESOURCE_ALLOCATION_INFO_0022 *out);
D3D12DDI_HEAP_AND_RESOURCE_SIZES APIENTRY umd12_calc_heap_res_sizes(
	D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATEHEAP_0001 *heap_args,
	const D3D12DDIARG_CREATERESOURCE_0003 *res_args);
HRESULT APIENTRY umd12_create_heap_res(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATEHEAP_0001 *heap_args,
				       D3D12DDI_HHEAP hheap, D3D12DDI_HRTRESOURCE hrt,
				       const D3D12DDIARG_CREATERESOURCE_0003 *res_args,
				       const D3D12DDI_CLEAR_VALUES *cv, D3D12DDI_HRESOURCE hres);
D3D12DDI_HEAP_AND_RESOURCE_SIZES APIENTRY umd12_calc_opened_sizes(D3D12DDI_HDEVICE h,
								  const D3D12DDIARG_OPENHEAP_0003 *args);
HRESULT APIENTRY umd12_open_heap_res(D3D12DDI_HDEVICE h, const D3D12DDIARG_OPENHEAP_0003 *args,
				     D3D12DDI_HHEAP hheap, D3D12DDI_HRTRESOURCE hrt, D3D12DDI_HRESOURCE hres);

// umd12_state.c
void umd12_fill_state_funcs(D3D12DDI_DEVICE_FUNCS_CORE_0022 *f);
void umd12_create_shader(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATE_SHADER_0010 *args,
			 D3D12DDI_HSHADER hs, BOOL is_pixel, const char *ddi);
HRESULT APIENTRY umd12_create_pso(D3D12DDI_HDEVICE h, const D3D12DDIARG_CREATE_PIPELINE_STATE_0010 *args,
				  D3D12DDI_HPIPELINESTATE hpso, D3D12DDI_HRTPIPELINESTATE hrt);

// umd12_cmdlist.c
void umd12_fill_cmdlist_device_funcs(D3D12DDI_DEVICE_FUNCS_CORE_0022 *f);
D3D12_COMMAND_LIST_TYPE umd12_cl_type(D3D12DDI_COMMAND_LIST_TYPE t, D3D12DDI_COMMAND_QUEUE_FLAGS qf);
void APIENTRY umd12_destroy_cl(D3D12DDI_HDEVICE h, D3D12DDI_HCOMMANDLIST hcl);
void umd12_fill_cmdlist_3d(D3D12DDI_COMMAND_LIST_FUNCS_3D_0022 *f);

// umd12_cmdqueue.c
void umd12_fill_cmdqueue_core(D3D12DDI_COMMAND_QUEUE_FUNCS_CORE_0001 *f);
void umd12_queue_drain(UMD12_COMMAND_QUEUE *q);
void umd12_cl_note_write(UMD12_COMMAND_LIST *cl, ULONG64 token);
void umd12_cl_note_release(UMD12_COMMAND_LIST *cl, ULONG64 token);
void umd12_cl_note_transition(UMD12_COMMAND_LIST *cl, const UMD12_RESOURCE *r,
			      D3D12_RESOURCE_STATES before, D3D12_RESOURCE_STATES after);
void umd12_surf_rtv_set(UMD12_DEVICE *dev, SIZE_T cpu_ptr, ULONG64 token);
void umd12_surf_rtv_copy_simple(UMD12_DEVICE *dev, SIZE_T dst, SIZE_T src, UINT count);
void umd12_cl_note_rtv(UMD12_COMMAND_LIST *cl, SIZE_T cpu_ptr);
void umd12_cl_note_rtvs(UMD12_COMMAND_LIST *cl, UINT count, const D3D12DDI_CPU_DESCRIPTOR_HANDLE *rtvs,
			BOOL single_handle);
void umd12_q_write_acquire(UMD12_COMMAND_QUEUE *q, ULONG64 token);
void umd12_q_write_release(UMD12_COMMAND_QUEUE *q, ULONG64 token, UINT64 mark_v);
void umd12_q_write_release_all(UMD12_COMMAND_QUEUE *q);

// umd12_async.c: RUXNUMD_ASYNC_SUBMIT=1, fences completed without a drain.
extern BOOL umd12_async_on;
void umd12_async_init(void);
void umd12_async_queue_start(UMD12_COMMAND_QUEUE *q);
void umd12_async_queue_stop(UMD12_COMMAND_QUEUE *q);
UINT64 umd12_async_mark(UMD12_COMMAND_QUEUE *q);
BOOL umd12_async_wait(UMD12_COMMAND_QUEUE *q, UINT64 value, HANDLE event);
BOOL umd12_async_order_present(UMD12_DEVICE *dev, UMD12_COMMAND_QUEUE *q);
void umd12_async_release_write(UMD12_COMMAND_QUEUE *q, ULONG64 token, UINT64 mark_v);

// umd12_pipelib.c: pipeline libraries, kept empty.
void umd12_fill_pipeline_library(D3D12DDI_DEVICE_FUNCS_CORE_0022 *f);

// umd12_tiled.c: tiled resources tier 2 over fully committed memory.
BOOL umd12_tiles_update(UMD12_COMMAND_QUEUE *q, UMD12_RESOURCE *r, UINT regions,
			 const D3D12DDI_TILED_RESOURCE_COORDINATE *starts, const D3D12DDI_TILE_REGION_SIZE *sizes,
			 UMD12_HEAP *heap, UINT ranges, const D3D12DDI_TILE_RANGE_FLAGS *modes,
			 const UINT *offsets, const UINT *counts, D3D12DDI_TILE_MAPPING_FLAGS flags);
void umd12_tiles_invalidate(UMD12_COMMAND_QUEUE *q, UMD12_RESOURCE *r);
void umd12_tiles_init(UMD12_RESOURCE *r);
void umd12_tiles_free(UMD12_RESOURCE *r);
void umd12_tiles_queue_free(UMD12_COMMAND_QUEUE *q);
HRESULT umd12_create_reserved(UMD12_DEVICE *dev, UMD12_RESOURCE *r,
			      const D3D12DDIARG_CREATERESOURCE_0003 *res_args);
void umd12_fill_tiled_device(D3D12DDI_DEVICE_FUNCS_CORE_0022 *f);
void umd12_fill_tiled_queue(D3D12DDI_COMMAND_QUEUE_FUNCS_CORE_0001 *f);

// umd12_ddi0082.c and umd12_cmdpool.c: the DDI 0082, 0088/0089, and 0094 tables.
void umd12_fill_device_core_0080(D3D12DDI_DEVICE_FUNCS_CORE_0080 *f);
void umd12_fill_device_core_0088(D3D12DDI_DEVICE_FUNCS_CORE_0088 *f);
void umd12_fill_cmdlist_3d_0074(D3D12DDI_COMMAND_LIST_FUNCS_3D_0074 *f);
void umd12_fill_cmdlist_3d_0088(D3D12DDI_COMMAND_LIST_FUNCS_3D_0088 *f);
void umd12_fill_cmdlist_3d_0094(D3D12DDI_COMMAND_LIST_FUNCS_3D_0094 *f);
void umd12_fill_pools_0080(D3D12DDI_DEVICE_FUNCS_CORE_0080 *f);
void umd12_fill_reset_0074(D3D12DDI_COMMAND_LIST_FUNCS_3D_0074 *f);

// umd12_query.c: queries and the newer tables' smaller list calls.
HRESULT umd12_query_heap_init(UMD12_DEVICE *dev, UMD12_QUERY_HEAP *qh, const D3D12_QUERY_HEAP_DESC *desc);
void umd12_query_destroy(UMD12_DEVICE *dev);
void umd12_fill_queries(D3D12DDI_COMMAND_LIST_FUNCS_3D_0022 *f);
void umd12_fill_cmdlist_extras_0074(D3D12DDI_COMMAND_LIST_FUNCS_3D_0074 *f);

// umd12_present_convert.c: buffers of other formats shown through BGRA8,
// and GPU-only windowed Blt copies into the compositor surface.
BOOL umd12_present_convertible(const D3D12_RESOURCE_DESC *rd);
HRESULT umd12_present_make_display(UMD12_DEVICE *dev, UMD12_RESOURCE *r);
BOOL umd12_present_convert(UMD12_DEVICE *dev, struct umd12_command_queue *q, UMD12_RESOURCE *src);
void umd12_present_forget(ID3D12Resource *display);
void umd12_blt_forget(ULONG64 token);
BOOL umd12_blt_copy_queue(UMD12_DEVICE *dev, struct umd12_command_queue *q, UMD12_RESOURCE *src);

// umd12_present.c
void APIENTRY umd12_cl_present(D3D12DDI_HCOMMANDLIST hcl, D3D12DDI_HCOMMANDQUEUE hq,
			       const D3D12DDIARG_PRESENT_0001 *args,
			       D3D12DDI_PRESENT_0003 *out);
void APIENTRY umd12_cl_blt(D3D12DDI_HCOMMANDLIST hcl, const D3D12DDIARG_BLT *args);
void umd12_fill_dxgi(void *table, SIZE_T bytes);

#endif
