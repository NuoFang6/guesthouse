// SPDX-License-Identifier: MIT
//
// ExecuteCommandLists returns without waiting for the device (on by default;
// set RUXNUMD_ASYNC_SUBMIT=0 to opt out), and Direct3D 12 fences still mean
// "the work is done".
//
// Why a drain was needed. The runtime never calls this driver's SignalFence
// at the DDI version it uses (r144: no "signals" in the frame stats); it
// signals a fence through the queue's kernel context, and dxgkrnl's
// scheduler signals it once every earlier packet of that context is done.
// The work itself does not go through that context: winemetal hands it to
// the device through the process's own Kosmodrom context, so the kernel
// context holds nothing, and the fence would complete at once. Hence the
// drain at the end of every ExecuteCommandLists (umd12_queue_drain).
//
// What is done instead, per ExecuteCommandLists (a "mark"):
//  1. the inner DXMT queue signals its internal fence with the next value
//     v, as the drain did; DXMT's fence reaches v when winemetal's retire
//     thread has seen the device complete every command buffer before it
//     (wm_commands.c: one ring per process, completed in commit order; a
//     refused buffer, one the device did not finish within 10 s, and a ring
//     that stopped all count as completed, with the reason in the log);
//  2. the queue's kernel context is made to wait on the GPU, in dxgkrnl's
//     scheduler, for a monitored fence of this queue to reach v + 1;
//  3. a thread of this queue (completer, below) signals that fence from
//     the CPU with done + 1 whenever the internal fence reaches done.
// The runtime's own Signal, a present and anything else the runtime puts in
// that context after the mark wait behind it; nothing else does.
//
// Why not a late DMA completion in the kernel driver instead (the first
// plan): ruxnwddm has one node, and a DMA completion is reported per node
// as "everything up to fence N is done" (DXGKARGCB_NOTIFY_INTERRUPT_DATA
// DmaCompleted.SubmissionFenceId). Holding one submission back holds back
// every later one of every process, the compositor's included. A GPU wait
// on a monitored fence holds back only its own context. The kernel driver
// is not changed by this file at all.
//
// Threads. Marks, the bound and present orders run on the runtime's
// calling threads; the completer is one thread per queue, made at queue
// creation, ended at its destruction. The completer calls only the inner
// fence (GetCompletedValue, SetEventOnCompletion: DXMT's, thread-safe) and
// the runtime's SignalSynchronizationObjectFromCpuCb. That callback is
// tried once from the completer before any wait is queued; if it fails the
// queue drains as before. a->issued is written by marks (interlocked) and
// read by the completer; a->signalled is written only by the completer.
// The device's list of queues is under dev->async_lock (an SRW lock).
//
// Failures, each ending in the 147 behaviour or in a completed fence:
//  - no kernel context, no callbacks, no monitored fence, no thread, or the
//    trial signal failed: the queue has no a; it drains after every submit;
//  - the inner Signal or the GPU wait call failed at a mark: that submit is
//    drained (mark returns 0), said once;
//  - the device does not complete a value within 10 s (the drain's own
//    limit): the completer signals everything issued, counted as "marks
//    completed by timeout" and said; the fence then lies as a drain that
//    timed out did;
//  - a CPU signal fails: said, retried at the next wake (the context's later
//    packets wait until it succeeds: the only case that can hold a fence);
//  - the process ends: the threads end with it and dxgkrnl destroys the
//    context and the fence; nothing outside the process waited on them;
//  - queue destruction: the queue is drained first (umd12_device.c), then
//    the completer signals everything and ends, then the fence goes.
// Bound: at most ASYNC_MOST_MARKS marks of a queue not yet completed; the
// next submit waits for the oldest (frame stats "bound waits", "bound wait
// us").
//
// What must stay right, and why it does:
//  - A readback mapped after the program waited on its fence: the fence
//    completes only after the kernel fence reached v + 1, which the
//    completer signals only once DXMT's fence reached v, which happens only
//    once winemetal's retire thread saw the device complete every command
//    buffer up to the copy (in commit order). The same chain the drain
//    waited on, ending in the program's wait instead of ours.
//  - Query resolves: GPU copies (umd12_query.c), ordered on the device like
//    any copy; timestamps are written from values taken at recording.
//  - The present: its work (the present list's copy, executed through this
//    file's mark, and the BGRA8 conversion, marked by
//    umd12_own_list_run_marked) is handed to the device before the present
//    returns, so it reaches the device in order after the frame's; the
//    present itself is queued in a kernel context that waits for every mark
//    of the device's queues (umd12_async_order_present), so the kernel shows
//    the surface only once that work is done. The caller does not wait at
//    all (the drain at the present is gone), except at the conversion's
//    slot ring: the conversion three presents back must be done.
//  - Function deletion (wm_fndelete.c) keys on completion as winemetal's
//    retire thread sees it, which this file does not change.
//  - Object deletes: winemetal defers deleting an object a command buffer
//    in flight may use until that buffer retires (wm_objects.c
//    wm_defer_destroy; pipelines, samplers and depth-stencil states until
//    nothing is in flight), and a delete goes on the same ring after the
//    work. A program deletes its objects only after its fence, which is
//    honest here. What changes: with work always in flight those deferred
//    kinds wait longer; running out of numbers already drains and retries
//    (winemetal_pvg.c).
//  - The driver's own probe and trace lists still drain (umd12_probe.c,
//    umd12_trace.c).

