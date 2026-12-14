// SPDX-License-Identifier: MIT
//
// WDDM Direct3D 12 queue submission and fence synchronization.

#include "umd12_trace.h"

// Synchronous submissions and signals wait here. RUXNUMD_FRAME_STATS counts the time.
void umd12_queue_drain(UMD12_COMMAND_QUEUE *q)
{
	LARGE_INTEGER start = { 0 };
	UINT64 v;

	if (!q || !q->inner || !q->internal_fence || !q->internal_event)
		return;
	if (umd12_stats_on)
		QueryPerformanceCounter(&start);
	v = ++q->internal_value;
	if (FAILED(ID3D12CommandQueue_Signal(q->inner, q->internal_fence, v)))
		return;
	if (ID3D12Fence_GetCompletedValue(q->internal_fence) < v) {
		if (SUCCEEDED(ID3D12Fence_SetEventOnCompletion(q->internal_fence, v,
							       q->internal_event)))
			WaitForSingleObject(q->internal_event, 10000);
	}
	if (umd12_stats_on) {
		LARGE_INTEGER end, f;

		QueryPerformanceCounter(&end);
		QueryPerformanceFrequency(&f);
		// MulDiv: no 64-bit division in the 32-bit build (no CRT helpers).
		umd12_count(UMD12_ST_DRAIN_US, (UINT)MulDiv((int)(end.QuadPart - start.QuadPart), 1000000,
							      (int)f.QuadPart));
	}
}

static BOOL traced_execute(UMD12_COMMAND_QUEUE *q, UINT count, const D3D12DDI_HCOMMANDLIST *lists,
			   UMD12_COMMAND_LIST **cls)
{
	UINT i, n = 0;

	// Keep the original indices for tracing, including missing lists.
	for (i = 0; i < count; i++) {
		cls[i] = lists[i].pDrvPrivate;
		if (cls[i] && cls[i]->inner)
			n++;
	}
	umd12_count(UMD12_ST_LISTS, n);
	return umd12_tr_execute(q, count, cls);
}

static void APIENTRY q_execute12(D3D12DDI_HCOMMANDQUEUE hq, UINT count,
				 const D3D12DDI_HCOMMANDLIST *lists)
{
	UMD12_COMMAND_QUEUE *q = hq.pDrvPrivate;
	union {
		ID3D12CommandList *inner[64];
		UMD12_COMMAND_LIST *cls[64];
	} stack;
	void *heap = NULL;
	BOOL views;

	if (!q || !q->inner || !count || !lists)
		return;
	// DXMT starts a commit per ExecuteCommandLists. Preserve the whole
	// batch, borrowing the same scratch for the optional trace first.
	if (count > ARRAYSIZE(stack.inner)) {
		SIZE_T bytes;

		if (__builtin_mul_overflow(count, sizeof(stack.inner[0]), &bytes) || !(heap = umd_alloc(bytes))) {
			umd12_error(q->dev, E_OUTOFMEMORY, "umd12 ExecuteCommandLists scratch");
			return;
		}
	}
	umd12_count(UMD12_ST_EXECUTE, 1);
	views = umd12_views_on;
	if (!views || !traced_execute(q, count, lists, heap ? heap : stack.cls)) {
		ID3D12CommandList **inner = heap ? heap : stack.inner;
		UINT i, n = 0;

		for (i = 0; i < count; i++) {
			UMD12_COMMAND_LIST *cl = lists[i].pDrvPrivate;

			if (cl && cl->inner)
				inner[n++] = (ID3D12CommandList *)cl->inner;
		}
		if (!views)
			umd12_count(UMD12_ST_LISTS, n);
		if (n)
			ID3D12CommandQueue_ExecuteCommandLists(q->inner, n, inner);
	}
	if (heap)
		umd_free(heap);
	// The runtime signals its fences through the queue's kernel context,
	// which this work does not pass through: drained here, or, under
	// RUXNUMD_ASYNC_SUBMIT=1, marked in that context (umd12_async.c).
	if (!umd12_async_mark(q))
		umd12_queue_drain(q);
}

static void APIENTRY q_signal_fence12(D3D12DDI_HCOMMANDQUEUE hq, D3D12DDIARG_FENCE_OPERATION *op)
{
	UMD12_COMMAND_QUEUE *q = hq.pDrvPrivate;

	umd12_count(UMD12_ST_SIGNALS, 1);
	umd12_queue_drain(q);
	if (op) {
		UMD12_FENCE *f = op->Fence.pDrvPrivate;

		if (f)
			f->last_value = op->Value;
		op->PhysicalAdapterMask = 1;
	}
}

// Nothing to wait for: every queue is idle after each submit and signal
// (umd12_queue_drain), so a wait on another queue's fence is already met.
static void APIENTRY q_wait_fence12(D3D12DDI_HCOMMANDQUEUE hq, D3D12DDIARG_FENCE_OPERATION *op)
{
	UNREFERENCED_PARAMETER(hq);
	umd12_count(UMD12_ST_WAITS, 1);
	if (op)
		op->PhysicalAdapterMask = 1;
}

void umd12_fill_cmdqueue_core(D3D12DDI_COMMAND_QUEUE_FUNCS_CORE_0001 *f)
{
	f->pfnExecuteCommandLists = q_execute12;
	f->pfnSignalFence = q_signal_fence12;
	f->pfnWaitForFence = q_wait_fence12;
	umd12_fill_tiled_queue(f);
}
