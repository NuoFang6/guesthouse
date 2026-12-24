// SPDX-License-Identifier: MIT
#include <windows.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mfreadwrite.h>
#include <mferror.h>
#include <wrl/client.h>
#include <stdio.h>

using Microsoft::WRL::ComPtr;
extern const CLSID CLSID_RuxnVdecMft;

// Count activations so a reader that went straight to another decoder cannot pass the test.
class Factory final : public IClassFactory {
	LONG refs = 1;
public:
	LONG tried = 0;
	HRESULT STDMETHODCALLTYPE QueryInterface(REFIID iid, void **p) override
	{
		if (!p) return E_POINTER;
		*p = nullptr;
		if (iid != IID_IUnknown && iid != IID_IClassFactory) return E_NOINTERFACE;
		*p = static_cast<IClassFactory *>(this);
		AddRef();
		return S_OK;
	}
	ULONG STDMETHODCALLTYPE AddRef() override { return InterlockedIncrement(&refs); }
	ULONG STDMETHODCALLTYPE Release() override
	{
		ULONG n = InterlockedDecrement(&refs);
		if (!n) delete this;
		return n;
	}
	HRESULT STDMETHODCALLTYPE CreateInstance(IUnknown *outer, REFIID iid, void **p) override
	{
		HRESULT hr = CoCreateInstance(CLSID_RuxnVdecMft, outer, CLSCTX_INPROC_SERVER, iid, p);
		if (SUCCEEDED(hr)) InterlockedIncrement(&tried);
		return hr;
	}
	HRESULT STDMETHODCALLTYPE LockServer(BOOL) override { return S_OK; }
};

static HRESULT read_picture(const WCHAR *file)
{
	const DWORD stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM;
	ComPtr<IMFSourceReader> reader;
	ComPtr<IMFMediaType> native, out;
	ComPtr<IMFTransform> test;
	GUID sub = {};
	HRESULT hr = MFCreateSourceReaderFromURL(file, nullptr, &reader);
	if (SUCCEEDED(hr)) hr = reader->GetNativeMediaType(stream, 0, &native);
	if (SUCCEEDED(hr)) hr = native->GetGUID(MF_MT_SUBTYPE, &sub);
	if (FAILED(hr)) return hr;
	if (sub != MFVideoFormat_VP90 && sub != MFVideoFormat_AV1) return MF_E_INVALIDMEDIATYPE;
	hr = CoCreateInstance(CLSID_RuxnVdecMft, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&test));
	if (FAILED(hr)) return hr;
	if (test->SetInputType(0, native.Get(), MFT_SET_TYPE_TEST_ONLY) != MF_E_INVALIDMEDIATYPE ||
	    test->SetInputType(0, native.Get(), 0) != MF_E_INVALIDMEDIATYPE) return E_FAIL;
	hr = MFCreateMediaType(&out);
	if (SUCCEEDED(hr)) hr = out->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
	if (SUCCEEDED(hr)) hr = out->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_NV12);
	if (SUCCEEDED(hr)) hr = reader->SetCurrentMediaType(stream, nullptr, out.Get());
	for (int i = 0; i < 32 && SUCCEEDED(hr); ++i) {
		ComPtr<IMFSample> sample;
		DWORD flags = 0, len = 0;
		hr = reader->ReadSample(stream, 0, nullptr, &flags, nullptr, &sample);
		if (SUCCEEDED(hr) && sample && SUCCEEDED(sample->GetTotalLength(&len)) && len) return S_OK;
		if (flags & (MF_SOURCE_READERF_ERROR | MF_SOURCE_READERF_ENDOFSTREAM)) break;
	}
	return FAILED(hr) ? hr : E_FAIL;
}

int fallback(const char *path)
{
	WCHAR file[MAX_PATH];
	if (!MultiByteToWideChar(CP_ACP, 0, path, -1, file, MAX_PATH)) return 1;
	// Keep the exclusive port busy on a Mac that has both codecs.
	ComPtr<IMFTransform> player;
	ComPtr<IMFMediaType> type;
	HRESULT hr = CoCreateInstance(CLSID_RuxnVdecMft, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&player));
	if (SUCCEEDED(hr)) hr = MFCreateMediaType(&type);
	if (SUCCEEDED(hr)) hr = type->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
	if (SUCCEEDED(hr)) hr = type->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_H264);
	if (FAILED(hr)) return 1;
	player->SetInputType(0, type.Get(), 0);
	Factory *factory = new Factory;
	MFT_REGISTER_TYPE_INFO in[] = {{MFMediaType_Video, MFVideoFormat_VP90}, {MFMediaType_Video, MFVideoFormat_AV1}};
	MFT_REGISTER_TYPE_INFO out = {MFMediaType_Video, MFVideoFormat_NV12};
	hr = MFTRegisterLocal(factory, MFT_CATEGORY_VIDEO_DECODER, L"Guesthouse fallback test",
			      MFT_ENUM_FLAG_SYNCMFT, ARRAYSIZE(in), in, 1, &out);
	if (SUCCEEDED(hr)) {
		hr = read_picture(file);
		MFTUnregisterLocal(factory);
	}
	LONG tried = InterlockedCompareExchange(&factory->tried, 0, 0);
	factory->Release();
	printf("fallback Guesthouse activations=%ld read=0x%08lx\n", tried, (unsigned long)hr);
	return !tried || FAILED(hr);
}