#include "umd12.h"

#define ASYNC_MOST_MARKS	16	// as DXMT's 32 command buffers a queue, two a submit
#define ASYNC_PENDING_WRITES	32
#define ASYNC_TIMEOUT_MS	10000	// as umd12_queue_drain's wait
#define ASYNC_STOP_MS		30000

BOOL umd12_async_on;

struct umd12_pending_write {
	ULONG64 token;
	UINT64 fence_val;
};

struct umd12_async {
	UMD12_COMMAND_QUEUE *q;
	D3DKMT_HANDLE fence;		// the kernel's monitored fence, at internal value + 1
	volatile LONG64 issued;		// the last internal value a GPU wait was queued for
	volatile LONG64 signalled;	// the last internal value signalled to the kernel
	HANDLE wake;			// completer: a new mark, or stop
	HANDLE done;			// completer: the inner fence reached a value
	HANDLE room;			// the submitter's wait at the bound
	HANDLE ready;			// the completer's trial signal done
	HANDLE thread;
	volatile LONG stop;
	volatile LONG trial_ok;
	LONG timeouts, signal_failures;
	LONG64 marks, bound_waits;
	SRWLOCK write_lock;
	struct umd12_pending_write pending_writes[ASYNC_PENDING_WRITES];
	UINT pending_write_count;
	LARGE_INTEGER issued_at[64];	// RUXNUMD_FRAME_STATS: when value v % 64 was marked
};

void umd12_async_init(void)
{
	char value[4];
	DWORD n = GetEnvironmentVariableA("RUXNUMD_ASYNC_SUBMIT", value, sizeof(value));

	umd12_async_on = !(n == 1 && value[0] == '0');
}

static UINT us_since(const LARGE_INTEGER *start)
{
	LARGE_INTEGER end, f;

	QueryPerformanceCounter(&end);
	QueryPerformanceFrequency(&f);
	// MulDiv: no 64-bit division in the 32-bit build (no CRT helpers).
	return (UINT)MulDiv((int)(end.QuadPart - start->QuadPart), 1000000, (int)f.QuadPart);
}

static HANDLE runtime_of(UMD12_COMMAND_QUEUE *q)
{
	return (HANDLE)q->dev->runtime.handle;
}

// The kernel fence to internal value v (+1: the fence starts at 0, which the
// trial signal confirms as "nothing yet").
static BOOL kernel_signal(struct umd12_async *a, UINT64 v)
{
	D3DDDICB_SIGNALSYNCHRONIZATIONOBJECTFROMCPU s;
	UINT64 value = v + 1;
	HRESULT hr;

	umd_zero(&s, sizeof(s));
	s.ObjectCount = 1;
	s.ObjectHandleArray = &a->fence;
	s.FenceValueArray = &value;
	hr = a->q->dev->kt->pfnSignalSynchronizationObjectFromCpuCb(runtime_of(a->q), &s);
	if (SUCCEEDED(hr))
		return TRUE;
	if (InterlockedIncrement(&a->signal_failures) <= 4)
		umd_logf("umd12 async: FAILED to signal the queue's kernel fence to %u: hr=%x", v, (ULONG64)(ULONG)hr);
	return FALSE;
}

