// SPDX-License-Identifier: MIT
//
// d3d11tri: the triangle of pvgtri, drawn through plain Direct3D 11, two
// ways:
//
//   d3d11tri dxmt OUT.ppm     the device comes from DXMT's d3d11 in this
//                             program's own folder (ruxnd3d11.dll, with its
//                             ruxndxgi.dll and our winemetal.dll), loaded by
//                             full path, never from Windows' own
//   d3d11tri system OUT.ppm   the device comes from Windows' own d3d11.dll
//                             on ruxnwddm's adapter, so the runtime drives
//                             our user-mode driver, ruxnumd.dll, which draws
//                             with DXMT inside it
//   d3d11tri timestamps       check the system driver's CPU timestamp queries
//                             without drawing or writing a picture
//   d3d11tri uploads          check dynamic buffer uploads on the system device
//   d3d11tri nv12             read back both planes of NV12 staging arrays
//   d3d11tri copies           check full and boxed texture array copies
//   d3d11tri nv12copy         check both planes of staging and GPU copies
//   d3d11tri arch             check the process, driver and pixels on ARM64 Windows
//   d3d11tri visibility       check reused queries against the triangle's pixel count
//   d3d11tri counter          read back APPEND and COUNTER UAV counts
//
// With "quad" after the mode, the triangle's target is then sampled by a
// second draw: a quad from a vertex buffer, with an input layout, a
// constant buffer and a point sampler, drawn into a second target of the
// same size, texel for texel. That second picture is the one written, and
// it too must equal the reference: what a texture, a sampler, a constant
// buffer and a vertex buffer reached through the inner device's tables
// change of it is nothing.
//
// The program checks where the modules and the device's code came from
// before it draws. It draws into a 256 by 256 B8G8R8A8 render target
// cleared to 0.25, copies that into a staging texture, maps it and writes a
// PPM, as pvgtri does, so the picture can be held against pvgtri's Metal
// reference.
//
// Exit status 0 when the picture has pixels other than the clear colour and
// of it, 1 when not or something failed, 2 for a usage error.

#define _WIN32_WINNT 0x0a00
#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <d3d11_1.h>
#include <dxgi.h>
#include <stdio.h>
#include <string.h>
#include <wchar.h>

#include "../probe_pci_ids.h"
#include "triangle_dxbc.h"
#include "d3d11occl.h"

#define W 256
#define H 256
#define CLEAR 0x40

static WCHAR folder[MAX_PATH];

static HMODULE load(const WCHAR *name)
{
	WCHAR path[MAX_PATH];
	HMODULE m;

	swprintf(path, MAX_PATH, L"%ls\\%ls", folder, name);
	m = LoadLibraryExW(path, NULL, LOAD_WITH_ALTERED_SEARCH_PATH);
	if (!m)
		printf("d3d11tri: loading %ls: error %lu\n", path, GetLastError());
	return m;
}

// Whether a module lies in this program's folder; prints where it lies.
static BOOL ours(const char *what, HMODULE m)
{
	WCHAR path[MAX_PATH];
	size_t n = wcslen(folder);

	if (!m || !GetModuleFileNameW(m, path, MAX_PATH)) {
		printf("d3d11tri: %s: not loaded\n", what);
		return FALSE;
	}
	printf("d3d11tri: %s from %ls\n", what, path);
	return _wcsnicmp(path, folder, n) == 0 && path[n] == L'\\' && !wcschr(path + n + 1, L'\\');
}

static BOOL write_picture(const char *path, const UCHAR *pixels, UINT pitch, ULONG *lit, ULONG *clear)
{
	FILE *f = path ? fopen(path, "wb") : NULL;
	UINT x, y;

	if (path && !f)
		return FALSE;
	if (f)
		fprintf(f, "P6\n%d %d\n255\n", W, H);
	*lit = *clear = 0;
	for (y = 0; y < H; y++) {
		const UCHAR *row = pixels + (size_t)y * pitch;

		for (x = 0; x < W; x++) {
			UCHAR rgb[3] = { row[4 * x + 2], row[4 * x + 1], row[4 * x] };

			if (rgb[0] != CLEAR || rgb[1] != CLEAR || rgb[2] != CLEAR)
				(*lit)++;
			else
				(*clear)++;
			if (f)
				fwrite(rgb, 1, 3, f);
		}
	}
	return !f || fclose(f) == 0;
}

// ruxnwddm's adapter, through Windows' own DXGI.
static IDXGIAdapter *our_adapter(void)
{
	IDXGIFactory1 *factory;
	IDXGIAdapter1 *adapter;
	DXGI_ADAPTER_DESC1 desc;
	UINT i;

	if (FAILED(CreateDXGIFactory1(&IID_IDXGIFactory1, (void **)&factory)))
		return NULL;
	for (i = 0; IDXGIFactory1_EnumAdapters1(factory, i, &adapter) == S_OK; i++) {
		if (SUCCEEDED(IDXGIAdapter1_GetDesc1(adapter, &desc)) &&
		    !(desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) &&
		    ruxn_probe_pci_match(desc.VendorId, desc.DeviceId)) {
			IDXGIFactory1_Release(factory);
			return (IDXGIAdapter *)adapter;
		}
		IDXGIAdapter1_Release(adapter);
	}
	IDXGIFactory1_Release(factory);
	return NULL;
}

// Whether a module lies in Windows' own folder.
static BOOL windows_own(const char *what, HMODULE m)
{
	WCHAR path[MAX_PATH], system[MAX_PATH];
	UINT n = GetSystemDirectoryW(system, MAX_PATH);

	if (!m || !GetModuleFileNameW(m, path, MAX_PATH)) {
		printf("d3d11tri: %s: not loaded\n", what);
		return FALSE;
	}
	printf("d3d11tri: %s from %ls\n", what, path);
	return n && _wcsnicmp(path, system, n) == 0;
}

// The quad: two triangles over the whole target, each corner's position
// and where in the texture it samples (Direct3D's: v grows downwards).
static const float quad_vertices[6][4] = {
	{ -1, 1, 0, 0 }, { 1, 1, 1, 0 }, { -1, -1, 0, 1 },
	{ -1, -1, 0, 1 }, { 1, 1, 1, 0 }, { 1, -1, 1, 1 },
};
// The vertex shader's cb0[0]: texture coordinates scaled by xy, moved by zw.
static const float quad_constants[4] = { 1, 1, 0, 0 };

