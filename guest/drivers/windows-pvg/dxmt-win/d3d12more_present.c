// SPDX-License-Identifier: MIT
//
// d3d12more's present tests (only when named), through a real window and
// flip swap chain:
//   frametimes: measure the time spent in Present(1) and the intervals
//     between returns, with a fence after every present. Two extra frames
//     check the driver's converted surface outside the measurement.
//   queuedframes: compare one and two frames in flight in ABBA order.
//     Check the final measured frame and two extra frames after draining.
//   pacing: keep a single allocator and compare Present(1) with Present(0)
//     in ABBA order. Signal a separate fence after Execute, before Present.
// The other tests use FRAMES frames each:
//   present10, present8, present16f: the back buffer (R10G10B10A2_UNORM,
//     the Wukong benchmark's format 24; R8G8B8A8_UNORM; R16G16B16A16_FLOAT)
//     cleared blue and the left half drawn red into it directly;
//   tracepresent: what the benchmark seems to do, small: the left half
//     drawn red into an R10G10B10A2 texture of its own (cleared to zero),
//     that texture copied to the back buffer, then presented.
// After the last present the back buffer is copied out and a texel of each
// half printed and checked (the tester screenshots the window too). Under
// the system driver the screen side is judged as well: every one of these
// formats is shown through a BGRA8 companion texture over the display
// surface (ruxnwddm's umd12_present_convert.c), and two texels of it are
// read through the driver's RuxnPresentCompanionTexels: left red is
// ffff0000, right blue ff0000ff (tracepresent's right is 00000000) as BGRA8
// words; a missing companion fails. A swap chain format the runtime refuses
// here is said and the group fails.
//
// Under the system driver with RUXNUMD_TRACE_FRAME=2 and RUXNUMD_LOG set,
// it also reads the driver's log afterwards and expects the frame trace
// there (ruxnwddm's umd12_trace*.c): frame 2 begins and ends, its lists'
// calls (a draw, a copy, the present), and after it the texture drawn into
// and the presented buffer each with 128 of 256 grid texels non-zero (the
// left half). Without those switches the log is not checked, and says so.

#include "d3d12more.h"
#include "sm6/sm6_draws.h"

#define SIDE 64
#define FRAMES 4
#define CODE(a) { a, sizeof(a) }

static LRESULT CALLBACK wndproc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp)
{
	return DefWindowProcW(hwnd, msg, wp, lp);
}

static int make_pipeline(struct ctx *c, ID3D12RootSignature *rs, DXGI_FORMAT format, ID3D12PipelineState **pso)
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
	pd.RTVFormats[0] = format;
	pd.SampleDesc.Count = 1;
	return FAILED(ID3D12Device_CreateGraphicsPipelineState(c->dev, &pd, &IID_ID3D12PipelineState, (void **)pso));
}

// Counts the lines of the driver's log holding every one of the texts.
static unsigned log_lines(const char *text, const char *a, const char *b)
{
	unsigned count = 0;
	const char *line = text;

	while (line && *line) {
		const char *end = strchr(line, '\n');
		size_t n = end ? (size_t)(end - line) : strlen(line);
		char copy[2048];

		if (n >= sizeof(copy))
			n = sizeof(copy) - 1;
		memcpy(copy, line, n);
		copy[n] = 0;
		if (strstr(copy, a) && (!b || strstr(copy, b)))
			count++;
		line = end ? end + 1 : NULL;
	}
	return count;
}

static char *read_log(void)
{
	char path[MAX_PATH];
	HANDLE f;
	DWORD size, got = 0;
	char *text;

	if (!GetEnvironmentVariableA("RUXNUMD_LOG", path, sizeof(path)))
		return NULL;
	f = CreateFileA(path, GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, NULL, OPEN_EXISTING, 0, NULL);
	if (f == INVALID_HANDLE_VALUE)
		return NULL;
	size = GetFileSize(f, NULL);
	text = size != INVALID_FILE_SIZE ? malloc((size_t)size + 1) : NULL;
	if (text && !ReadFile(f, text, size, &got, NULL))
		got = 0;
	CloseHandle(f);
	if (text)
		text[got] = 0;
	return text;
}

// The screen side: the BGRA8 companion the driver drew at the last present
// (or native 'RGhA' direct HDR scanout for R16G16B16A16_FLOAT).
typedef unsigned(__cdecl *companion_fn)(unsigned, unsigned, unsigned, unsigned, unsigned *);

static companion_fn companion_reader(void)
{
	HMODULE umd = GetModuleHandleA(sizeof(void *) == 8 ? "ruxnumd.dll" : "ruxnumd32.dll");

	return umd ? (companion_fn)(void *)GetProcAddress(umd, "RuxnPresentCompanionTexels") : NULL;
}