static void release_pending_writes(struct umd12_async *a, UINT64 up_to)
{
	ULONG64 toks[ASYNC_PENDING_WRITES];
	UINT i = 0, n = 0;

	AcquireSRWLockExclusive(&a->write_lock);
	while (i < a->pending_write_count) {
		if (a->pending_writes[i].fence_val <= up_to) {
			toks[n++] = a->pending_writes[i].token;
			a->pending_writes[i] = a->pending_writes[--a->pending_write_count];
		} else {
			i++;
		}
	}
	ReleaseSRWLockExclusive(&a->write_lock);
	for (i = 0; i < n; i++)
		umd_surfsync_write_end(toks[i]);
}

// Signals the kernel fence as far as the inner fence has come, then waits
// for the next value, a new mark or stop.
static DWORD WINAPI completer(void *arg)
{
	struct umd12_async *a = arg;
	ID3D12Fence *inner = a->q->internal_fence;
	UINT64 signalled = 0;

	InterlockedExchange(&a->trial_ok, kernel_signal(a, 0));
	SetEvent(a->ready);
	if (!a->trial_ok)
		return 0;
	SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
	for (;;) {
		UINT64 issued = (UINT64)InterlockedCompareExchange64(&a->issued, 0, 0);
		UINT64 done = ID3D12Fence_GetCompletedValue(inner);
		DWORD r;

		LARGE_INTEGER before;

		// Release completed write locks before waking dxgkrnl/DWM so DWM
		// sees writers == 0 immediately when it latches the frame.
		if (a->pending_write_count)
			release_pending_writes(a, done);
		if (umd12_stats_on && done > signalled) {
			UINT64 v;

			for (v = signalled + 1; v <= done && done - signalled < 64; v++)
				umd12_stats_gap(UMD12_GAP_INNER_DONE, us_since(&a->issued_at[v & 63]));
			QueryPerformanceCounter(&before);
		}
		if (done > signalled && kernel_signal(a, done)) {
			if (umd12_stats_on) {
				static LARGE_INTEGER last;
				UINT64 v;

				umd12_stats_gap(UMD12_GAP_SIGNAL_CALL, us_since(&before));
				for (v = signalled + 1; v <= done && done - signalled < 64; v++)
					umd12_stats_gap(UMD12_GAP_MARK_DONE, us_since(&a->issued_at[v & 63]));
				if (last.QuadPart)
					umd12_stats_gap(UMD12_GAP_SIGNALS, us_since(&last));
				QueryPerformanceCounter(&last);
			}
			signalled = done;
			InterlockedExchange64(&a->signalled, (LONG64)signalled);
		}
		if (signalled >= issued) {
			if (a->stop) {
				release_pending_writes(a, ~0ull);
				return 0;
			}
			WaitForSingleObject(a->wake, INFINITE);
			continue;
		}
		if (done > signalled) {
			// The signal failed: again after a pause, not in a spin.
			WaitForSingleObject(a->wake, 1);
			continue;
		}
		if (FAILED(ID3D12Fence_SetEventOnCompletion(inner, signalled + 1, a->done))) {
			WaitForSingleObject(a->wake, 1);
			continue;
		}
		r = WaitForSingleObject(a->done, ASYNC_TIMEOUT_MS);
		if (r == WAIT_OBJECT_0 || ID3D12Fence_GetCompletedValue(inner) > signalled)
			continue;
		// Ten seconds and nothing: as the drain gave up, so does this,
		// for everything issued.
		InterlockedIncrement(&a->timeouts);
		umd12_count(UMD12_ST_MARK_TIMEOUTS, 1);
		umd_logf("umd12 async: the device did not complete value %u of a queue in 10 s; %u marks completed "
			 "unfinished", signalled + 1, issued - signalled);
		release_pending_writes(a, issued);
		if (kernel_signal(a, issued)) {
			signalled = issued;
			InterlockedExchange64(&a->signalled, (LONG64)signalled);
		}
	}
}