#define CHECK(what, call)                                                   \
	do {                                                                \
		HRESULT hr_ = (call);                                       \
		if (FAILED(hr_)) {                                          \
			printf("d3d11tri: %s: 0x%08lx\n", what, hr_);       \
			return 1;                                           \
		}                                                           \
	} while (0)

static ID3D11Texture2D *quad_target;

// The second draw: the triangle's target, sampled into quad_target.
static int draw_quad(ID3D11Device *device, ID3D11DeviceContext *context, ID3D11Texture2D *source,
		     const D3D11_TEXTURE2D_DESC *target_desc)
{
	static const D3D11_INPUT_ELEMENT_DESC elements[2] = {
		{ "POSITION", 0, DXGI_FORMAT_R32G32_FLOAT, 0, 0, D3D11_INPUT_PER_VERTEX_DATA, 0 },
		{ "TEXCOORD", 0, DXGI_FORMAT_R32G32_FLOAT, 0, 8, D3D11_INPUT_PER_VERTEX_DATA, 0 },
	};
	D3D11_TEXTURE2D_DESC desc = *target_desc;
	D3D11_BUFFER_DESC vb = { sizeof(quad_vertices), D3D11_USAGE_IMMUTABLE, D3D11_BIND_VERTEX_BUFFER, 0, 0, 0 };
	D3D11_BUFFER_DESC cb = { sizeof(quad_constants), D3D11_USAGE_IMMUTABLE, D3D11_BIND_CONSTANT_BUFFER, 0, 0, 0 };
	D3D11_SUBRESOURCE_DATA vdata = { quad_vertices, 0, 0 }, cdata = { quad_constants, 0, 0 };
	D3D11_SAMPLER_DESC sd;
	ID3D11Buffer *vertices, *constants;
	ID3D11InputLayout *layout;
	ID3D11VertexShader *vs;
	ID3D11PixelShader *ps;
	ID3D11ShaderResourceView *view;
	ID3D11RenderTargetView *rtv;
	ID3D11SamplerState *sampler;
	UINT stride = sizeof(quad_vertices[0]), offset = 0;

	desc.Usage = D3D11_USAGE_DEFAULT;
	desc.CPUAccessFlags = 0;
	desc.BindFlags = D3D11_BIND_RENDER_TARGET;
	CHECK("the quad's target", ID3D11Device_CreateTexture2D(device, &desc, NULL, &quad_target));
	CHECK("the quad's target view",
	      ID3D11Device_CreateRenderTargetView(device, (ID3D11Resource *)quad_target, NULL, &rtv));
	CHECK("the triangle's view",
	      ID3D11Device_CreateShaderResourceView(device, (ID3D11Resource *)source, NULL, &view));
	CHECK("the vertex buffer", ID3D11Device_CreateBuffer(device, &vb, &vdata, &vertices));
	CHECK("the constant buffer", ID3D11Device_CreateBuffer(device, &cb, &cdata, &constants));
	CHECK("the quad's vertex shader",
	      ID3D11Device_CreateVertexShader(device, quad_vs_dxbc, sizeof(quad_vs_dxbc), NULL, &vs));
	CHECK("the quad's pixel shader",
	      ID3D11Device_CreatePixelShader(device, quad_ps_dxbc, sizeof(quad_ps_dxbc), NULL, &ps));
	CHECK("the input layout",
	      ID3D11Device_CreateInputLayout(device, elements, 2, quad_vs_dxbc, sizeof(quad_vs_dxbc), &layout));
	memset(&sd, 0, sizeof(sd));
	sd.Filter = D3D11_FILTER_MIN_MAG_MIP_POINT;
	sd.AddressU = sd.AddressV = sd.AddressW = D3D11_TEXTURE_ADDRESS_CLAMP;
	sd.ComparisonFunc = D3D11_COMPARISON_NEVER;
	sd.MaxLOD = D3D11_FLOAT32_MAX;
	CHECK("the sampler", ID3D11Device_CreateSamplerState(device, &sd, &sampler));

	ID3D11DeviceContext_OMSetRenderTargets(context, 1, &rtv, NULL);
	ID3D11DeviceContext_IASetInputLayout(context, layout);
	ID3D11DeviceContext_IASetVertexBuffers(context, 0, 1, &vertices, &stride, &offset);
	ID3D11DeviceContext_VSSetShader(context, vs, NULL, 0);
	ID3D11DeviceContext_VSSetConstantBuffers(context, 0, 1, &constants);
	ID3D11DeviceContext_PSSetShader(context, ps, NULL, 0);
	ID3D11DeviceContext_PSSetShaderResources(context, 0, 1, &view);
	ID3D11DeviceContext_PSSetSamplers(context, 0, 1, &sampler);
	ID3D11DeviceContext_Draw(context, 6, 0);
	printf("d3d11tri: the quad drawn from the triangle's target\n");
	return 0;
}

#ifdef _WIN64
#define RUXN_WINEMETAL_DLL	L"winemetal.dll"
#define RUXN_DXGI_DLL		L"ruxndxgi.dll"
#define RUXN_D3D11_DLL		L"ruxnd3d11.dll"
#define RUXN_UMD_DLL		L"ruxnumd.dll"
#else
#define RUXN_WINEMETAL_DLL	L"winemetal32.dll"
#define RUXN_DXGI_DLL		L"ruxndxgi32.dll"
#define RUXN_D3D11_DLL		L"ruxnd3d11_32.dll"
#define RUXN_UMD_DLL		L"ruxnumd32.dll"
#endif

