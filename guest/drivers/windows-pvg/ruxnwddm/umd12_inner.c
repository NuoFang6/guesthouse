// SPDX-License-Identifier: MIT
//
// Inner D3D12 device loader for OpenAdapter12: loads winemetal[32].dll,
// ruxndxgi[32].dll, and ruxnd3d12[_32].dll from beside ruxnumd[32].dll in
// the driver store and creates the inner DXMT ID3D12Device.

#include "umd12.h"

#define PATH_CHARS MAX_PATH

typedef HRESULT(WINAPI *PFN_CREATE_DXGI_FACTORY1)(REFIID riid, void **ppFactory);
typedef HRESULT(WINAPI *PFN_D3D12_SERIALIZE_VERSIONED_RS)(
	const D3D12_VERSIONED_ROOT_SIGNATURE_DESC *pRootSignature, ID3DBlob **ppBlob,
	ID3DBlob **ppErrorBlob);
typedef BOOL(WINAPI *SURFACE_NEXT)(UINT width, UINT height);
typedef BOOL(WINAPI *SURFACE_IMPORT_NEXT)(ULONG64 token, UINT width, UINT height);
typedef ULONG64(WINAPI *SURFACE_TOKEN)(void);
typedef unsigned(WINAPI *WORK_LOST)(void);

static INIT_ONCE load12_once = INIT_ONCE_STATIC_INIT;
static PFN_CREATE_DXGI_FACTORY1 create_dxgi_factory1;
static PFN_D3D12_CREATE_DEVICE create_d3d12_device;
static PFN_D3D12_SERIALIZE_VERSIONED_RS serialize_rs;
typedef BOOL (WINAPI *HDR10_SUPPORTED)(void);
static HDR10_SUPPORTED hdr10_supported;
typedef _Bool (__cdecl *HAS_KOSM_FEATURE)(void);
static HAS_KOSM_FEATURE has_timestamps;
static HAS_KOSM_FEATURE has_logic_op;
static SURFACE_NEXT surface_next;
static SURFACE_IMPORT_NEXT surface_import_next;
static SURFACE_TOKEN surface_token;
static WORK_LOST work_lost;

static BOOL own_folder12(WCHAR *path, DWORD chars)
{
	HMODULE self;
	DWORD n, i, slash = 0;

	if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
				GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
				(LPCWSTR)(void *)umd12_inner_create_device, &self))
		return FALSE;
	n = GetModuleFileNameW(self, path, chars);
	if (!n || n >= chars)
		return FALSE;
	for (i = 0; i < n; i++)
		if (path[i] == L'\\')
			slash = i;
	path[slash + 1] = 0;
	return slash != 0;
}

static HMODULE load_beside12(const WCHAR *folder, const WCHAR *name)
{
	WCHAR path[PATH_CHARS];
	DWORD i = 0, j = 0;

	while (folder[i] && i < PATH_CHARS - 1)
		path[j++] = folder[i++];
	for (i = 0; name[i] && j < PATH_CHARS - 1; i++)
		path[j++] = name[i];
	path[j] = 0;
	return LoadLibraryExW(path, NULL, LOAD_WITH_ALTERED_SEARCH_PATH);
}

static BOOL CALLBACK load12(PINIT_ONCE once, PVOID param, PVOID *context)
{
	WCHAR folder[PATH_CHARS];
	HMODULE wm, dxgi, d3d12;
#ifdef _WIN64
	static const WCHAR wm_name[] = L"winemetal.dll";
	static const WCHAR dxgi_name[] = L"ruxndxgi.dll";
	static const WCHAR d3d12_name[] = L"ruxnd3d12.dll";
#else
	static const WCHAR wm_name[] = L"winemetal32.dll";
	static const WCHAR dxgi_name[] = L"ruxndxgi32.dll";
	static const WCHAR d3d12_name[] = L"ruxnd3d12_32.dll";
#endif

	UNREFERENCED_PARAMETER(once);
	UNREFERENCED_PARAMETER(param);
	UNREFERENCED_PARAMETER(context);
	if (!own_folder12(folder, PATH_CHARS))
		return TRUE;
	wm = load_beside12(folder, wm_name);
	dxgi = wm ? load_beside12(folder, dxgi_name) : NULL;
	d3d12 = dxgi ? load_beside12(folder, d3d12_name) : NULL;
	umd_log("umd12 inner: ruxnd3d12 loaded", d3d12 != NULL);
	if (!d3d12)
		return TRUE;
	create_dxgi_factory1 = (PFN_CREATE_DXGI_FACTORY1)(void *)
		GetProcAddress(dxgi, "CreateDXGIFactory1");
	create_d3d12_device = (PFN_D3D12_CREATE_DEVICE)(void *)
		GetProcAddress(d3d12, "D3D12CreateDevice");
	serialize_rs = (PFN_D3D12_SERIALIZE_VERSIONED_RS)(void *)
		GetProcAddress(d3d12, "D3D12SerializeVersionedRootSignature");
	hdr10_supported = (HDR10_SUPPORTED)(void *)GetProcAddress(wm, "RuxnSurfaceHdr10");
	has_logic_op = (HAS_KOSM_FEATURE)(void *)GetProcAddress(wm, "RuxnKosmHasLogicOp");
	has_timestamps = (HAS_KOSM_FEATURE)(void *)GetProcAddress(wm, "RuxnKosmHasTimestamps");
	surface_next = (SURFACE_NEXT)(void *)GetProcAddress(wm, "RuxnSurfaceNext");
	surface_import_next = (SURFACE_IMPORT_NEXT)(void *)
		GetProcAddress(wm, "RuxnSurfaceImportNext");
	surface_token = (SURFACE_TOKEN)(void *)GetProcAddress(wm, "RuxnSurfaceToken");
	work_lost = (WORK_LOST)(void *)GetProcAddress(wm, "RuxnWorkLost");
	return TRUE;
}