static void forget(struct umd12_async *a)
{
	UMD12_DEVICE *dev = a->q->dev;
	D3DDDICB_DESTROYSYNCHRONIZATIONOBJECT d;

	if (a->fence && dev->kt->pfnDestroySynchronizationObjectCb) {
		d.hSyncObject = a->fence;
		dev->kt->pfnDestroySynchronizationObjectCb(runtime_of(a->q), &d);
	}
	if (a->thread)
		CloseHandle(a->thread);
	if (a->wake)
		CloseHandle(a->wake);
	if (a->done)
		CloseHandle(a->done);
	if (a->room)
		CloseHandle(a->room);
	if (a->ready)
		CloseHandle(a->ready);
	umd_free(a);
}

static BOOL list_add(UMD12_DEVICE *dev, UMD12_COMMAND_QUEUE *q)
{
	UINT i;

	AcquireSRWLockExclusive(&dev->async_lock);
	for (i = 0; i < UMD12_ASYNC_QUEUES; i++) {
		if (!dev->async_queues[i]) {
			dev->async_queues[i] = q;
			break;
		}
	}
	ReleaseSRWLockExclusive(&dev->async_lock);
	return i < UMD12_ASYNC_QUEUES;
}

static void list_remove(UMD12_DEVICE *dev, UMD12_COMMAND_QUEUE *q)
{
	UINT i;

	AcquireSRWLockExclusive(&dev->async_lock);
	for (i = 0; i < UMD12_ASYNC_QUEUES; i++)
		if (dev->async_queues[i] == q)
			dev->async_queues[i] = NULL;
	ReleaseSRWLockExclusive(&dev->async_lock);
}

// At queue creation, after its kernel context: the queue's monitored fence
// and completer. Without the switch nothing is made.
void umd12_async_queue_start(UMD12_COMMAND_QUEUE *q)
{
	const D3DDDI_DEVICECALLBACKS *kt;
	D3DDDICB_CREATESYNCHRONIZATIONOBJECT2 so;
	struct umd12_async *a;
	HRESULT hr;

	if (!umd12_async_on || !q || !q->dev || !q->kernel_ctx || !q->internal_fence)
		return;
	kt = q->dev->kt;
	if (!kt || !kt->pfnCreateSynchronizationObject2Cb || !kt->pfnSignalSynchronizationObjectFromCpuCb ||
	    !kt->pfnWaitForSynchronizationObjectFromGpuCb || !kt->pfnDestroySynchronizationObjectCb) {
		umd_logf("umd12 async: the runtime gives no fence callbacks; the queue drains after every submit");
		return;
	}
	a = umd_alloc(sizeof(*a));
	if (!a)
		return;
	umd_zero(a, sizeof(*a));
	a->q = q;
	a->issued = (LONG64)q->internal_value;
	a->signalled = (LONG64)q->internal_value;
	umd_zero(&so, sizeof(so));
	so.Info.Type = D3DDDI_MONITORED_FENCE;
	so.Info.MonitoredFence.InitialFenceValue = 0;
	hr = kt->pfnCreateSynchronizationObject2Cb(runtime_of(q), &so);
	if (SUCCEEDED(hr))
		a->fence = so.hSyncObject;
	a->wake = CreateEventW(NULL, FALSE, FALSE, NULL);
	a->done = CreateEventW(NULL, FALSE, FALSE, NULL);
	a->room = CreateEventW(NULL, FALSE, FALSE, NULL);
	a->ready = CreateEventW(NULL, TRUE, FALSE, NULL);
	if (FAILED(hr) || !a->fence || !a->wake || !a->done || !a->room || !a->ready ||
	    q->internal_value) {
		umd_logf("umd12 async: no monitored fence for the queue (hr=%x); it drains after every submit",
			 (ULONG64)(ULONG)hr);
		forget(a);
		return;
	}
	a->thread = CreateThread(NULL, 0, completer, a, 0, NULL);
	if (!a->thread || WaitForSingleObject(a->ready, ASYNC_TIMEOUT_MS) != WAIT_OBJECT_0 || !a->trial_ok) {
		umd_logf("umd12 async: the completer could not signal the fence; the queue drains after every submit");
		if (a->thread && WaitForSingleObject(a->thread, ASYNC_TIMEOUT_MS) != WAIT_OBJECT_0)
			return;	// still running: a is left to it
		forget(a);
		return;
	}
	q->async = a;
	if (!list_add(q->dev, q)) {
		// Other contexts cannot wait on an unlisted queue. Complete its
		// submissions synchronously before returning to the application.
		umd12_async_queue_stop(q);
		umd_logf("umd12 async: more than %u queues; this queue drains after every submit",
			 (ULONG64)UMD12_ASYNC_QUEUES);
		return;
	}
	umd_logf("umd12 async: queue %X completes its fences on its own (at most %u marks outstanding)",
		 (ULONG64)(ULONG_PTR)q, (ULONG64)ASYNC_MOST_MARKS);
}

