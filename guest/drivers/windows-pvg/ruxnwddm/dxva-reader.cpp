// SPDX-License-Identifier: MIT
// Observe the decoder the source reader chose and the texture it returned.
// Pair this with the driver's DXVA log. A texture alone can be an upload.
#define NOMINMAX
#include <windows.h>
#include <d3d11_4.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mfreadwrite.h>
#include <mftransform.h>
#include <wrl/client.h>
#include <cstdio>

using Microsoft::WRL::ComPtr;

#define CHECK(call) do { HRESULT hr_ = (call); if (FAILED(hr_)) { \
	printf("%s failed %08lx\n", #call, hr_); return hr_; } } while (0)

static HRESULT run(const wchar_t *path, bool manager, bool p010)
{
	ComPtr<IMFAttributes> attrs;
	ComPtr<ID3D11Device> device;
	ComPtr<IMFDXGIDeviceManager> dxgi;
	CHECK(MFCreateAttributes(&attrs, 3));
	if (manager) {
		UINT token;
		CHECK(D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr,
					D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
					nullptr, 0, D3D11_SDK_VERSION, &device, nullptr, nullptr));
		ComPtr<ID3D11Multithread> mt;
		CHECK(device.As(&mt));
		mt->SetMultithreadProtected(TRUE);
		CHECK(MFCreateDXGIDeviceManager(&token, &dxgi));
		CHECK(dxgi->ResetDevice(device.Get(), token));
		CHECK(attrs->SetUnknown(MF_SOURCE_READER_D3D_MANAGER, dxgi.Get()));
		CHECK(attrs->SetUINT32(MF_SOURCE_READER_DISABLE_DXVA, FALSE));
		CHECK(attrs->SetUINT32(MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, TRUE));
	}
	ComPtr<IMFSourceReader> reader;
	ComPtr<IMFMediaType> out;
	CHECK(MFCreateSourceReaderFromURL(path, attrs.Get(), &reader));
	const DWORD stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM;
	CHECK(reader->SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS, FALSE));
	CHECK(reader->SetStreamSelection(stream, TRUE));
	CHECK(MFCreateMediaType(&out));
	CHECK(out->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video));
	CHECK(out->SetGUID(MF_MT_SUBTYPE, p010 ? MFVideoFormat_P010 : MFVideoFormat_NV12));
	CHECK(reader->SetCurrentMediaType(stream, nullptr, out.Get()));
	ComPtr<IMFSourceReaderEx> ex;
	CHECK(reader.As(&ex));
	printf("manager=%d", manager);
	for (DWORD i = 0; i < 8; ++i) {
		GUID cat;
		ComPtr<IMFTransform> transform;
		if (FAILED(ex->GetTransformForStream(stream, i, &cat, &transform))) break;
		HMODULE module = nullptr;
		WCHAR file[MAX_PATH] = L"?";
		const auto vtable = *reinterpret_cast<const void *const *>(transform.Get());
		if (GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
				       static_cast<LPCWSTR>(vtable), &module))
			GetModuleFileNameW(module, file, ARRAYSIZE(file));
		const WCHAR *slash = wcsrchr(file, L'\\');
		printf(" transform%lu=%ls", i, slash ? slash + 1 : file);
	}
	UINT pictures = 0, textures = 0, decoder = 0;
	for (unsigned i = 0; i < 64 && pictures < 16; ++i) {
		ComPtr<IMFSample> sample;
		DWORD flags;
		CHECK(reader->ReadSample(stream, 0, nullptr, &flags, nullptr, &sample));
		if (flags & MF_SOURCE_READERF_ERROR) return E_FAIL;
		if (sample) {
			pictures++;
			ComPtr<IMFMediaBuffer> buf;
			ComPtr<IMFDXGIBuffer> gpu;
			CHECK(sample->GetBufferByIndex(0, &buf));
			if (SUCCEEDED(buf.As(&gpu))) {
				ComPtr<ID3D11Texture2D> texture;
				CHECK(gpu->GetResource(IID_PPV_ARGS(&texture)));
				D3D11_TEXTURE2D_DESC desc;
				texture->GetDesc(&desc);
				if (!textures++) printf(" format=%u bind=%x array=%u", desc.Format, desc.BindFlags, desc.ArraySize);
				decoder += !!(desc.BindFlags & D3D11_BIND_DECODER);
			}
		}
		if (flags & MF_SOURCE_READERF_ENDOFSTREAM) break;
	}
	printf(" pictures=%u dxgi=%u decoder_bind=%u\n", pictures, textures, decoder);
	return pictures ? S_OK : E_FAIL;
}

int wmain(int argc, wchar_t **argv)
{
	bool manager = true, p010 = false;
	if (argc < 2) return 2;
	for (int i = 2; i < argc; ++i) {
		if (!wcscmp(argv[i], L"--no-manager")) manager = false;
		else if (!wcscmp(argv[i], L"--p010")) p010 = true;
		else return 2;
	}
	if (FAILED(CoInitializeEx(nullptr, COINIT_MULTITHREADED)) || FAILED(MFStartup(MF_VERSION))) return 1;
	HRESULT result = run(argv[1], manager, p010);
	MFShutdown();
	CoUninitialize();
	return FAILED(result);
}