HRESULT umd12_inner_create_device(UMD12_DEVICE *dev)
{
	IDXGIFactory1 *factory = NULL;
	IDXGIAdapter1 *adapter = NULL;
	HRESULT hr;

	InitOnceExecuteOnce(&load12_once, load12, NULL, NULL);
	if (!create_dxgi_factory1 || !create_d3d12_device)
		return umd12_ret("inner device: DLLs not loaded", E_FAIL);
	hr = create_dxgi_factory1(&IID_IDXGIFactory1, (void **)&factory);
	if (FAILED(hr) || !factory) {
		umd_log("umd12 inner: CreateDXGIFactory1 failed", (ULONG)hr);
		return FAILED(hr) ? hr : E_FAIL;
	}
	hr = IDXGIFactory1_EnumAdapters1(factory, 0, &adapter);
	if (FAILED(hr) || !adapter) {
		umd_log("umd12 inner: EnumAdapters1(0) failed", (ULONG)hr);
		IDXGIFactory1_Release(factory);
		return FAILED(hr) ? hr : E_FAIL;
	}
	hr = create_d3d12_device((IUnknown *)adapter, UMD12_INNER_FEATURE_LEVEL,
				 &IID_ID3D12Device, (void **)&dev->inner);
	IDXGIAdapter1_Release(adapter);
	IDXGIFactory1_Release(factory);
	umd_logf("umd12 inner D3D12CreateDevice at feature level %x hr=%x",
		 (ULONG64)UMD12_INNER_FEATURE_LEVEL, (ULONG64)(ULONG)hr);
	return hr;
}

HRESULT umd12_inner_serialize_rootsig(const D3D12_VERSIONED_ROOT_SIGNATURE_DESC *desc, ID3DBlob **blob)
{
	ID3DBlob *err = NULL;
	HRESULT hr;

	InitOnceExecuteOnce(&load12_once, load12, NULL, NULL);
	if (!serialize_rs)
		return E_FAIL;
	hr = serialize_rs(desc, blob, &err);
	if (err)
		ID3D10Blob_Release(err);
	return hr;
}

BOOL umd12_inner_hdr10(void)
{
	return hdr10_supported && hdr10_supported();
}

BOOL umd12_inner_logic_op(void)
{
	return has_logic_op && has_logic_op();
}

BOOL umd12_inner_timestamps(void)
{
	return has_timestamps && has_timestamps();
}

BOOL umd12_inner_surface_next(UINT width, UINT height)
{
	return surface_next && surface_next(width, height);
}

BOOL umd12_inner_surface_import_next(ULONG64 token, UINT width, UINT height)
{
	return surface_import_next && surface_import_next(token, width, height);
}

ULONG64 umd12_inner_surface_token(void)
{
	return surface_token ? surface_token() : 0;
}

BOOL umd12_inner_work_lost(UMD12_DEVICE *dev)
{
	if (!dev)
		return FALSE;
	if (!dev->removed && work_lost && work_lost()) {
		dev->removed = TRUE;
		umd_log("umd12 inner: device removed after lost work", 1);
	}
	return dev->removed;
}

void umd12_lock(UMD12_DEVICE *dev)
{
	if (dev && dev->lock_ready)
		EnterCriticalSection(&dev->lock);
}

void umd12_unlock(UMD12_DEVICE *dev)
{
	if (dev && dev->lock_ready)
		LeaveCriticalSection(&dev->lock);
}

HRESULT umd12_error(UMD12_DEVICE *dev, HRESULT hr, const char *what)
{
	HRESULT inner = hr;

	if (umd12_inner_work_lost(dev))
		hr = DXGI_ERROR_DEVICE_REMOVED;
	else if (hr == E_OUTOFMEMORY || hr == E_INVALIDARG)
		;
	else
		hr = E_FAIL;
	umd_logf("umd12 FAIL %s inner hr=%x, runtime told %x", UMD_S(what ? what : "(unnamed)"),
		 (ULONG64)(ULONG)inner, (ULONG64)(ULONG)hr);
	if (dev && dev->core && dev->core->pfnSetErrorCb) {
		D3D10DDI_HRTDEVICE hrt = { dev->runtime.handle };

		dev->core->pfnSetErrorCb(hrt, hr);
	}
	return hr;
}
