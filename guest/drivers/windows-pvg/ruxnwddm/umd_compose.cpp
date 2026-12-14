// SPDX-License-Identifier: MIT
// A DirectComposition visual on the application's own HWND. All calls to
// system DXGI run outside the presenting DDI thread. That thread never waits
// on DXGI; if both buffers are busy it keeps its normal target for a frame.
#include <windows.h>
#include <d3d11.h>
#include <dxgi1_3.h>
#include <dcomp.h>
#include "umd_compose.h"

extern "C" void umd_log(const char *, ULONG64);

enum { STARTING, AVAILABLE, DRAWING, QUEUED, FAILED_CHAIN };
struct umd_compose {
	HWND hwnd;
	UINT width, height;
	HMODULE module;
	HANDLE wake;
	volatile LONG refs, state, stop;
	ULONG64 token;
};

// One opt-in window per process. Buffer zero stays referenced on the worker
// throughout the loop. Its DDI identity rotates synchronously in Present.
static volatile LONG worker;
static const ULONG64 *observed;
static ULONG64 observed_token;

BOOL umd_compose_worker(void)
{
	return worker != 0 && (DWORD)worker == GetCurrentThreadId();
}

void umd_compose_note(const ULONG64 *token)
{
	if (umd_compose_worker())
		observed = token;
}

void umd_compose_presented(ULONG64 token)
{
	if (umd_compose_worker())
		observed_token = token;
}

static void drop(umd_compose *c)
{
	if (InterlockedDecrement(&c->refs) == 0) {
		CloseHandle(c->wake);
		HeapFree(GetProcessHeap(), 0, c);
	}
}

void umd_compose_stop(umd_compose *c)
{
	if (c) {
		InterlockedExchange(&c->stop, 1);
		SetEvent(c->wake);
		drop(c);
	}
}

ULONG64 umd_compose_acquire(umd_compose *c)
{
	return c && InterlockedCompareExchange(&c->state, DRAWING, AVAILABLE) == AVAILABLE ? c->token : 0;
}

void umd_compose_submit(umd_compose *c, BOOL drawn)
{
	InterlockedExchange(&c->state, drawn ? QUEUED : AVAILABLE);
	if (drawn)
		SetEvent(c->wake);
}

template<class T> struct Ref {
	T *p = nullptr;
	~Ref() { if (p) p->Release(); }
	T *operator->() const { return p; }
};

#include "umd_compose_client.h"