// The device from DXMT's DLLs in this program's folder.
static HRESULT dxmt_device(ID3D11Device **device, D3D_FEATURE_LEVEL *level, ID3D11DeviceContext **context)
{
	static const D3D_FEATURE_LEVEL levels[] = { D3D_FEATURE_LEVEL_11_0 };
	PFN_D3D11_CREATE_DEVICE create;
	HMODULE winemetal, dxgi, d3d11, code;
	HRESULT hr;

	// dxgi before d3d11, so that d3d11's import of it binds to it.
	winemetal = load(RUXN_WINEMETAL_DLL);
	dxgi = load(RUXN_DXGI_DLL);
	d3d11 = load(RUXN_D3D11_DLL);
	if (!winemetal || !dxgi || !d3d11)
		return E_FAIL;
	if (!ours("winemetal", winemetal) || !ours("ruxndxgi", dxgi) || !ours("ruxnd3d11", d3d11)) {
		printf("d3d11tri: a module is not DXMT's from this folder\n");
		return E_FAIL;
	}
	create = (PFN_D3D11_CREATE_DEVICE)(void *)GetProcAddress(d3d11, "D3D11CreateDevice");
	if (!create)
		return E_FAIL;
	hr = create(NULL, D3D_DRIVER_TYPE_HARDWARE, NULL, 0, levels, 1, D3D11_SDK_VERSION, device, level, context);
	if (FAILED(hr))
		return hr;
	// The device's methods must be DXMT's code.
	if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
				(LPCWSTR)(void *)(*device)->lpVtbl->CreateTexture2D, &code) ||
	    !ours("the device's code", code))
		return E_FAIL;
	return S_OK;
}

// The device from Windows' own runtime on our adapter: our user-mode
// driver must then be loaded in this process, from the driver store.
static HRESULT system_device(ID3D11Device **device, D3D_FEATURE_LEVEL *level, ID3D11DeviceContext **context)
{
	static const D3D_FEATURE_LEVEL levels[] = { D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1,
						    D3D_FEATURE_LEVEL_10_0 };
	IDXGIAdapter *adapter = our_adapter();
	HMODULE code;
	HRESULT hr;

	if (!adapter) {
		printf("d3d11tri: DXGI lists no ruxnwddm adapter (1af4:10f1)\n");
		return E_FAIL;
	}
	hr = D3D11CreateDevice(adapter, D3D_DRIVER_TYPE_UNKNOWN, NULL, 0, levels, ARRAYSIZE(levels), D3D11_SDK_VERSION, device,
			       level, context);
	IDXGIAdapter_Release(adapter);
	if (FAILED(hr))
		return hr;
	if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
				(LPCWSTR)(void *)(*device)->lpVtbl->CreateTexture2D, &code) ||
	    !windows_own("the device's code", code))
		return E_FAIL;
	if (!GetModuleHandleW(RUXN_UMD_DLL)) {
		printf("d3d11tri: %ls is not loaded\n", RUXN_UMD_DLL);
		return E_FAIL;
	}
	windows_own("ruxnumd (from the driver store, not the system folder)", GetModuleHandleW(RUXN_UMD_DLL));
	return S_OK;
}

#include "probe_arch.h"
#include "probe_counter.h"

static int arch_driver(ID3D11Device *device)
{
	IDXGIDevice *dxgi;
	IDXGIAdapter *adapter;
	DXGI_ADAPTER_DESC desc;
	HRESULT hr;

	CHECK("IDXGIDevice", ID3D11Device_QueryInterface(device, &IID_IDXGIDevice, (void **)&dxgi));
	hr = IDXGIDevice_GetAdapter(dxgi, &adapter);
	IDXGIDevice_Release(dxgi);
	CHECK("device adapter", hr);
	hr = IDXGIAdapter_GetDesc(adapter, &desc);
	IDXGIAdapter_Release(adapter);
	CHECK("adapter description", hr);
	if (desc.VendorId != 0x1af4 || desc.DeviceId != 0x10f1) {
		printf("d3d11tri: expected Kosmodrom, got pci=%04x:%04x\n", desc.VendorId, desc.DeviceId);
		return 1;
	}
	return probe_arch("d3d11tri", RUXN_UMD_DLL, RUXN_D3D11_DLL, RUXN_WINEMETAL_DLL);
}

// Reuse both textures. A second read must show the new rectangle and
// preserve the first clear everywhere else, including the four edges.
static int run_arch(ID3D11Device *device, ID3D11DeviceContext *context)
{
	static const FLOAT colours[][4] = { { 1, 0, 0, 1 }, { 0, 1, 1, 1 } };
	static const BYTE rgba[][4] = { { 255, 0, 0, 255 }, { 0, 255, 255, 255 } };
	static const D3D11_RECT rect = { 5, 7, 37, 26 };
	D3D11_TEXTURE2D_DESC desc = { 48, 32, 1, 1, DXGI_FORMAT_R8G8B8A8_UNORM, { 1, 0 }, D3D11_USAGE_DEFAULT,
				      D3D11_BIND_RENDER_TARGET, 0, 0 };
	ID3D11DeviceContext1 *context1;
	ID3D11Texture2D *target, *staging;
	ID3D11RenderTargetView *view;
	D3D11_MAPPED_SUBRESOURCE map;
	UINT levels, frame, pixels = 0;
	int failed = 0;

	if (arch_driver(device))
		return 1;
	CHECK("sample quality", ID3D11Device_CheckMultisampleQualityLevels(device, desc.Format, 1, &levels));
	if (levels != 1) {
		printf("d3d11tri: single-sample quality levels %u\n", levels);
		return 1;
	}
	CHECK("ID3D11DeviceContext1", ID3D11DeviceContext_QueryInterface(context, &IID_ID3D11DeviceContext1,
									 (void **)&context1));
	CHECK("arch target", ID3D11Device_CreateTexture2D(device, &desc, NULL, &target));
	CHECK("arch view", ID3D11Device_CreateRenderTargetView(device, (ID3D11Resource *)target, NULL, &view));
	desc.Usage = D3D11_USAGE_STAGING;
	desc.BindFlags = 0;
	desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
	CHECK("arch staging", ID3D11Device_CreateTexture2D(device, &desc, NULL, &staging));
	for (frame = 0; frame < 2 && !failed; frame++) {
		LONG x, y;

		if (!frame)
			ID3D11DeviceContext_ClearRenderTargetView(context, view, colours[0]);
		else
			ID3D11DeviceContext1_ClearView(context1, (ID3D11View *)view, colours[1], &rect, 1);
		ID3D11DeviceContext_CopyResource(context, (ID3D11Resource *)staging, (ID3D11Resource *)target);
		CHECK("arch map", ID3D11DeviceContext_Map(context, (ID3D11Resource *)staging, 0, D3D11_MAP_READ, 0, &map));
		if (!map.pData || map.RowPitch < desc.Width * 4) {
			printf("d3d11tri: invalid readback, pitch=%u\n", map.RowPitch);
			failed = 1;
		}
		for (y = 0; y < (LONG)desc.Height && !failed; y++) {
			const BYTE *row = (const BYTE *)map.pData + (size_t)y * map.RowPitch;

			for (x = 0; x < (LONG)desc.Width; x++) {
				const BYTE *p = row + x * 4;
				BOOL changed = frame && x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom;

				if (memcmp(p, rgba[changed], 4)) {
					printf("d3d11tri: arch frame=%u pixel=%ld,%ld rgba=%02x%02x%02x%02x\n",
					       frame, x, y, p[0], p[1], p[2], p[3]);
					failed = 1;
					break;
				}
				pixels++;
			}
		}
		ID3D11DeviceContext_Unmap(context, (ID3D11Resource *)staging, 0);
	}
	ID3D11Texture2D_Release(staging);
	ID3D11RenderTargetView_Release(view);
	ID3D11Texture2D_Release(target);
	ID3D11DeviceContext1_Release(context1);
	CHECK("arch device status", ID3D11Device_GetDeviceRemovedReason(device));
	if (!failed)
		printf("d3d11tri: arch PASS frames=%u pixels=%u\n", frame, pixels);
	return failed;
}

