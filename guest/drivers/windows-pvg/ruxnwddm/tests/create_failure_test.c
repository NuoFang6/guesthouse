// SPDX-License-Identifier: MIT
//
// A Direct3D 11 resource that cannot be made or opened leaves nothing behind.
// Runs umd_resource_inner.c over a stand-in device that counts what is held.
// build.sh makes create_failure_test.exe, for Windows on Arm. It ends with 0,
// or with the line of the first check that failed.

#pragma clang diagnostic ignored "-Wunused-parameter"
#include "../umd_resource_inner.c"
#include "../umd_util.c"

static int held;		// textures not yet let go
static int made, fail_at;	// the number of the texture that cannot be made, 0 for none
static DXGI_FORMAT made_formats[4];
static int errors, deallocated;
static BOOL no_allocation, lost;

static ULONG STDMETHODCALLTYPE release(ID3D11Texture2D *t)
{
	return (ULONG)--held;
}

static HRESULT STDMETHODCALLTYPE create_texture(ID3D11Device1 *d, const D3D11_TEXTURE2D_DESC *desc,
						const D3D11_SUBRESOURCE_DATA *data, ID3D11Texture2D **out)
{
	static ID3D11Texture2DVtbl calls = { .Release = release };
	static ID3D11Texture2D texture = { &calls };

	if (made < 4)
		made_formats[made] = desc->Format;
	if (++made == fail_at)
		return E_OUTOFMEMORY;
	held++;
	*out = &texture;
	return S_OK;
}

static HRESULT APIENTRY allocate_cb(HANDLE device, D3DDDICB_ALLOCATE *cb)
{
	if (no_allocation)
		return E_OUTOFMEMORY;
	cb->pAllocationInfo[0].hAllocation = 1;
	cb->hKMResource = 2;
	return S_OK;
}

static HRESULT APIENTRY deallocate_cb(HANDLE device, const D3DDDICB_DEALLOCATE *cb)
{
	deallocated++;
	return S_OK;
}

// umd_inner.c's, with a device that lost what it said it made.
HRESULT umd_inner_checked(HRESULT hr, void **out)
{
	if (FAILED(hr) || !lost)
		return hr;
	if (*out) {
		IUnknown_Release((IUnknown *)*out);
		*out = NULL;
	}
	return E_OUTOFMEMORY;
}

void umd_error(UMD_DEVICE *dev, HRESULT hr, const char *what)
{
	errors++;
}

void umd_inner_clear_failures(void) { }
BOOL umd_inner_work_lost(UMD_DEVICE *dev) { return FALSE; }
BOOL umd_inner_hdr10(void) { return FALSE; }
BOOL umd_inner_surface_next(UINT width, UINT height) { return TRUE; }
ULONG64 umd_inner_surface_token(void) { return 7; }
HRESULT umd_runtime_error(HRESULT hr) { return hr; }
void umd_lock(UMD_DEVICE *dev) { }
void umd_decoder_ready(UMD_DEVICE *dev, const UMD_RESOURCE *r, UINT slice) { }
void umd_decoder_bound(UMD_DEVICE *dev, BOOL compute) { }
void umd_unlock(UMD_DEVICE *dev) { }
void umd_make_resident(UMD_DEVICE *dev, D3DKMT_HANDLE allocation) { }
void umd_note(UMD_DEVICE *dev, unsigned int what, unsigned int value) { }
void umd_blt_forget(UMD_DEVICE *dev, ULONG64 a, ULONG64 b) { }
void umd_log(const char *what, ULONG64 value) { }

static ID3D11Device1Vtbl device_calls = { .CreateTexture2D = create_texture };
static ID3D11Device1 inner = { &device_calls };
static const D3DDDI_DEVICECALLBACKS kernel = { .pfnAllocateCb = allocate_cb, .pfnDeallocateCb = deallocate_cb };
static UMD_DEVICE device = { .inner = &inner, .kt = &kernel };
static UMD_RESOURCE resource;
static const D3D10DDI_HDEVICE hdevice = { &device };
static const D3D10DDI_HRESOURCE hresource = { &resource };
static const D3D10DDI_HRTRESOURCE runtime = { &resource };