// At queue destruction, after its drain and before its kernel context goes.
void umd12_async_queue_stop(UMD12_COMMAND_QUEUE *q)
{
	struct umd12_async *a = q ? q->async : NULL;

	if (!a)
		return;
	list_remove(q->dev, q);
	umd12_own_list_forget_queue(q);
	InterlockedExchange(&a->stop, 1);
	SetEvent(a->wake);
	q->async = NULL;
	umd_logf("umd12 async: queue %X ends: %u marks, %u bound waits, %u completed by timeout, %u failed signals",
		 (ULONG64)(ULONG_PTR)q, (ULONG64)a->marks, (ULONG64)a->bound_waits, (ULONG64)a->timeouts,
		 (ULONG64)a->signal_failures);
	umd_surfsync_log_stats("d3d12");
	if (WaitForSingleObject(a->thread, ASYNC_STOP_MS) != WAIT_OBJECT_0) {
		umd_logf("umd12 async: the completer of queue %X did not end; left running", (ULONG64)(ULONG_PTR)q);
		return;
	}
	release_pending_writes(a, ~0ull);
	forget(a);
}

void umd12_async_release_write(UMD12_COMMAND_QUEUE *q, ULONG64 token, UINT64 mark_v)
{
	struct umd12_async *a = q ? q->async : NULL;

	if (!token)
		return;
	if (!a || !q->internal_fence || ID3D12Fence_GetCompletedValue(q->internal_fence) >= mark_v) {
		umd_surfsync_write_end(token);
		return;
	}
	AcquireSRWLockExclusive(&a->write_lock);
	if (ID3D12Fence_GetCompletedValue(q->internal_fence) >= mark_v) {
		ReleaseSRWLockExclusive(&a->write_lock);
		umd_surfsync_write_end(token);
		return;
	}
	if (a->pending_write_count < ASYNC_PENDING_WRITES) {
		a->pending_writes[a->pending_write_count].token = token;
		a->pending_writes[a->pending_write_count].fence_val = mark_v;
		a->pending_write_count++;
		ReleaseSRWLockExclusive(&a->write_lock);
		SetEvent(a->wake);
		return;
	}
	ReleaseSRWLockExclusive(&a->write_lock);
	umd12_async_wait(q, mark_v, q->internal_event);
	umd_surfsync_write_end(token);
}

// Waits on the CPU until the queue's internal fence reaches value, at most
// the drain's 10 s. event: the caller's own auto-reset event.
BOOL umd12_async_wait(UMD12_COMMAND_QUEUE *q, UINT64 value, HANDLE event)
{
	UINT64 done;
	DWORD start;

	if (!q || !q->internal_fence)
		return FALSE;
	done = ID3D12Fence_GetCompletedValue(q->internal_fence);
	if (done >= value)
		return done != ~0ull;	// device removed
	start = GetTickCount();
	if (!event || FAILED(ID3D12Fence_SetEventOnCompletion(q->internal_fence, value, event)))
		return FALSE;
	// A registration from a timed-out wait can signal late. The target
	// stays registered, so keep the original deadline and check the fence.
	for (;;) {
		DWORD elapsed = GetTickCount() - start;

		if (elapsed >= ASYNC_TIMEOUT_MS || WaitForSingleObject(event, ASYNC_TIMEOUT_MS - elapsed) != WAIT_OBJECT_0)
			return FALSE;
		done = ID3D12Fence_GetCompletedValue(q->internal_fence);
		if (done >= value)
			return done != ~0ull;
	}
}

