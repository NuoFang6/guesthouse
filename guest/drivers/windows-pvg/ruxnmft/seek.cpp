// SPDX-License-Identifier: MIT
// mac/vdec/tests/hidden.av1, split the way a demuxer can deliver it.
#include <windows.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mferror.h>
#include <wrl/client.h>
#include <stdio.h>

using Microsoft::WRL::ComPtr;

static HRESULT send_sample(IMFTransform *mft, const BYTE *data, DWORD size, LONGLONG time, bool gap = false)
{
	ComPtr<IMFSample> sample;
	ComPtr<IMFMediaBuffer> buffer;
	BYTE *dst = nullptr;
	HRESULT hr = MFCreateSample(&sample);
	if (SUCCEEDED(hr)) hr = MFCreateMemoryBuffer(size, &buffer);
	if (SUCCEEDED(hr)) hr = buffer->Lock(&dst, nullptr, nullptr);
	if (FAILED(hr)) return hr;
	memcpy(dst, data, size);
	hr = buffer->Unlock();
	if (SUCCEEDED(hr)) hr = buffer->SetCurrentLength(size);
	if (SUCCEEDED(hr)) hr = sample->AddBuffer(buffer.Get());
	if (SUCCEEDED(hr) && time >= 0) hr = sample->SetSampleTime(time);
	if (SUCCEEDED(hr)) hr = sample->SetSampleDuration(7);
	if (SUCCEEDED(hr) && gap) hr = sample->SetUINT32(MFSampleExtension_Discontinuity, TRUE);
	if (SUCCEEDED(hr)) hr = mft->ProcessInput(0, sample.Get(), 0);
	return hr;
}

static HRESULT picture(IMFTransform *mft, LONGLONG time, bool gap, UINT square = 12)
{
	ComPtr<IMFSample> sample;
	ComPtr<IMFMediaBuffer> buffer;
	const DWORD size = 128 * 96 * 3 / 2;
	HRESULT hr = MFCreateSample(&sample);
	if (SUCCEEDED(hr)) hr = MFCreateMemoryBuffer(size, &buffer);
	if (SUCCEEDED(hr)) hr = sample->AddBuffer(buffer.Get());
	MFT_OUTPUT_DATA_BUFFER output = {};
	output.pSample = sample.Get();
	DWORD status = 0, len = 0;
	LONGLONG pts = 0, dur = 0;
	if (SUCCEEDED(hr)) hr = mft->ProcessOutput(0, 1, &output, &status);
	if (SUCCEEDED(hr)) hr = sample->GetSampleTime(&pts);
	if (SUCCEEDED(hr)) hr = sample->GetSampleDuration(&dur);
	BYTE *src = nullptr;
	if (SUCCEEDED(hr)) hr = buffer->Lock(&src, nullptr, &len);
	if (FAILED(hr)) return hr;
	UINT x = 0;
	if (len == size) while (x < 128 && src[48 * 128 + x] <= 180) ++x;
	buffer->Unlock();
	if (x != square || pts != time || dur != 7 ||
	    MFGetAttributeUINT32(sample.Get(), MFSampleExtension_Discontinuity, FALSE) != gap) return E_FAIL;
	return mft->ProcessOutput(0, 1, &output, &status) == MF_E_TRANSFORM_NEED_MORE_INPUT ? S_OK : E_FAIL;
}

static HRESULT seek(IClassFactory *factory, const BYTE *clip, bool record)
{
	ComPtr<IMFTransform> mft;
	ComPtr<IMFMediaType> in, out;
	BYTE av1c[16] = {0x81, 19, 12, 0};
	memcpy(av1c + 4, clip, 12);
	HRESULT hr = factory->CreateInstance(nullptr, IID_PPV_ARGS(&mft));
	if (SUCCEEDED(hr)) hr = MFCreateMediaType(&in);
	if (SUCCEEDED(hr)) hr = in->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
	if (SUCCEEDED(hr)) hr = in->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_AV1);
	if (SUCCEEDED(hr)) hr = MFSetAttributeSize(in.Get(), MF_MT_FRAME_SIZE, 128, 96);
	if (SUCCEEDED(hr) && record) hr = in->SetBlob(MF_MT_MPEG_SEQUENCE_HEADER, av1c, sizeof(av1c));
	if (SUCCEEDED(hr)) hr = mft->SetInputType(0, in.Get(), 0);
	if (SUCCEEDED(hr)) hr = mft->GetOutputAvailableType(0, 0, &out);
	if (SUCCEEDED(hr)) hr = mft->SetOutputType(0, out.Get(), 0);
	for (int i = 0; i < 3 && SUCCEEDED(hr); ++i) {
		if (i == 1) hr = mft->ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
		if (SUCCEEDED(hr) && !record) hr = send_sample(mft.Get(), clip, 12, -1);
		if (SUCCEEDED(hr)) hr = send_sample(mft.Get(), clip + 12, 45, 10 * i, i == 2);
		if (SUCCEEDED(hr)) hr = picture(mft.Get(), 10 * i, i == 2);
		printf("%s %s hr=0x%08lx\n", record ? "av1C" : "sequence sample",
		       i == 0 ? "start" : i == 1 ? "flush" : "discontinuity", (unsigned long)hr);
	}
	// Two untimed hidden frames. Refusing an untimed key of another size must keep their slots.
	if (SUCCEEDED(hr)) hr = send_sample(mft.Get(), clip + 69, 23, -1);
	if (SUCCEEDED(hr)) hr = send_sample(mft.Get(), clip + 104, 22, -1);
	ComPtr<IMFMediaType> vp9;
	if (SUCCEEDED(hr)) hr = MFCreateMediaType(&vp9);
	if (SUCCEEDED(hr)) hr = vp9->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
	if (SUCCEEDED(hr)) hr = vp9->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_VP90);
	if (SUCCEEDED(hr)) hr = mft->SetInputType(0, vp9.Get(), MFT_SET_TYPE_TEST_ONLY);
	if (SUCCEEDED(hr) && send_sample(mft.Get(), clip + 223, 42, -1, true) != MF_E_NO_SAMPLE_TIMESTAMP)
		hr = E_FAIL;
	if (SUCCEEDED(hr)) hr = send_sample(mft.Get(), clip + 138, 20, 30);
	if (SUCCEEDED(hr)) hr = picture(mft.Get(), 30, false, 16);
	printf("untimed hidden frames hr=0x%08lx\n", (unsigned long)hr);
	return hr;
}

int seek_av1(IClassFactory *factory, const BYTE *clip, DWORD size)
{
	if (!clip || size != 265) return 1;
	HRESULT record = seek(factory, clip, true);
	HRESULT separate = seek(factory, clip, false);
	return FAILED(record) || FAILED(separate);
}