// Check the UMD's CPU recording clock. Read the later timestamp first, read
// the earlier one twice and reuse both queries for a second interval.
static int run_timestamps(ID3D11Device *device, ID3D11DeviceContext *context)
{
	ID3D11Query *queries[3] = { NULL, NULL, NULL };
	D3D11_QUERY_DESC desc = { D3D11_QUERY_TIMESTAMP_DISJOINT, 0 };
	LARGE_INTEGER frequency, before, after;
	UINT64 previous = 0;
	UINT i;
	int failed = 1;

	if (!QueryPerformanceFrequency(&frequency) || frequency.QuadPart <= 0)
		return 1;
	for (i = 0; i < ARRAYSIZE(queries); i++) {
		HRESULT hr = ID3D11Device_CreateQuery(device, &desc, &queries[i]);

		if (FAILED(hr)) {
			printf("d3d11tri: CreateQuery %u failed, 0x%08lx\n", i, hr);
			goto done;
		}
		desc.Query = D3D11_QUERY_TIMESTAMP;
	}
	for (i = 0; i < 2; i++) {
		D3D11_QUERY_DATA_TIMESTAMP_DISJOINT clock = { 0 };
		ID3D11Asynchronous *interval = (ID3D11Asynchronous *)queries[0];
		ID3D11Asynchronous *a = (ID3D11Asynchronous *)queries[1];
		ID3D11Asynchronous *b = (ID3D11Asynchronous *)queries[2];
		UINT64 start = 0, end = 0, again = 0;

		QueryPerformanceCounter(&before);
		ID3D11DeviceContext_Begin(context, interval);
		ID3D11DeviceContext_End(context, a);
		ID3D11DeviceContext_Flush(context);
		Sleep(1);
		ID3D11DeviceContext_End(context, b);
		ID3D11DeviceContext_End(context, interval);
		ID3D11DeviceContext_Flush(context);
		QueryPerformanceCounter(&after);
		if (ID3D11DeviceContext_GetData(context, interval, &clock, sizeof(clock), 0) != S_OK ||
		    ID3D11DeviceContext_GetData(context, b, &end, sizeof(end), 0) != S_OK ||
		    ID3D11DeviceContext_GetData(context, a, &start, sizeof(start), 0) != S_OK ||
		    ID3D11DeviceContext_GetData(context, a, &again, sizeof(again), 0) != S_OK) {
			printf("d3d11tri: CPU timestamp GetData failed or still pending\n");
			goto done;
		}
		printf("d3d11tri: CPU timestamps %u start %llu end %llu reread %llu Hz %llu disjoint %d\n",
		       i, start, end, again, clock.Frequency, clock.Disjoint);
		if (clock.Disjoint || clock.Frequency != (UINT64)frequency.QuadPart || start != again ||
		    start < (UINT64)before.QuadPart || end > (UINT64)after.QuadPart || start >= end || start < previous)
			goto done;
		previous = end;
	}
	failed = 0;
done:
	for (i = 0; i < ARRAYSIZE(queries); i++)
		if (queries[i])
			ID3D11Query_Release(queries[i]);
	printf("d3d11tri: CPU timestamp queries %s\n", failed ? "FAIL" : "PASS");
	return failed;
}