static HRESULT run(umd_compose *c, HMODULE d3d, HMODULE dcomp)
{
	auto create = reinterpret_cast<decltype(&D3D11CreateDevice)>(GetProcAddress(d3d, "D3D11CreateDevice"));
	auto compose = reinterpret_cast<decltype(&DCompositionCreateDevice)>(GetProcAddress(dcomp, "DCompositionCreateDevice"));
	if (!create || !compose)
		return E_NOINTERFACE;
	Ref<ID3D11Device> device;
	Ref<IDXGIDevice> dxgi;
	Ref<IDXGIAdapter> adapter;
	Ref<IDXGIFactory2> factory;
	Ref<IDXGISwapChain1> chain;
	Ref<IDCompositionDevice> compositor;
	Ref<IDCompositionTarget> target;
	Ref<IDCompositionVisual> visual;
	Ref<ID3D11Texture2D> texture;
	Ref<ID3D11RenderTargetView> view;
	DXGI_SWAP_CHAIN_DESC1 desc = {};
	desc.Width = c->width;
	desc.Height = c->height;
	// Desktop-sized chains may be primaries. A non-BGRA primary has
	// a separate display texture. Present would convert its unused inner
	// texture over the game's frame. Render straight into native BGRA.
	desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
	desc.SampleDesc.Count = 1;
	desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
	desc.BufferCount = 2;
	desc.Scaling = DXGI_SCALING_STRETCH;
	desc.SwapEffect = DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL;
	desc.AlphaMode = DXGI_ALPHA_MODE_IGNORE;
#define TRY(step, call) do { HRESULT hr = (call); if (FAILED(hr)) { \
	umd_log("compose: stage, failure", (ULONG64)(step) << 32 | (UINT)hr); return hr; } } while (0)
	TRY(1, create(nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr, D3D11_CREATE_DEVICE_BGRA_SUPPORT, nullptr, 0,
		      D3D11_SDK_VERSION, &device.p, nullptr, nullptr));
	TRY(2, device->QueryInterface(IID_PPV_ARGS(&dxgi.p)));
	TRY(3, dxgi->GetAdapter(&adapter.p));
	TRY(4, adapter->GetParent(IID_PPV_ARGS(&factory.p)));
	TRY(5, factory->CreateSwapChainForComposition(device.p, &desc, nullptr, &chain.p));
	TRY(6, chain->GetDesc1(&desc));
	if (desc.SwapEffect != DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL || desc.BufferCount != 2 ||
	    desc.Width != c->width || desc.Height != c->height || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM)
		return E_UNEXPECTED;
	TRY(7, compose(dxgi.p, IID_PPV_ARGS(&compositor.p)));
	DWORD owner = 0;
	if (!GetWindowThreadProcessId(c->hwnd, &owner) || owner != GetCurrentProcessId())
		return E_ACCESSDENIED;
	TRY(8, compositor->CreateTargetForHwnd(c->hwnd, TRUE, &target.p));
	TRY(9, compositor->CreateVisual(&visual.p));
	TRY(10, visual->SetContent(chain.p));
	TRY(11, target->SetRoot(visual.p));
	RECT last = {};
	TRY(12, fit_client(c, visual.p, compositor.p, &last));
	TRY(13, chain->GetBuffer(0, IID_PPV_ARGS(&texture.p)));
	observed = nullptr;
	TRY(14, device->CreateRenderTargetView(texture.p, nullptr, &view.p));
	const ULONG64 *identity = observed;
	if (!identity || !*identity)
		return E_NOINTERFACE;
	umd_log("compose: buffer format", desc.Format);
	umd_log("compose: flip sequential buffers, size", (ULONG64)desc.BufferCount << 32 |
		 (ULONG64)desc.Width << 16 | desc.Height);
	UINT count = 0;
	while (!c->stop) {
		c->token = *identity;
		if (!c->token)
			return E_FAIL;
		InterlockedExchange(&c->state, AVAILABLE);
		if (WaitForSingleObject(c->wake, INFINITE) != WAIT_OBJECT_0 || c->stop)
			break;
		if (InterlockedCompareExchange(&c->state, QUEUED, QUEUED) != QUEUED)
			return E_UNEXPECTED;
		HRESULT fit = fit_client(c, visual.p, compositor.p, &last);
		TRY(15, fit);
		if (fit == S_FALSE)
			continue;
		observed_token = 0;
		HRESULT presented = chain->Present(0, 0);
		// A covered window may become visible again with the same chain.
		if (presented == DXGI_STATUS_OCCLUDED)
			continue;
		if (presented != S_OK) {
			umd_log("compose: present result", (UINT)presented);
			return presented;
		}
		if (observed_token != c->token)
			return E_UNEXPECTED;
		++count;
		umd_log("compose: presented, token low", (ULONG64)count << 32 | (UINT)c->token);
	}
	return S_OK;
#undef TRY
}

static DWORD WINAPI present_thread(void *arg)
{
	auto *c = static_cast<umd_compose *>(arg);
	HMODULE module = c->module;
	InterlockedExchange(&worker, (LONG)GetCurrentThreadId());
	HMODULE d3d = LoadLibraryExW(L"d3d11.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
	HMODULE dcomp = LoadLibraryExW(L"dcomp.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
	HRESULT hr = d3d && dcomp ? run(c, d3d, dcomp) : E_NOINTERFACE;
	InterlockedExchange(&c->state, FAILED_CHAIN);
	umd_log("compose: worker exit", (UINT)hr);
	if (dcomp) FreeLibrary(dcomp);
	if (d3d) FreeLibrary(d3d);
	observed = nullptr;
	InterlockedExchange(&worker, 0);
	drop(c);
	FreeLibraryAndExitThread(module, 0);
}

umd_compose *umd_compose_start(HWND hwnd, UINT width, UINT height, BOOL *busy)
{
	// ResizeBuffers can publish its new target before the old visual
	// has left DXGI. The caller must not join that worker from a DDI.
	*busy = InterlockedCompareExchange(&worker, -1, 0) != 0;
	if (*busy)
		return nullptr;
	auto *c = static_cast<umd_compose *>(HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, sizeof(umd_compose)));
	if (c) {
		c->hwnd = hwnd;
		c->width = width;
		c->height = height;
		c->refs = 2;
		c->wake = CreateEventW(nullptr, FALSE, FALSE, nullptr);
		if (c->wake && GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
						  reinterpret_cast<LPCWSTR>(&present_thread), &c->module)) {
			HANDLE thread = CreateThread(nullptr, 0, present_thread, c, 0, nullptr);
			if (thread) {
				CloseHandle(thread);
				return c;
			}
			FreeLibrary(c->module);
		}
		if (c->wake) CloseHandle(c->wake);
		HeapFree(GetProcessHeap(), 0, c);
	}
	InterlockedExchange(&worker, 0);
	return nullptr;
}