static int check_companion(const char *mode, const char *name, DXGI_FORMAT format, BOOL via_copy)
{
	companion_fn texels;
	unsigned out[2] = { 0, 0 }, want_left = 0xffff0000u, want_right = via_copy ? 0u : 0xff0000ffu;

	if (strcmp(mode, "system")) {
		printf("%s: the screen side not judged (the companion is the system driver's)\n", name);
		return 0;
	}
	texels = companion_reader();
	if (!texels || !texels(8, SIDE / 2, SIDE - 8, SIDE / 2, out)) {
		if (texels && format == DXGI_FORMAT_R16G16B16A16_FLOAT) {
			printf("%s: presented natively over an RGhA surface (no BGRA8 companion needed)\n", name);
			return 0;
		}
		printf("%s: FAIL: no BGRA8 companion was drawn at the present (%s)\n", name,
		       texels ? "the driver has none" : "no RuxnPresentCompanionTexels in the driver");
		return 1;
	}
	printf("%s: the screen side (BGRA8 companion over the surface) reads %08x on the left, %08x on the right "
	       "(want %08x and %08x)\n", name, out[0], out[1], want_left, want_right);
	if (out[0] != want_left || out[1] != want_right) {
		printf("%s: FAIL: the companion is not the drawn picture\n", name);
		return 1;
	}
	return 0;
}

static int check_log(const char *mode)
{
	char value[16];
	unsigned begins, ends, draws, copies, presents, grids;
	char *text;

	if (strcmp(mode, "system") || !GetEnvironmentVariableA("RUXNUMD_TRACE_FRAME", value, sizeof(value)) ||
	    strcmp(value, "2")) {
		printf("tracepresent: the frame trace not checked (it wants system, RUXNUMD_TRACE_FRAME=2 and "
		       "RUXNUMD_LOG)\n");
		return 0;
	}
	text = read_log();
	if (!text) {
		printf("tracepresent: FAIL: no driver log to read (RUXNUMD_LOG)\n");
		return 1;
	}
	begins = log_lines(text, "umd12 trace frame 2 begins", NULL);
	ends = log_lines(text, "umd12 trace frame 2 ends", NULL);
	draws = log_lines(text, "    DrawInstanced vertices 3", NULL);
	copies = log_lines(text, "    CopyResource to res", NULL);
	presents = log_lines(text, "    Present: source res", NULL);
	grids = log_lines(text, "umd12 trace frame 2 after:", "grid: 128 of 256");
	printf("tracepresent: log lines: frame 2 begins %u, ends %u; draws %u, copies %u, presents %u recorded; "
	       "after it %u resources with 128 of 256 grid texels set\n", begins, ends, draws, copies, presents, grids);
	free(text);
	// The present's line is written only when the runtime's present list
	// was reset inside the window, so it is not required.
	if (begins != 1 || ends != 1 || draws < 1 || copies < 1 || grids < 2) {
		printf("tracepresent: FAIL: the frame trace is not as expected (wanted 1, 1, at least 1, 1 and 2)\n");
		return 1;
	}
	return 0;
}

// A format's red and blue (opaque), as the first 8 bytes of a texel, and
// its texel size.
static int colours(DXGI_FORMAT f, ULONG64 *red, ULONG64 *blue, UINT *bytes)
{
	switch (f) {
	case DXGI_FORMAT_R10G10B10A2_UNORM:
		*red = 0xc00003ffu;
		*blue = 0xfff00000u;
		*bytes = 4;
		return 0;
	case DXGI_FORMAT_R8G8B8A8_UNORM:
		*red = 0xff0000ffu;
		*blue = 0xffff0000u;
		*bytes = 4;
		return 0;
	case DXGI_FORMAT_R16G16B16A16_FLOAT:
		*red = 0x3c00000000003c00ull;
		*blue = 0x3c003c0000000000ull;
		*bytes = 8;
		return 0;
	default:
		return 1;
	}
}

enum { WIDTH = 640, HEIGHT = 360, WARMUP = 5, SAMPLES = 31, CHECK_FRAMES = 2 };