// Save the prefix both before and after a NO_OVERWRITE append. Queue every
// generation before reading any back, so a later DISCARD must leave earlier
// copies intact. The untouched words around the copies must stay at 0xa5.
static int run_uploads(ID3D11Device *device, ID3D11DeviceContext *context)
{
	enum { SKIP = 3, PREFIX = 13, TOTAL = 61, STRIDE = PREFIX + TOTAL + 3, ROUNDS = 8 };
	UINT expected[ROUNDS * STRIDE], data[TOTAL];
	D3D11_SUBRESOURCE_DATA initial = { expected, 0, 0 };
	D3D11_BUFFER_DESC desc = { (SKIP + TOTAL) * sizeof(UINT), D3D11_USAGE_DYNAMIC,
				   D3D11_BIND_VERTEX_BUFFER, D3D11_CPU_ACCESS_WRITE, 0, 0 };
	ID3D11Buffer *upload = NULL, *copies = NULL, *staging = NULL;
	D3D11_MAPPED_SUBRESOURCE mapped;
	const UINT *words;
	UINT round, i;
	HRESULT hr;
	int failed = 1;

	hr = ID3D11Device_CreateBuffer(device, &desc, NULL, &upload);
	if (FAILED(hr))
		goto done;
	memset(expected, 0xa5, sizeof(expected));
	desc.ByteWidth = sizeof(expected);
	desc.Usage = D3D11_USAGE_DEFAULT;
	desc.BindFlags = 0;
	desc.CPUAccessFlags = 0;
	hr = ID3D11Device_CreateBuffer(device, &desc, &initial, &copies);
	if (FAILED(hr))
		goto done;
	desc.Usage = D3D11_USAGE_STAGING;
	desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
	hr = ID3D11Device_CreateBuffer(device, &desc, NULL, &staging);
	if (FAILED(hr))
		goto done;

	for (round = 0; round < ROUNDS; round++) {
		UINT dst = round * STRIDE + 1;
		D3D11_BOX box = { SKIP * sizeof(UINT), 0, 0, (SKIP + PREFIX) * sizeof(UINT), 1, 1 };

		for (i = 0; i < TOTAL; i++)
			data[i] = 0x12340000u + (round << 8) + i;
		hr = ID3D11DeviceContext_Map(context, (ID3D11Resource *)upload, 0, D3D11_MAP_WRITE_DISCARD, 0, &mapped);
		if (FAILED(hr))
			goto done;
		memcpy((UINT *)mapped.pData + SKIP, data, PREFIX * sizeof(UINT));
		ID3D11DeviceContext_Unmap(context, (ID3D11Resource *)upload, 0);
		ID3D11DeviceContext_CopySubresourceRegion(context, (ID3D11Resource *)copies, 0, dst * sizeof(UINT),
							 0, 0, (ID3D11Resource *)upload, 0, &box);
		memcpy(expected + dst, data, PREFIX * sizeof(UINT));

		hr = ID3D11DeviceContext_Map(context, (ID3D11Resource *)upload, 0, D3D11_MAP_WRITE_NO_OVERWRITE, 0, &mapped);
		if (FAILED(hr))
			goto done;
		memcpy((UINT *)mapped.pData + SKIP + PREFIX, data + PREFIX, (TOTAL - PREFIX) * sizeof(UINT));
		ID3D11DeviceContext_Unmap(context, (ID3D11Resource *)upload, 0);
		dst += PREFIX + 1;
		box.right = (SKIP + TOTAL) * sizeof(UINT);
		ID3D11DeviceContext_CopySubresourceRegion(context, (ID3D11Resource *)copies, 0, dst * sizeof(UINT),
							 0, 0, (ID3D11Resource *)upload, 0, &box);
		memcpy(expected + dst, data, sizeof(data));
	}
	ID3D11DeviceContext_CopyResource(context, (ID3D11Resource *)staging, (ID3D11Resource *)copies);
	hr = ID3D11DeviceContext_Map(context, (ID3D11Resource *)staging, 0, D3D11_MAP_READ, 0, &mapped);
	if (FAILED(hr))
		goto done;
	words = mapped.pData;
	for (i = 0; i < ARRAYSIZE(expected); i++)
		if (words[i] != expected[i]) {
			printf("d3d11tri: upload %u word %u: got %08x, expected %08x\n",
			       i / STRIDE, i % STRIDE, words[i], expected[i]);
			break;
		}
	ID3D11DeviceContext_Unmap(context, (ID3D11Resource *)staging, 0);
	hr = ID3D11Device_GetDeviceRemovedReason(device);
	failed = FAILED(hr) || i != ARRAYSIZE(expected);
done:
	if (FAILED(hr))
		printf("d3d11tri: upload error 0x%08lx\n", hr);
	if (staging)
		ID3D11Buffer_Release(staging);
	if (copies)
		ID3D11Buffer_Release(copies);
	if (upload)
		ID3D11Buffer_Release(upload);
	printf("d3d11tri: dynamic uploads %s\n", failed ? "FAIL" : "PASS");
	return failed;
}

// Check only active bytes. Mapped row padding is unspecified. NV12 has
// height Y rows followed by height/2 UV rows with the same byte width.
static int check_rows(ID3D11DeviceContext *context, ID3D11Texture2D *texture, const char *label,
		      const D3D11_SUBRESOURCE_DATA expected[2], UINT width, UINT rows)
{
	UINT slice, row, x;

	for (slice = 0; slice < 2; slice++) {
		D3D11_MAPPED_SUBRESOURCE mapped = { 0 };
		UINT pitch = expected[slice].SysMemPitch;
		int failed = 0;
		HRESULT hr = ID3D11DeviceContext_Map(context, (ID3D11Resource *)texture, slice, D3D11_MAP_READ, 0, &mapped);

		if (FAILED(hr)) {
			printf("d3d11tri: %s Map READ slice %u failed, 0x%08lx\n", label, slice, hr);
			return 1;
		}
		printf("d3d11tri: %s width %u slice %u source pitch %u mapped pitch %u\n",
		       label, width, slice, pitch, mapped.RowPitch);
		if (!mapped.pData || mapped.RowPitch < width) {
			printf("d3d11tri: %s invalid mapping, data %p\n", label, mapped.pData);
			failed = 1;
		}
		for (row = 0; !failed && row < rows; row++) {
			const BYTE *actual = (const BYTE *)mapped.pData + (SIZE_T)row * mapped.RowPitch;
			const BYTE *want = (const BYTE *)expected[slice].pSysMem + row * pitch;

			for (x = 0; x < width; x++)
				if (actual[x] != want[x]) {
					printf("d3d11tri: %s slice %u row %u byte %u: got %02x, expected %02x\n",
					       label, slice, row, x, actual[x], want[x]);
					failed = 1;
					break;
				}
		}
		ID3D11DeviceContext_Unmap(context, (ID3D11Resource *)texture, slice);
		if (failed)
			return 1;
	}
	return 0;
}

// At each width supply one tight slice and one padded slice. At width
// 24 even the mapped rows have padding, since the driver aligns to 16.
static int nv12_array(ID3D11Device *device, ID3D11DeviceContext *context, UINT width)
{
	enum { HEIGHT = 10, ROWS = HEIGHT + HEIGHT / 2, SLICES = 2, MAX_PITCH = 48 };
	BYTE pixels[SLICES][ROWS * MAX_PITCH];
	D3D11_SUBRESOURCE_DATA initial[SLICES];
	D3D11_TEXTURE2D_DESC desc = { width, HEIGHT, 1, SLICES, DXGI_FORMAT_NV12, { 1, 0 },
				     D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ, 0 };
	ID3D11Texture2D *texture;
	UINT slice, row, x;
	int failed;

	memset(pixels, 0xdd, sizeof(pixels));
	for (slice = 0; slice < SLICES; slice++) {
		UINT pitch = slice ? MAX_PITCH : width;

		initial[slice].pSysMem = pixels[slice];
		initial[slice].SysMemPitch = pitch;
		initial[slice].SysMemSlicePitch = ROWS * pitch;
		for (row = 0; row < ROWS; row++)
			for (x = 0; x < width; x++)
				pixels[slice][row * pitch + x] = (BYTE)(1 + 113 * slice + 19 * row + 7 * x);
	}
	CHECK("NV12 CreateTexture2D", ID3D11Device_CreateTexture2D(device, &desc, initial, &texture));
	failed = check_rows(context, texture, "NV12", initial, width, ROWS);
	ID3D11Texture2D_Release(texture);
	return failed;
}