// At the end of an ExecuteCommandLists, in place of the drain: the value
// marked, or 0 when the queue must drain instead.
UINT64 umd12_async_mark(UMD12_COMMAND_QUEUE *q)
{
	static volatile LONG said;
	struct umd12_async *a = q ? q->async : NULL;
	D3DDDICB_WAITFORSYNCHRONIZATIONOBJECTFROMGPU w;
	UINT64 v, kernel_value, outstanding;
	HRESULT hr;

	if (!a)
		return 0;
	v = ++q->internal_value;
	if (umd12_stats_on)
		QueryPerformanceCounter(&a->issued_at[v & 63]);
	hr = ID3D12CommandQueue_Signal(q->inner, q->internal_fence, v);
	if (SUCCEEDED(hr)) {
		kernel_value = v + 1;
		umd_zero(&w, sizeof(w));
		w.hContext = q->kernel_ctx;
		w.ObjectCount = 1;
		w.ObjectHandleArray = &a->fence;
		w.MonitoredFenceValueArray = &kernel_value;
		hr = q->dev->kt->pfnWaitForSynchronizationObjectFromGpuCb(runtime_of(q), &w);
	}
	if (FAILED(hr)) {
		if (!InterlockedExchange(&said, 1))
			umd_logf("umd12 async: FAILED to mark a submit (hr=%x); drained instead", (ULONG64)(ULONG)hr);
		return 0;
	}
	InterlockedExchange64(&a->issued, (LONG64)v);
	SetEvent(a->wake);
	a->marks++;
	umd12_count(UMD12_ST_MARKS, 1);
	outstanding = v - (UINT64)InterlockedCompareExchange64(&a->signalled, 0, 0);
	umd12_stat_most(UMD12_ST_MARKS_MOST, (UINT)outstanding);
	if (outstanding > ASYNC_MOST_MARKS &&
	    ID3D12Fence_GetCompletedValue(q->internal_fence) < v - ASYNC_MOST_MARKS) {
		LARGE_INTEGER start;

		QueryPerformanceCounter(&start);
		umd12_async_wait(q, v - ASYNC_MOST_MARKS, a->room);
		a->bound_waits++;
		umd12_count(UMD12_ST_BOUND_WAITS, 1);
		umd12_count(UMD12_ST_BOUND_US, us_since(&start));
	}
	return v;
}

// Before a present on q's kernel context: that context waits on the GPU for
// every mark of the device's queues (the frame may have been drawn on
// another queue than the one the present names). FALSE: the caller drains.
// Each mark already queued its wait on its own context before publishing
// issued. Only other queues with published marks need another wait here.
BOOL umd12_async_order_present(UMD12_DEVICE *dev, UMD12_COMMAND_QUEUE *q)
{
	D3DDDICB_WAITFORSYNCHRONIZATIONOBJECTFROMGPU w;
	D3DKMT_HANDLE fences[UMD12_ASYNC_QUEUES];
	UINT64 values[UMD12_ASYNC_QUEUES];
	UINT i, n = 0;
	HRESULT hr;

	if (!dev || !q || !q->async)
		return FALSE;
	AcquireSRWLockShared(&dev->async_lock);
	for (i = 0; i < UMD12_ASYNC_QUEUES; i++) {
		struct umd12_async *a = dev->async_queues[i] ? dev->async_queues[i]->async : NULL;

		if (a && dev->async_queues[i] != q) {
			UINT64 issued = (UINT64)InterlockedCompareExchange64(&a->issued, 0, 0);

			// The trial signal reached 1 before this queue joined the list.
			if (issued) {
				fences[n] = a->fence;
				values[n++] = issued + 1;
			}
		}
	}
	ReleaseSRWLockShared(&dev->async_lock);
	if (n) {
		umd_zero(&w, sizeof(w));
		w.hContext = q->kernel_ctx;
		w.ObjectCount = n;
		w.ObjectHandleArray = fences;
		w.MonitoredFenceValueArray = values;
		hr = dev->kt->pfnWaitForSynchronizationObjectFromGpuCb(runtime_of(q), &w);
		if (FAILED(hr))
			return FALSE;
	}
	umd12_count(UMD12_ST_PRESENT_ORDERS, 1);
	return TRUE;
}