// One frame in flight, like present_test. Report the wait following
// each Present separately. Only the previous wait is part of the current
// interval. These are QPC times at the application, not scanout times.
static int time_frames(struct ctx *c, HWND hwnd, IDXGISwapChain3 *sc, ID3D12Resource **bb,
		       D3D12_CPU_DESCRIPTOR_HANDLE *rtv, ID3D12CommandAllocator *alloc, ID3D12GraphicsCommandList *cl)
{
	// Three colours on two buffers so reusing a stale buffer is observable.
	static const float colours[][4] = { { 1, 0, 0, 1 }, { 0, 0, 1, 1 }, { 0, 1, 0, 1 } };
	static const UINT bgra[] = { 0xffff0000u, 0xff0000ffu, 0xff00ff00u };
	companion_fn texels = companion_reader();
	LARGE_INTEGER hz, before, returned, signalled, done, previous = { 0 };
	struct {
		unsigned long long present, interval, wait, signal;
		UINT ready;
	} samples[SAMPLES];
	ID3D12CommandList *lists[] = { (ID3D12CommandList *)cl };
	UINT frame, seen = 0;

	if (!texels || !c->event || !QueryPerformanceFrequency(&hz) || hz.QuadPart <= 0) {
		printf("frametimes: missing companion reader, event or clock\n");
		return 1;
	}
	for (frame = 0; frame < WARMUP + SAMPLES + CHECK_FRAMES; frame++) {
		UINT index, colour = frame % ARRAYSIZE(colours);
		UINT64 completed;
		UINT ready;
		HRESULT hr;
		MSG msg;

		while (PeekMessageW(&msg, NULL, 0, 0, PM_REMOVE)) {
			TranslateMessage(&msg);
			DispatchMessageW(&msg);
		}
		index = IDXGISwapChain3_GetCurrentBackBufferIndex(sc);
		if (!IsWindowVisible(hwnd) || IsIconic(hwnd) || index >= 2) {
			printf("frametimes: hidden window or invalid buffer %u\n", index);
			return 1;
		}
		CHECK("allocator reset", ID3D12CommandAllocator_Reset(alloc));
		CHECK("list reset", ID3D12GraphicsCommandList_Reset(cl, alloc, NULL));
		util_transition(cl, bb[index], D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET);
		ID3D12GraphicsCommandList_ClearRenderTargetView(cl, rtv[index], colours[colour], 0, NULL);
		util_transition(cl, bb[index], D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PRESENT);
		CHECK("close frame", ID3D12GraphicsCommandList_Close(cl));
		ID3D12CommandQueue_ExecuteCommandLists(c->queue, 1, lists);
		if (!QueryPerformanceCounter(&before))
			return 1;
		hr = IDXGISwapChain3_Present(sc, 1, 0);
		if (!QueryPerformanceCounter(&returned))
			return 1;
		if (hr != S_OK) {
			printf("frametimes: Present frame %u returned %08lx%s\n", frame, (unsigned long)hr,
			       hr == DXGI_STATUS_OCCLUDED ? " (occluded)" : "");
			return 1;
		}
		CHECK("signal", ID3D12CommandQueue_Signal(c->queue, c->fence, ++c->fence_value));
		if (!QueryPerformanceCounter(&signalled))
			return 1;
		// Record the same decision as util_wait with one initial fence read.
		// The event may already be signalled when the wait starts.
		completed = ID3D12Fence_GetCompletedValue(c->fence);
		if (completed > c->fence_value) {
			printf("frametimes: unexpected fence value at frame %u\n", frame);
			return 1;
		}
		ready = completed == c->fence_value;
		if (!ready) {
			CHECK("SetEventOnCompletion", ID3D12Fence_SetEventOnCompletion(c->fence, c->fence_value, c->event));
			if (WaitForSingleObject(c->event, 10000) != WAIT_OBJECT_0) {
				printf("frametimes: fence wait failed at frame %u\n", frame);
				return 1;
			}
		}
		if (!QueryPerformanceCounter(&done))
			return 1;
		CHECK("device", ID3D12Device_GetDeviceRemovedReason(c->dev));
		if (ID3D12Fence_GetCompletedValue(c->fence) != c->fence_value || before.QuadPart < previous.QuadPart ||
		    returned.QuadPart <= before.QuadPart || signalled.QuadPart < returned.QuadPart ||
		    done.QuadPart < signalled.QuadPart) {
			printf("frametimes: incomplete fence or invalid timestamps at frame %u\n", frame);
			return 1;
		}
		if (frame >= WARMUP + SAMPLES) {
			UINT out[2] = { 0, 0 };

			if (!texels(8, 8, WIDTH - 9, HEIGHT - 9, out) || out[0] != bgra[colour] || out[1] != bgra[colour]) {
				printf("frametimes: companion frame %u got %08x %08x expected %08x\n",
				       frame, out[0], out[1], bgra[colour]);
				return 1;
			}
			seen |= 1u << index;
		} else if (frame >= WARMUP) {
			UINT i = frame - WARMUP;

			samples[i].present = more_ns(before, returned, hz);
			samples[i].interval = more_ns(previous, returned, hz);
			samples[i].wait = more_ns(returned, done, hz);
			samples[i].signal = more_ns(returned, signalled, hz);
			samples[i].ready = ready;
		}
		previous = returned;
	}
	CHECK("readback device", ID3D12Device_GetDeviceRemovedReason(c->dev));
	if (seen != 3) {
		printf("frametimes: both buffers must rotate through readback\n");
		return 1;
	}
	printf("frametimes v=2 width=%d height=%d format=%d buffers=2 sync=1 warmup=%d samples=%d\n",
	       WIDTH, HEIGHT, DXGI_FORMAT_R8G8B8A8_UNORM, WARMUP, SAMPLES);
	for (frame = 0; frame < SAMPLES; frame++)
		printf("frametimes sample=%u present_ns=%llu interval_ns=%llu wait_ns=%llu signal_ns=%llu ready=%u\n",
		       frame + 1, samples[frame].present, samples[frame].interval, samples[frame].wait,
		       samples[frame].signal, samples[frame].ready);
	printf("frametimes PASS presents=%d companion_pixels=%d\n", WARMUP + SAMPLES + CHECK_FRAMES, CHECK_FRAMES * 2);
	return 0;
}