static int run_nv12(ID3D11Device *device, ID3D11DeviceContext *context)
{
	UINT support = 0;
	int failed = 1;

	CHECK("CheckFormatSupport(NV12)", ID3D11Device_CheckFormatSupport(device, DXGI_FORMAT_NV12, &support));
	printf("d3d11tri: NV12 format support 0x%08x\n", support);
	if (!(support & D3D11_FORMAT_SUPPORT_TEXTURE2D))
		printf("d3d11tri: NV12 lacks TEXTURE2D support\n");
	else
		failed = nv12_array(device, context, 32) || nv12_array(device, context, 24);
	CHECK("NV12 device status", ID3D11Device_GetDeviceRemovedReason(device));
	printf("d3d11tri: NV12 staging %s\n", failed ? "FAIL" : "PASS");
	return failed;
}

// Copy a two-slice array, then replace one rectangle in each slice from
// the opposite slice of a smaller array. Every byte outside it is a guard.
static int copy_array(ID3D11Device *device, ID3D11DeviceContext *context, DXGI_FORMAT format, UINT bpp, BOOL gpu)
{
	enum { WIDTH = 42, HEIGHT = 20, PW = 24, PH = 14, MAX_PITCH = WIDTH * 4 + 16 };
	const D3D11_BOX box = { 4, 2, 0, 20, 10, 1 };
	BOOL planar = format == DXGI_FORMAT_NV12;
	UINT rows = planar ? HEIGHT + HEIGHT / 2 : HEIGHT;
	BYTE pixels[2][2][MAX_PITCH * (HEIGHT + HEIGHT / 2)];
	D3D11_SUBRESOURCE_DATA data[2][2];
	D3D11_TEXTURE2D_DESC desc = { WIDTH, HEIGHT, 1, 2, format, { 1, 0 },
				     D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ, 0 };
	ID3D11Texture2D *seed = NULL, *target = NULL, *transfer = NULL, *patch = NULL;
	UINT image, slice, row, x;
	int failed = 1;
	HRESULT hr;

	printf("d3d11tri: format %u via %s\n", format, gpu ? "DEFAULT" : "STAGING");
	memset(pixels, 0xdd, sizeof(pixels));
	for (image = 0; image < 2; image++)
		for (slice = 0; slice < 2; slice++) {
			UINT bytes = (image ? PW : WIDTH) * bpp;
			UINT pitch = bytes + 8 + 8 * slice;
			UINT height = image ? PH : HEIGHT;
			UINT count = planar ? height + height / 2 : height;

			data[image][slice] = (D3D11_SUBRESOURCE_DATA){ pixels[image][slice], pitch, pitch * count };
			for (row = 0; row < count; row++)
				for (x = 0; x < bytes; x++)
					pixels[image][slice][row * pitch + x] = (BYTE)(53 * image + 113 * slice + 19 * row + 7 * x);
		}
	hr = ID3D11Device_CreateTexture2D(device, &desc, data[0], &seed);
	if (FAILED(hr))
		goto done;
	hr = ID3D11Device_CreateTexture2D(device, &desc, NULL, &target);
	if (FAILED(hr))
		goto done;
	if (gpu) {
		desc.Usage = D3D11_USAGE_DEFAULT;
		desc.CPUAccessFlags = 0;
		hr = ID3D11Device_CreateTexture2D(device, &desc, NULL, &transfer);
		if (FAILED(hr))
			goto done;
		ID3D11DeviceContext_CopyResource(context, (ID3D11Resource *)transfer, (ID3D11Resource *)seed);
	}
	ID3D11DeviceContext_CopyResource(context, (ID3D11Resource *)target, (ID3D11Resource *)(gpu ? transfer : seed));
	if (check_rows(context, target, "CopyResource", data[0], WIDTH * bpp, rows))
		goto done;

	desc.Width = PW;
	desc.Height = PH;
	hr = ID3D11Device_CreateTexture2D(device, &desc, data[1], &patch);
	if (FAILED(hr))
		goto done;
	for (slice = 0; slice < 2; slice++) {
		UINT dx = 8 + 4 * slice, dy = 6 + 2 * slice;
		UINT dst_pitch = data[0][slice].SysMemPitch, src_pitch = data[1][1 - slice].SysMemPitch;

		ID3D11DeviceContext_CopySubresourceRegion(context, (ID3D11Resource *)target, slice, dx, dy, 0,
							 (ID3D11Resource *)patch, 1 - slice, &box);
		for (row = 0; row < (planar ? 12u : 8u); row++) {
			UINT src_row = row < 8 ? 2 + row : PH + 1 + (row - 8);
			UINT dst_row = row < 8 ? dy + row : HEIGHT + dy / 2 + (row - 8);

			memcpy(pixels[0][slice] + dst_row * dst_pitch + dx * bpp,
			       pixels[1][1 - slice] + src_row * src_pitch + 4 * bpp, 16 * bpp);
		}
	}
	failed = check_rows(context, target, "CopySubresourceRegion", data[0], WIDTH * bpp, rows);
done:
	if (FAILED(hr))
		printf("d3d11tri: texture creation failed, 0x%08lx\n", hr);
	if (patch)
		ID3D11Texture2D_Release(patch);
	if (transfer)
		ID3D11Texture2D_Release(transfer);
	if (target)
		ID3D11Texture2D_Release(target);
	if (seed)
		ID3D11Texture2D_Release(seed);
	return failed;
}

static int run_copies(ID3D11Device *device, ID3D11DeviceContext *context, BOOL planar)
{
	int failed;

	if (planar) {
		failed = copy_array(device, context, DXGI_FORMAT_NV12, 1, FALSE);
		failed |= copy_array(device, context, DXGI_FORMAT_NV12, 1, TRUE);
	} else {
		failed = copy_array(device, context, DXGI_FORMAT_B8G8R8A8_UNORM, 4, TRUE);
		failed |= copy_array(device, context, DXGI_FORMAT_R8G8B8A8_UNORM, 4, TRUE);
		failed |= copy_array(device, context, DXGI_FORMAT_R8_UNORM, 1, TRUE);
		failed |= copy_array(device, context, DXGI_FORMAT_R8G8_UNORM, 2, TRUE);
	}
	CHECK("copy device status", ID3D11Device_GetDeviceRemovedReason(device));
	printf("d3d11tri: %s copies %s\n", planar ? "NV12" : "texture", failed ? "FAIL" : "PASS");
	return failed;
}

