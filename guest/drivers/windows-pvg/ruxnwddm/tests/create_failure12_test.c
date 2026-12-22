// SPDX-License-Identifier: MIT
//
// A Direct3D 12 resource whose kernel allocation fails leaves nothing behind.
// Runs umd12_resource.c over a stand-in device that counts what is held.
// build.sh makes create_failure12_test.exe, for Windows on Arm. It ends with
// 0, or with the line of the first check that failed.

#pragma clang diagnostic ignored "-Wunused-parameter"
#define INITGUID
#include "../umd12_resource.c"
#include "../umd_util.c"

static int held, made, deallocated;
static HRESULT result;
static BOOL no_allocation;

static ULONG STDMETHODCALLTYPE release(ID3D12Resource *r)
{
	return (ULONG)--held;
}

static ID3D12Resource *a_resource(void)
{
	static ID3D12ResourceVtbl calls = { .Release = release };
	static ID3D12Resource resource = { &calls };

	made++;
	held++;
	return &resource;
}

static HRESULT STDMETHODCALLTYPE create_committed(ID3D12Device *d, const D3D12_HEAP_PROPERTIES *hp,
						  D3D12_HEAP_FLAGS flags, const D3D12_RESOURCE_DESC *rd,
						  D3D12_RESOURCE_STATES state, const D3D12_CLEAR_VALUE *cv,
						  REFIID iid, void **out)
{
	*out = a_resource();
	return S_OK;
}

static HRESULT APIENTRY allocate_cb(D3D12DDI_HRTDEVICE d, D3D12DDICB_ALLOCATE_0022 *cb)
{
	if (no_allocation)
		return E_OUTOFMEMORY;
	((D3D12DDI_ALLOCATION_INFO_0022 *)cb->pAllocationInfo)[0].hAllocation = 1;
	cb->hKMResource = 2;
	return S_OK;
}

static HRESULT APIENTRY deallocate_cb(D3D12DDI_HRTDEVICE d, const D3D12DDICB_DEALLOCATE_0022 *cb)
{
	deallocated++;
	return S_OK;
}

// A swap chain buffer the display cannot show gets a second texture.
BOOL umd12_present_convertible(const D3D12_RESOURCE_DESC *rd)
{
	return rd->Format == DXGI_FORMAT_R10G10B10A2_UNORM;
}

HRESULT umd12_present_make_display(UMD12_DEVICE *dev, UMD12_RESOURCE *r)
{
	r->display = a_resource();
	r->surface_token = 7;
	return S_OK;
}

BOOL umd12_timeline_on;
BOOL umd12_inner_hdr10(void) { return FALSE; }
BOOL umd12_inner_surface_next(UINT width, UINT height) { return TRUE; }
BOOL umd12_inner_surface_import_next(ULONG64 token, UINT width, UINT height) { return FALSE; }
ULONG64 umd12_inner_surface_token(void) { return 7; }
HRESULT umd12_create_reserved(UMD12_DEVICE *dev, UMD12_RESOURCE *r, const D3D12DDIARG_CREATERESOURCE_0003 *args)
{
	return E_FAIL;
}
HRESULT umd12_ret(const char *ddi, HRESULT hr) { return hr; }
void umd12_lock(UMD12_DEVICE *dev) { }
void umd12_unlock(UMD12_DEVICE *dev) { }
void umd12_blt_forget(ULONG64 token) { }
void umd12_present_forget(ID3D12Resource *display) { }
void umd12_tiles_free(UMD12_RESOURCE *r) { }
void umd12_tr_resource_gone(UMD12_RESOURCE *r) { }
void umd12_time_placement(LONG64 start, LONG64 end) { }
void umd12_log_heap_res_sizes(const D3D12DDIARG_CREATEHEAP_0001 *heap_args,
			      const D3D12DDIARG_CREATERESOURCE_0003 *res_args,
			      D3D12DDI_HEAP_AND_RESOURCE_SIZES s) { }
void umd12_log_heap_res_call(const D3D12DDIARG_CREATEHEAP_0001 *heap_args, D3D12DDI_HHEAP h,
			     D3D12DDI_HRTRESOURCE hrt, const D3D12DDIARG_CREATERESOURCE_0003 *res_args,
			     D3D12DDI_HRESOURCE hres) { }
void umd12_log_heap_res_result(const UMD12_HEAP *h, const UMD12_RESOURCE *r, const UMD12_HEAP *placement,
			       HRESULT hr) { }
void umd_log(const char *what, ULONG64 value) { }
void umd_log_args(const char *format, const ULONG64 *args) { }

static D3D12DDI_CORELAYER_DEVICECALLBACKS_0022 core = { .pfnAllocateCb = allocate_cb,
							.pfnDeallocateCb = deallocate_cb };
static ID3D12DeviceVtbl device_calls = { .CreateCommittedResource = create_committed };
static ID3D12Device inner = { &device_calls };
static UMD12_DEVICE device = { .inner = &inner, .core = &core };
static UMD12_HEAP heap;
static UMD12_RESOURCE resource;
static const D3D12DDI_HDEVICE hdevice = { &device };
static const D3D12DDI_HHEAP hheap = { &heap };
static const D3D12DDI_HRESOURCE hresource = { &resource };

static void create(DXGI_FORMAT format)
{
	D3D12DDIARG_CREATEHEAP_0001 heap_args = { .Flags = D3D12DDI_HEAP_FLAG_PRIMARY };
	D3D12DDIARG_CREATERESOURCE_0003 args = {
		.ResourceType = D3D12DDI_RT_TEXTURE2D, .Width = 16, .Height = 16, .DepthOrArraySize = 1,
		.MipLevels = 1, .Format = format, .SampleDesc = { 1, 0 },
	};
	D3D12DDI_HRTRESOURCE runtime = { &resource };

	held = made = deallocated = 0;
	result = umd12_create_heap_res(hdevice, &heap_args, hheap, runtime, &args, NULL, hresource);
}

#define CHECK(ok)	do { if (!(ok)) return __LINE__; } while (0)

int test_entry(void)
{
	// Made, then destroyed.
	create(DXGI_FORMAT_R10G10B10A2_UNORM);
	CHECK(result == S_OK && held == 2);
	destroy_heap_res12(hdevice, hheap, hresource);
	CHECK(!held && deallocated == 1);

	// No kernel allocation: over a surface, and with a texture beside it.
	no_allocation = TRUE;
	create(DXGI_FORMAT_B8G8R8A8_UNORM);
	CHECK(result == E_OUTOFMEMORY && made == 1 && !held);
	create(DXGI_FORMAT_R10G10B10A2_UNORM);
	CHECK(result == E_OUTOFMEMORY && made == 2 && !held);
	// Destroying what was not made changes nothing.
	destroy_heap_res12(hdevice, hheap, hresource);
	CHECK(!held && !deallocated);
	return 0;
}