struct queued_slot {
	ID3D12CommandAllocator *alloc;
	ID3D12GraphicsCommandList *list;
	UINT64 fence;
};

struct queued_run {
	UINT depth, sync;
	struct {
		unsigned long long present, interval, reuse, signal;
		unsigned long long pre_signal, pre_wait;
		UINT ready, pre_ready;
	} samples[SAMPLES];
	unsigned long long drain;
};

static int queued_wait(struct ctx *c, ID3D12Fence *fence, UINT64 value, UINT64 completed)
{
	if (completed < value) {
		CHECK("SetEventOnCompletion", ID3D12Fence_SetEventOnCompletion(fence, value, c->event));
		if (WaitForSingleObject(c->event, 10000) != WAIT_OBJECT_0) {
			printf("queuedframes: fence wait failed\n");
			return 1;
		}
		completed = ID3D12Fence_GetCompletedValue(fence);
	}
	// A later slot may already have completed. Reject the device-removed sentinel.
	if (completed < value || completed > c->fence_value) {
		printf("queuedframes: unexpected fence value\n");
		return 1;
	}
	return 0;
}

// Each return-to-return interval includes the previous signal and this frame's
// allocator reuse wait. Drain separately before reading the companion surface.
static int queued_pass(struct ctx *c, HWND hwnd, IDXGISwapChain3 *sc, ID3D12Resource **bb,
		       D3D12_CPU_DESCRIPTOR_HANDLE *rtv, struct queued_slot *slots, ID3D12Fence *pre,
		       LARGE_INTEGER hz, companion_fn texels, struct queued_run *run)
{
	static const float colours[][4] = { { 1, 0, 0, 1 }, { 0, 0, 1, 1 }, { 0, 1, 0, 1 } };
	static const UINT bgra[] = { 0xffff0000u, 0xff0000ffu, 0xff00ff00u };
	LARGE_INTEGER previous = { 0 };
	UINT frame, last_index = 2;

	for (frame = 0; frame < WARMUP + SAMPLES + CHECK_FRAMES; frame++) {
		struct queued_slot *slot = &slots[frame % run->depth];
		ID3D12GraphicsCommandList *cl = slot->list;
		ID3D12CommandList *lists[] = { (ID3D12CommandList *)cl };
		LARGE_INTEGER start, reused, before, returned, signalled;
		LARGE_INTEGER pre_start, pre_done, submitted;
		UINT64 completed;
		UINT ready, pre_ready = 0, index, colour = frame % ARRAYSIZE(colours);
		HRESULT hr;
		MSG msg;

		if (!QueryPerformanceCounter(&start))
			return 1;
		completed = ID3D12Fence_GetCompletedValue(c->fence);
		ready = completed >= slot->fence;
		if (pre) {
			// Both markers use the same value. Sample readiness above before
			// waiting for the previous frame's work ahead of Present.
			if (completed > c->fence_value || !QueryPerformanceCounter(&pre_start) ||
			    queued_wait(c, pre, slot->fence, ID3D12Fence_GetCompletedValue(pre)) ||
			    !QueryPerformanceCounter(&pre_done))
				return 1;
			if (!ready)
				completed = ID3D12Fence_GetCompletedValue(c->fence);
		}
		if (queued_wait(c, c->fence, slot->fence, completed) || !QueryPerformanceCounter(&reused))
			return 1;
		while (PeekMessageW(&msg, NULL, 0, 0, PM_REMOVE)) {
			TranslateMessage(&msg);
			DispatchMessageW(&msg);
		}
		index = IDXGISwapChain3_GetCurrentBackBufferIndex(sc);
		if (!IsWindowVisible(hwnd) || IsIconic(hwnd) || index >= 2 || index == last_index) {
			printf("queuedframes: hidden window or invalid buffer rotation at frame %u\n", frame);
			return 1;
		}
		last_index = index;
		CHECK("allocator reset", ID3D12CommandAllocator_Reset(slot->alloc));
		CHECK("list reset", ID3D12GraphicsCommandList_Reset(cl, slot->alloc, NULL));
		util_transition(cl, bb[index], D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET);
		ID3D12GraphicsCommandList_ClearRenderTargetView(cl, rtv[index], colours[colour], 0, NULL);
		util_transition(cl, bb[index], D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PRESENT);
		CHECK("close frame", ID3D12GraphicsCommandList_Close(cl));
		ID3D12CommandQueue_ExecuteCommandLists(c->queue, 1, lists);
		if (pre) {
			if (!QueryPerformanceCounter(&submitted))
				return 1;
			CHECK("pre-present signal", ID3D12CommandQueue_Signal(c->queue, pre, c->fence_value + 1));
		}
		if (!QueryPerformanceCounter(&before))
			return 1;
		hr = IDXGISwapChain3_Present(sc, run->sync, 0);
		if (!QueryPerformanceCounter(&returned))
			return 1;
		if (pre) {
			completed = ID3D12Fence_GetCompletedValue(pre);
			if (completed > c->fence_value + 1)
				return 1;
			pre_ready = completed == c->fence_value + 1;
		}
		if (hr != S_OK) {
			printf("queuedframes: Present frame %u returned %08lx\n", frame, (unsigned long)hr);
			return 1;
		}
		CHECK("signal", ID3D12CommandQueue_Signal(c->queue, c->fence, ++c->fence_value));
		slot->fence = c->fence_value;
		if (!QueryPerformanceCounter(&signalled) || start.QuadPart < previous.QuadPart ||
		    reused.QuadPart < start.QuadPart || before.QuadPart < reused.QuadPart ||
		    returned.QuadPart <= before.QuadPart || signalled.QuadPart < returned.QuadPart ||
		    (pre && (pre_start.QuadPart < start.QuadPart || pre_done.QuadPart < pre_start.QuadPart ||
			     reused.QuadPart < pre_done.QuadPart || submitted.QuadPart < reused.QuadPart ||
			     before.QuadPart < submitted.QuadPart))) {
			printf("queuedframes: invalid timestamps at frame %u\n", frame);
			return 1;
		}
		if (frame >= WARMUP + SAMPLES - 1) {
			UINT out[2] = { 0, 0 };
			LARGE_INTEGER done;

			if (queued_wait(c, c->fence, slot->fence, ID3D12Fence_GetCompletedValue(c->fence)) ||
			    !QueryPerformanceCounter(&done) ||
			    done.QuadPart < signalled.QuadPart)
				return 1;
			if (frame == WARMUP + SAMPLES - 1)
				run->drain = more_ns(signalled, done, hz);
			if (!texels(8, 8, WIDTH - 9, HEIGHT - 9, out) || out[0] != bgra[colour] || out[1] != bgra[colour]) {
				printf("queuedframes: companion frame %u got %08x %08x expected %08x\n",
				       frame, out[0], out[1], bgra[colour]);
				return 1;
			}
		}
		CHECK("device", ID3D12Device_GetDeviceRemovedReason(c->dev));
		if (frame >= WARMUP && frame < WARMUP + SAMPLES) {
			UINT i = frame - WARMUP;

			run->samples[i].present = more_ns(before, returned, hz);
			run->samples[i].interval = more_ns(previous, returned, hz);
			run->samples[i].reuse = more_ns(start, reused, hz);
			run->samples[i].signal = more_ns(returned, signalled, hz);
			run->samples[i].ready = ready;
			if (pre) {
				run->samples[i].pre_signal = more_ns(submitted, before, hz);
				run->samples[i].pre_ready = pre_ready;
				run->samples[i].pre_wait = more_ns(pre_start, pre_done, hz);
			}
		}
		previous = returned;
	}
	return 0;
}