// compute: the compute shader of make_dxbc.py over four groups of 64, each
// thread writing its own number into a raw buffer; then the buffer read
// back. 0 when every word i holds i.
#define COMPUTE_GROUPS 4
#define COMPUTE_WORDS (COMPUTE_GROUPS * 64)

static int run_compute(ID3D11Device *device, ID3D11DeviceContext *context)
{
	D3D11_BUFFER_DESC bd;
	D3D11_UNORDERED_ACCESS_VIEW_DESC ud;
	D3D11_MAPPED_SUBRESOURCE mapped;
	ID3D11Buffer *buffer, *staging;
	ID3D11UnorderedAccessView *uav;
	ID3D11ComputeShader *cs;
	const UINT *words;
	UINT i, wrong = 0;

	memset(&bd, 0, sizeof(bd));
	bd.ByteWidth = COMPUTE_WORDS * 4;
	bd.Usage = D3D11_USAGE_DEFAULT;
	bd.BindFlags = D3D11_BIND_UNORDERED_ACCESS;
	bd.MiscFlags = D3D11_RESOURCE_MISC_BUFFER_ALLOW_RAW_VIEWS;
	CHECK("the compute buffer", ID3D11Device_CreateBuffer(device, &bd, NULL, &buffer));
	bd.Usage = D3D11_USAGE_STAGING;
	bd.BindFlags = 0;
	bd.MiscFlags = 0;
	bd.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
	CHECK("the staging buffer", ID3D11Device_CreateBuffer(device, &bd, NULL, &staging));
	memset(&ud, 0, sizeof(ud));
	ud.Format = DXGI_FORMAT_R32_TYPELESS;
	ud.ViewDimension = D3D11_UAV_DIMENSION_BUFFER;
	ud.Buffer.NumElements = COMPUTE_WORDS;
	ud.Buffer.Flags = D3D11_BUFFER_UAV_FLAG_RAW;
	CHECK("the unordered access view", ID3D11Device_CreateUnorderedAccessView(device, (ID3D11Resource *)buffer,
										   &ud, &uav));
	CHECK("the compute shader", ID3D11Device_CreateComputeShader(device, compute_cs_dxbc, sizeof(compute_cs_dxbc),
								     NULL, &cs));
	ID3D11DeviceContext_CSSetShader(context, cs, NULL, 0);
	ID3D11DeviceContext_CSSetUnorderedAccessViews(context, 0, 1, &uav, NULL);
	ID3D11DeviceContext_Dispatch(context, COMPUTE_GROUPS, 1, 1);
	ID3D11DeviceContext_CopyResource(context, (ID3D11Resource *)staging, (ID3D11Resource *)buffer);
	CHECK("the map", ID3D11DeviceContext_Map(context, (ID3D11Resource *)staging, 0, D3D11_MAP_READ, 0, &mapped));
	words = mapped.pData;
	for (i = 0; i < COMPUTE_WORDS; i++)
		if (words[i] != i) {
			if (wrong < 4)
				printf("d3d11tri: word %u is %u\n", i, words[i]);
			wrong++;
		}
	ID3D11DeviceContext_Unmap(context, (ID3D11Resource *)staging, 0);
	printf("d3d11tri: compute: %u of %u words wrong\n", wrong, COMPUTE_WORDS);
	return wrong ? 1 : 0;
}