static void create(DXGI_FORMAT format, UINT misc, UINT map, DXGI_DDI_PRIMARY_DESC *primary)
{
	D3D10DDI_MIPINFO mip = { 16, 16, 1, 16, 16, 1 };
	D3D11DDIARG_CREATERESOURCE args = {
		.pMipInfoList = &mip, .ResourceDimension = D3D10DDIRESOURCE_TEXTURE2D, .Format = format,
		.BindFlags = D3D10_DDI_BIND_SHADER_RESOURCE, .MiscFlags = misc, .MapFlags = map,
		.SampleDesc = { 1, 0 }, .MipLevels = 1, .ArraySize = 1, .pPrimaryDesc = primary,
	};

	held = made = errors = deallocated = 0;
	create_resource(hdevice, &args, hresource, runtime);
}

#define CHECK(ok)	do { if (!(ok)) return __LINE__; } while (0)

int test_entry(void)
{
	struct ruxnwddm_alloc_info info = { .magic = RUXNWDDM_UMD_MAGIC, .format = DXGI_FORMAT_NV12,
					    .width = 16, .height = 16 };
	D3DDDI_OPENALLOCATIONINFO opened = { .hAllocation = 1, .pPrivateDriverData = &info,
					     .PrivateDriverDataSize = sizeof(info) };
	D3D10DDIARG_OPENRESOURCE open = { .NumAllocations = 1, .pOpenAllocationInfo = &opened };
	DXGI_DDI_PRIMARY_DESC primary = { 0 };

	// Made, then destroyed.
	create(DXGI_FORMAT_B8G8R8A8_UNORM, D3D10_DDI_RESOURCE_MISC_SHARED, 0, NULL);
	CHECK(!errors && held == 1);
	destroy_resource(hdevice, hresource);
	CHECK(!held && deallocated == 1);

	// No kernel allocation: over a surface, and drawn into one beside it.
	no_allocation = TRUE;
	create(DXGI_FORMAT_B8G8R8A8_UNORM, D3D10_DDI_RESOURCE_MISC_SHARED, 0, NULL);
	CHECK(errors == 1 && made == 1 && !held);
	create(DXGI_FORMAT_R8G8B8A8_UNORM, 0, 0, &primary);
	CHECK(errors == 1 && made == 2 && !held);
	// Destroying what was not made changes nothing.
	destroy_resource(hdevice, hresource);
	CHECK(!held && !deallocated);
	no_allocation = FALSE;

	// P010 splits into R16_UNORM and R16G16_UNORM, then cleans up on failure.
	create(DXGI_FORMAT_P010, 0, 0, NULL);
	CHECK(!errors && made == 2 && held == 2 &&
	      made_formats[0] == DXGI_FORMAT_R16_UNORM && made_formats[1] == DXGI_FORMAT_R16G16_UNORM);
	destroy_resource(hdevice, hresource);
	CHECK(!held);

	// No texture to show it through.
	fail_at = 2;
	create(DXGI_FORMAT_R8G8B8A8_UNORM, 0, 0, &primary);
	CHECK(errors == 1 && made == 2 && !held);
	// No second plane, with a CPU copy.
	create(DXGI_FORMAT_NV12, 0, D3D10_DDI_CPU_ACCESS_WRITE, NULL);
	CHECK(errors == 1 && made == 2 && !held && !resource.cpu);
	create(DXGI_FORMAT_P010, 0, D3D10_DDI_CPU_ACCESS_WRITE, NULL);
	CHECK(errors == 1 && made == 2 && !held && !resource.cpu);
	fail_at = 0;

	// Both planes made, then found lost.
	lost = TRUE;
	create(DXGI_FORMAT_NV12, 0, D3D10_DDI_CPU_ACCESS_WRITE, NULL);
	CHECK(errors == 1 && made == 2 && !held && !resource.cpu);
	create(DXGI_FORMAT_P010, 0, D3D10_DDI_CPU_ACCESS_WRITE, NULL);
	CHECK(errors == 1 && made == 2 && !held && !resource.cpu);
	held = made = errors = 0;
	open_resource(hdevice, &open, hresource, runtime);
	CHECK(errors == 1 && made == 2 && !held);
	info.format = DXGI_FORMAT_P010;
	held = made = errors = 0;
	open_resource(hdevice, &open, hresource, runtime);
	CHECK(errors == 1 && made == 2 && !held);
	return 0;
}