static int queued_frames(struct ctx *c, HWND hwnd, IDXGISwapChain3 *sc, ID3D12Resource **bb,
			 D3D12_CPU_DESCRIPTOR_HANDLE *rtv, ID3D12CommandAllocator *alloc, ID3D12GraphicsCommandList *cl,
			 BOOL pacing)
{
	const char *name = pacing ? "pacing" : "queuedframes";
	const char *key = pacing ? "sync" : "depth";
	struct queued_slot slots[2] = { { alloc, cl, 0 } };
	struct queued_run runs[4];
	ID3D12Fence *pre = NULL;
	companion_fn texels = companion_reader();
	LARGE_INTEGER hz;
	UINT r, i;
	int failed = 1;

	if (!texels || !c->event || !QueryPerformanceFrequency(&hz) || hz.QuadPart <= 0) {
		printf("queuedframes: missing companion reader, event or clock\n");
		return 1;
	}
	if (pacing) {
		CHECK("pre-present fence", ID3D12Device_CreateFence(c->dev, 0, D3D12_FENCE_FLAG_NONE,
							     &IID_ID3D12Fence, (void **)&pre));
	} else if (util_list(c, D3D12_COMMAND_LIST_TYPE_DIRECT, &slots[1].alloc, &slots[1].list) ||
		   FAILED(ID3D12GraphicsCommandList_Close(slots[1].list)))
		goto out;
	for (r = 0; r < ARRAYSIZE(runs); r++) {
		BOOL middle = r == 1 || r == 2;

		runs[r].depth = !pacing && middle ? 2 : 1;
		runs[r].sync = pacing && middle ? 0 : 1;
		if (queued_pass(c, hwnd, sc, bb, rtv, slots, pre, hz, texels, &runs[r])) {
			// A failed Present may still have queued work. A timed-out
			// wait may still signal c->event, so drain on a fresh event.
			HANDLE drained = CreateEventW(NULL, FALSE, FALSE, NULL);

			if (drained) {
				if (SUCCEEDED(ID3D12CommandQueue_Signal(c->queue, c->fence, ++c->fence_value)))
					util_wait(c->fence, c->fence_value, drained);
				CloseHandle(drained);
			}
			goto out;
		}
	}
	printf("%s v=1 width=%d height=%d format=%d buffers=2 %s warmup=%d samples=%d\n",
	       name, WIDTH, HEIGHT, DXGI_FORMAT_R8G8B8A8_UNORM, pacing ? "depth=1 order=1001" : "sync=1 order=1221",
	       WARMUP, SAMPLES);
	for (r = 0; r < ARRAYSIZE(runs); r++) {
		struct queued_run *run = &runs[r];
		UINT value = pacing ? run->sync : run->depth;

		for (i = 0; i < SAMPLES; i++) {
			printf("%s run=%u %s=%u sample=%u present_ns=%llu interval_ns=%llu reuse_ns=%llu signal_ns=%llu ready=%u",
			       name, r + 1, key, value, i + 1, run->samples[i].present, run->samples[i].interval,
			       run->samples[i].reuse, run->samples[i].signal, run->samples[i].ready);
			if (pacing)
				printf(" pre_signal_ns=%llu pre_ready=%u pre_wait_ns=%llu",
				       run->samples[i].pre_signal, run->samples[i].pre_ready, run->samples[i].pre_wait);
			putchar('\n');
		}
		printf("%s run=%u %s=%u drain_ns=%llu companion_pixels=%d\n", name, r + 1, key, value,
		       run->drain, (CHECK_FRAMES + 1) * 2);
	}
	printf("%s PASS presents=%u companion_pixels=%u\n", name, (UINT)ARRAYSIZE(runs) * (WARMUP + SAMPLES + CHECK_FRAMES),
	       (UINT)ARRAYSIZE(runs) * (CHECK_FRAMES + 1) * 2);
	failed = 0;
out:
	if (pre)
		ID3D12Fence_Release(pre);
	if (slots[1].list)
		ID3D12GraphicsCommandList_Release(slots[1].list);
	if (slots[1].alloc)
		ID3D12CommandAllocator_Release(slots[1].alloc);
	return failed;
}