int main(int argc, char **argv)
{
	static const float clear[4] = { 0.25f, 0.25f, 0.25f, 1.0f };
	ID3D11Device *device;
	ID3D11DeviceContext *context;
	ID3D11Texture2D *target, *staging;
	ID3D11RenderTargetView *view;
	ID3D11VertexShader *vs;
	ID3D11PixelShader *ps;
	ID3D11RasterizerState *raster;
	ID3D11DepthStencilState *depth;
	D3D_FEATURE_LEVEL level;
	D3D11_TEXTURE2D_DESC desc;
	D3D11_RASTERIZER_DESC rd;
	D3D11_DEPTH_STENCIL_DESC dd;
	D3D11_VIEWPORT viewport = { 0, 0, W, H, 0, 1 };
	D3D11_MAPPED_SUBRESOURCE mapped;
	ULONG lit, clear_count;
	WCHAR *slash;
	BOOL system, quad, clearview, compute;
	BOOL visibility = argc == 2 && !strcmp(argv[1], "visibility");
	const char *out;

	if (argc == 2 && (!strcmp(argv[1], "timestamps") || !strcmp(argv[1], "uploads") || !strcmp(argv[1], "nv12") ||
			  !strcmp(argv[1], "copies") || !strcmp(argv[1], "nv12copy") || !strcmp(argv[1], "arch") ||
			  !strcmp(argv[1], "counter"))) {
		int failed;

		CHECK("D3D11CreateDevice", system_device(&device, &level, &context));
		if (!strcmp(argv[1], "arch"))
			failed = run_arch(device, context);
		else if (!strcmp(argv[1], "counter")) {
			failed = run_counter(device, context);
			printf("d3d11tri: counter %s\n", failed ? "FAIL" : "PASS");
		} else if (!strcmp(argv[1], "copies") || !strcmp(argv[1], "nv12copy"))
			failed = run_copies(device, context, !strcmp(argv[1], "nv12copy"));
		else if (!strcmp(argv[1], "nv12"))
			failed = run_nv12(device, context);
		else if (!strcmp(argv[1], "uploads"))
			failed = run_uploads(device, context);
		else
			failed = run_timestamps(device, context);
		ID3D11DeviceContext_Release(context);
		ID3D11Device_Release(device);
		return failed;
	}
	quad = argc == 4 && !strcmp(argv[2], "quad");
	// clearview: after the triangle, ClearView with one rectangle (the
	// middle half) in red, as Direct2D and Notepad clear parts of a target:
	// DXMT draws that with its helper functions (helpers/).
	clearview = argc == 4 && !strcmp(argv[2], "clearview");
	compute = argc == 4 && !strcmp(argv[2], "compute");
	if (!visibility && ((argc != 3 && !quad && !clearview && !compute) ||
			    (strcmp(argv[1], "dxmt") && strcmp(argv[1], "system")))) {
		printf("usage: d3d11tri arch | visibility | timestamps | uploads | nv12 | copies | nv12copy | counter | dxmt|system [quad|clearview|compute] OUT.ppm\n");
		return 2;
	}
	out = visibility ? NULL : argv[argc - 1];
	system = visibility || !strcmp(argv[1], "system");
	GetModuleFileNameW(NULL, folder, MAX_PATH);
	slash = wcsrchr(folder, L'\\');
	if (!slash)
		return 1;
	*slash = 0;

	CHECK("D3D11CreateDevice", system ? system_device(&device, &level, &context) :
					     dxmt_device(&device, &level, &context));
	if (visibility) {
		if (arch_driver(device))
			return 1;
	} else
		printf("d3d11tri: device at feature level 0x%x\n", level);
	if (compute)
		return run_compute(device, context);

	memset(&desc, 0, sizeof(desc));
	desc.Width = W;
	desc.Height = H;
	desc.MipLevels = 1;
	desc.ArraySize = 1;
	desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
	desc.SampleDesc.Count = 1;
	desc.Usage = D3D11_USAGE_DEFAULT;
	desc.BindFlags = D3D11_BIND_RENDER_TARGET | (quad ? D3D11_BIND_SHADER_RESOURCE : 0);
	CHECK("the render target", ID3D11Device_CreateTexture2D(device, &desc, NULL, &target));
	desc.Usage = D3D11_USAGE_STAGING;
	desc.BindFlags = 0;
	desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
	CHECK("the staging texture", ID3D11Device_CreateTexture2D(device, &desc, NULL, &staging));
	CHECK("the view", ID3D11Device_CreateRenderTargetView(device, (ID3D11Resource *)target, NULL, &view));
	CHECK("the vertex shader", ID3D11Device_CreateVertexShader(device, triangle_vs_dxbc, sizeof(triangle_vs_dxbc),
								  NULL, &vs));
	CHECK("the pixel shader", ID3D11Device_CreatePixelShader(device, triangle_ps_dxbc, sizeof(triangle_ps_dxbc),
								NULL, &ps));
	// Nothing culled and no depth test: Metal's defaults, as pvgtri draws.
	memset(&rd, 0, sizeof(rd));
	rd.FillMode = D3D11_FILL_SOLID;
	rd.CullMode = D3D11_CULL_NONE;
	rd.DepthClipEnable = TRUE;
	CHECK("the rasterizer state", ID3D11Device_CreateRasterizerState(device, &rd, &raster));
	memset(&dd, 0, sizeof(dd));
	dd.DepthEnable = FALSE;
	dd.DepthWriteMask = D3D11_DEPTH_WRITE_MASK_ZERO;
	dd.DepthFunc = D3D11_COMPARISON_ALWAYS;
	CHECK("the depth state", ID3D11Device_CreateDepthStencilState(device, &dd, &depth));

	ID3D11DeviceContext_OMSetRenderTargets(context, 1, &view, NULL);
	ID3D11DeviceContext_OMSetDepthStencilState(context, depth, 0);
	ID3D11DeviceContext_RSSetState(context, raster);
	ID3D11DeviceContext_RSSetViewports(context, 1, &viewport);
	ID3D11DeviceContext_IASetInputLayout(context, NULL);
	ID3D11DeviceContext_IASetPrimitiveTopology(context, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
	ID3D11DeviceContext_VSSetShader(context, vs, NULL, 0);
	ID3D11DeviceContext_PSSetShader(context, ps, NULL, 0);
	ID3D11DeviceContext_ClearRenderTargetView(context, view, clear);
	ID3D11DeviceContext_Draw(context, 3, 0);
	if (clearview) {
		static const float red[4] = { 1.0f, 0.0f, 0.0f, 1.0f };
		D3D11_RECT middle = { W / 4, H / 4, 3 * W / 4, 3 * H / 4 };
		ID3D11DeviceContext1 *context1;

		CHECK("ID3D11DeviceContext1", ID3D11DeviceContext_QueryInterface(context, &IID_ID3D11DeviceContext1,
										 (void **)&context1));
		ID3D11DeviceContext1_ClearView(context1, (ID3D11View *)view, red, &middle, 1);
		ID3D11DeviceContext1_Release(context1);
	}
	if (quad && draw_quad(device, context, target, &desc) != 0)
		return 1;
	ID3D11DeviceContext_CopyResource(context, (ID3D11Resource *)staging,
					 (ID3D11Resource *)(quad ? quad_target : target));
	CHECK("the map", ID3D11DeviceContext_Map(context, (ID3D11Resource *)staging, 0, D3D11_MAP_READ, 0, &mapped));
	if (!visibility)
		printf("d3d11tri: mapped, %u bytes a row\n", mapped.RowPitch);
	if (!mapped.pData || mapped.RowPitch < W * 4 ||
	    !write_picture(out, mapped.pData, mapped.RowPitch, &lit, &clear_count)) {
		ID3D11DeviceContext_Unmap(context, (ID3D11Resource *)staging, 0);
		printf("d3d11tri: picture check failed for %s\n", out ? out : "visibility");
		return 1;
	}
	ID3D11DeviceContext_Unmap(context, (ID3D11Resource *)staging, 0);
	if (visibility) {
		int failed = d3d11_visibility(device, context, (ID3D11Resource *)target, (ID3D11Resource *)staging,
					       lit, clear_count);

		ID3D11DeviceContext_ClearState(context);
		ID3D11DepthStencilState_Release(depth);
		ID3D11RasterizerState_Release(raster);
		ID3D11PixelShader_Release(ps);
		ID3D11VertexShader_Release(vs);
		ID3D11RenderTargetView_Release(view);
		ID3D11Texture2D_Release(staging);
		ID3D11Texture2D_Release(target);
		ID3D11DeviceContext_Release(context);
		ID3D11Device_Release(device);
		return failed;
	}
	printf("d3d11tri: %lu of %d pixels not the clear colour, %lu of it, written to %s\n", lit, W * H, clear_count,
	       out);
	if (!lit || !clear_count)
		return 1;
	d3d11_uav_formats(device);
	// Occlusion queries over the same draw, the triangle's pixel count known.
	if (!quad && !clearview &&
	    d3d11_occlusion(device, context, (ID3D11Resource *)target, (ID3D11Resource *)staging, lit))
		return 1;
	return 0;
}