static int present_test(struct ctx *c, const char *mode, const char *name, DXGI_FORMAT format, BOOL via_copy)
{
	static const float zero[4] = { 0, 0, 0, 0 }, blue[4] = { 0, 0, 1, 1 };
	static const D3D12_VIEWPORT vp = { 0, 0, SIDE, SIDE, 0, 1 };
	static const D3D12_RECT sc = { 0, 0, SIDE, SIDE };
	D3D12_DESCRIPTOR_HEAP_DESC hd = { D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 1, 0, 0 };
	IDXGIFactory4 *fac;
	IDXGISwapChain1 *sc1;
	IDXGISwapChain3 *sc3;
	DXGI_SWAP_CHAIN_DESC1 sd;
	ID3D12RootSignature *rs;
	ID3D12PipelineState *pso;
	ID3D12DescriptorHeap *heap;
	ID3D12Resource *target = NULL, *bb = NULL, *rb;
	ID3D12CommandAllocator *alloc;
	ID3D12GraphicsCommandList *cl;
	D3D12_CPU_DESCRIPTOR_HANDLE rtv;
	D3D12_RESOURCE_DESC rd;
	WNDCLASSW wc;
	HWND hwnd;
	HRESULT hr;
	UINT frame, bytes;
	ULONG64 left = 0, right = 0, red, want_right;
	int screen_wrong;
	BOOL pacing = !strcmp(name, "pacing");
	BOOL queued = pacing || !strcmp(name, "queuedframes");
	BOOL timed = queued || !strcmp(name, "frametimes");
	BYTE *p;

	if (colours(format, &red, &want_right, &bytes))
		return 1;
	if (via_copy)
		want_right = 0;
	memset(&wc, 0, sizeof(wc));
	wc.lpfnWndProc = wndproc;
	wc.hInstance = GetModuleHandleW(NULL);
	wc.lpszClassName = L"d3d12morePresent";
	RegisterClassW(&wc);
	hwnd = CreateWindowExW(0, wc.lpszClassName, L"d3d12more present", WS_OVERLAPPEDWINDOW | WS_VISIBLE, 64, 64,
			       timed ? WIDTH : SIDE * 4, timed ? HEIGHT : SIDE * 4, NULL, NULL, wc.hInstance, NULL);
	if (!hwnd) {
		printf("%s: no window\n", name);
		return 1;
	}
	SetForegroundWindow(hwnd);
	CHECK("factory", more_create_factory(&IID_IDXGIFactory4, (void **)&fac));
	memset(&sd, 0, sizeof(sd));
	sd.Width = timed ? WIDTH : SIDE;
	sd.Height = timed ? HEIGHT : SIDE;
	sd.Format = format;
	sd.SampleDesc.Count = 1;
	sd.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
	sd.BufferCount = 2;
	sd.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD;
	hr = IDXGIFactory4_CreateSwapChainForHwnd(fac, (IUnknown *)c->queue, hwnd, &sd, NULL, NULL, &sc1);
	if (FAILED(hr)) {
		printf("%s: FAIL: no swap chain of format %u here (hr %08lx)\n", name, (unsigned)format, (unsigned long)hr);
		DestroyWindow(hwnd);
		return 1;
	}
	CHECK("swap chain 3", IDXGISwapChain1_QueryInterface(sc1, &IID_IDXGISwapChain3, (void **)&sc3));
	if (timed)
		hd.NumDescriptors = sd.BufferCount;
	CHECK("RTV heap", ID3D12Device_CreateDescriptorHeap(c->dev, &hd, &IID_ID3D12DescriptorHeap, (void **)&heap));
	rtv = ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(heap);
	if (timed) {
		D3D12_CPU_DESCRIPTOR_HANDLE views[2] = { rtv, rtv };
		ID3D12Resource *buffers[2];
		UINT i;
		int failed;

		views[1].ptr += ID3D12Device_GetDescriptorHandleIncrementSize(c->dev, hd.Type);
		for (i = 0; i < ARRAYSIZE(buffers); i++) {
			CHECK("GetBuffer", IDXGISwapChain3_GetBuffer(sc3, i, &IID_ID3D12Resource, (void **)&buffers[i]));
			ID3D12Device_CreateRenderTargetView(c->dev, buffers[i], NULL, views[i]);
		}
		if (util_list(c, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &cl))
			return 1;
		CHECK("close", ID3D12GraphicsCommandList_Close(cl));
		if (queued)
			failed = queued_frames(c, hwnd, sc3, buffers, views, alloc, cl, pacing);
		else
			failed = time_frames(c, hwnd, sc3, buffers, views, alloc, cl);
		ID3D12GraphicsCommandList_Release(cl);
		ID3D12CommandAllocator_Release(alloc);
		for (i = 0; i < ARRAYSIZE(buffers); i++)
			ID3D12Resource_Release(buffers[i]);
		ID3D12DescriptorHeap_Release(heap);
		IDXGISwapChain3_Release(sc3);
		IDXGISwapChain1_Release(sc1);
		IDXGIFactory4_Release(fac);
		DestroyWindow(hwnd);
		return failed;
	}
	if (via_copy) {
		memset(&rd, 0, sizeof(rd));
		rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
		rd.Width = SIDE;
		rd.Height = SIDE;
		rd.DepthOrArraySize = 1;
		rd.MipLevels = 1;
		rd.Format = format;
		rd.SampleDesc.Count = 1;
		rd.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
		CHECK("target", ID3D12Device_CreateCommittedResource(c->dev, &util_default_heap, D3D12_HEAP_FLAG_NONE, &rd,
								     D3D12_RESOURCE_STATE_RENDER_TARGET, NULL,
								     &IID_ID3D12Resource, (void **)&target));
		ID3D12Device_CreateRenderTargetView(c->dev, target, NULL, rtv);
	}
	if (more_root_sig_ia(c, &rs) || make_pipeline(c, rs, format, &pso) ||
	    util_buffer(c, &util_readback_heap, 512 * SIDE, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, &rb) ||
	    util_list(c, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &cl))
		return 1;
	CHECK("close", ID3D12GraphicsCommandList_Close(cl));
	for (frame = 0; frame < FRAMES; frame++) {
		UINT index = IDXGISwapChain3_GetCurrentBackBufferIndex(sc3);
		ID3D12CommandList *lists[1] = { (ID3D12CommandList *)cl };

		if (bb)
			ID3D12Resource_Release(bb);
		CHECK("GetBuffer", IDXGISwapChain3_GetBuffer(sc3, index, &IID_ID3D12Resource, (void **)&bb));
		if (!via_copy)
			ID3D12Device_CreateRenderTargetView(c->dev, bb, NULL, rtv);
		CHECK("allocator reset", ID3D12CommandAllocator_Reset(alloc));
		CHECK("list reset", ID3D12GraphicsCommandList_Reset(cl, alloc, NULL));
		if (!via_copy)
			util_transition(cl, bb, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET);
		ID3D12GraphicsCommandList_SetGraphicsRootSignature(cl, rs);
		ID3D12GraphicsCommandList_SetPipelineState(cl, pso);
		ID3D12GraphicsCommandList_RSSetViewports(cl, 1, &vp);
		ID3D12GraphicsCommandList_RSSetScissorRects(cl, 1, &sc);
		ID3D12GraphicsCommandList_OMSetRenderTargets(cl, 1, &rtv, FALSE, NULL);
		ID3D12GraphicsCommandList_ClearRenderTargetView(cl, rtv, via_copy ? zero : blue, 0, NULL);
		ID3D12GraphicsCommandList_IASetPrimitiveTopology(cl, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
		ID3D12GraphicsCommandList_DrawInstanced(cl, 3, 1, 0, 0);
		if (via_copy) {
			util_transition(cl, target, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
			util_transition(cl, bb, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_DEST);
			ID3D12GraphicsCommandList_CopyResource(cl, bb, target);
			util_transition(cl, bb, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT);
			util_transition(cl, target, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
		} else {
			util_transition(cl, bb, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PRESENT);
		}
		CHECK("close frame", ID3D12GraphicsCommandList_Close(cl));
		ID3D12CommandQueue_ExecuteCommandLists(c->queue, 1, lists);
		CHECK("Present", IDXGISwapChain3_Present(sc3, 1, 0));
		CHECK("signal", ID3D12CommandQueue_Signal(c->queue, c->fence, ++c->fence_value));
		if (util_wait(c->fence, c->fence_value, c->event))
			return 1;
	}
	// The last frame's back buffer, read back: what was presented.
	{
		D3D12_TEXTURE_COPY_LOCATION dst, src;

		CHECK("allocator reset", ID3D12CommandAllocator_Reset(alloc));
		CHECK("list reset", ID3D12GraphicsCommandList_Reset(cl, alloc, NULL));
		util_transition(cl, bb, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_SOURCE);
		memset(&dst, 0, sizeof(dst));
		memset(&src, 0, sizeof(src));
		dst.pResource = rb;
		dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
		dst.PlacedFootprint.Footprint.Format = format;
		dst.PlacedFootprint.Footprint.Width = SIDE;
		dst.PlacedFootprint.Footprint.Height = SIDE;
		dst.PlacedFootprint.Footprint.Depth = 1;
		dst.PlacedFootprint.Footprint.RowPitch = 512;
		src.pResource = bb;
		src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
		ID3D12GraphicsCommandList_CopyTextureRegion(cl, &dst, 0, 0, 0, &src, NULL);
		util_transition(cl, bb, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT);
		if (util_run(c, cl))
			return 1;
		CHECK("map", ID3D12Resource_Map(rb, 0, NULL, (void **)&p));
		memcpy(&left, p + (SIDE / 2) * 512 + 8 * bytes, bytes);
		memcpy(&right, p + (SIDE / 2) * 512 + (SIDE - 8) * bytes, bytes);
		ID3D12Resource_Unmap(rb, 0, NULL);
	}
	printf("%s: format %u, %u frames presented; the last back buffer reads %016llx on the left, %016llx on the "
	       "right (want %016llx and %016llx)\n", name, (unsigned)format, FRAMES, (unsigned long long)left,
	       (unsigned long long)right, (unsigned long long)red, (unsigned long long)want_right);
	// The screen side, while the swap chain (and so its companion) lives.
	screen_wrong = check_companion(mode, name, format, via_copy);
	// Left up a moment for the tester's screenshot.
	Sleep(1500);
	ID3D12Resource_Release(bb);
	if (target)
		ID3D12Resource_Release(target);
	ID3D12GraphicsCommandList_Release(cl);
	ID3D12CommandAllocator_Release(alloc);
	ID3D12PipelineState_Release(pso);
	ID3D12Resource_Release(rb);
	ID3D12DescriptorHeap_Release(heap);
	IDXGISwapChain3_Release(sc3);
	IDXGISwapChain1_Release(sc1);
	IDXGIFactory4_Release(fac);
	DestroyWindow(hwnd);
	if (left != red || right != want_right) {
		printf("%s: FAIL: the back buffer is not the drawn picture\n", name);
		return 1;
	}
	if (screen_wrong)
		return 1;
	return via_copy ? check_log(mode) : 0;
}

int test_present(struct ctx *c, const char *mode, const char *name)
{
	if (!strcmp(name, "present10"))
		return present_test(c, mode, name, DXGI_FORMAT_R10G10B10A2_UNORM, FALSE);
	if (!strcmp(name, "present8") || !strcmp(name, "frametimes") || !strcmp(name, "queuedframes") ||
	    !strcmp(name, "pacing"))
		return present_test(c, mode, name, DXGI_FORMAT_R8G8B8A8_UNORM, FALSE);
	if (!strcmp(name, "present16f"))
		return present_test(c, mode, name, DXGI_FORMAT_R16G16B16A16_FLOAT, FALSE);
	return present_test(c, mode, name, DXGI_FORMAT_R10G10B10A2_UNORM, TRUE);
}
