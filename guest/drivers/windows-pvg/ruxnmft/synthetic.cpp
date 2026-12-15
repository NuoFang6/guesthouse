// SPDX-License-Identifier: MIT
// Usage: vtprobe.exe --synthetic in an offline kit clone with the Guesthouse USB test sources.
// Never open a default input. Inspect the generated tone and colour bars in memory only.
#include <windows.h>
#include <mmsystem.h>
#include <mmddk.h>
#include <cfgmgr32.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mfreadwrite.h>
#include <math.h>
#include <stdio.h>

static bool playback()
{
	WAVEFORMATEX fmt = { WAVE_FORMAT_PCM, 1, 48000, 96000, 2, 16, 0 };
	short tone[12000];
	for (int i = 0; i < 12000; i++) tone[i] = (short)(512 * sin(i * 6.283185307 / 96));
	HANDLE done = CreateEventW(NULL, FALSE, FALSE, NULL);
	HWAVEOUT out = NULL;
	if (!done) return false;
	if (waveOutOpen(&out, WAVE_MAPPER, &fmt, (DWORD_PTR)done, 0, CALLBACK_EVENT)) { CloseHandle(done); return false; }
	WAVEHDR hdr = {};
	hdr.lpData = (LPSTR)tone;
	hdr.dwBufferLength = sizeof(tone);
	ResetEvent(done);
	bool ok = !waveOutPrepareHeader(out, &hdr, sizeof(hdr)) && !waveOutWrite(out, &hdr, sizeof(hdr)) &&
		  WaitForSingleObject(done, 2000) == WAIT_OBJECT_0 && (hdr.dwFlags & WHDR_DONE);
	waveOutReset(out);
	waveOutUnprepareHeader(out, &hdr, sizeof(hdr));
	waveOutClose(out);
	CloseHandle(done);
	return ok;
}

// A localized or truncated display name is not an identity. Some drivers
// expose the USB interface directly, others expose an MMDevice endpoint.
static bool guesthouse_input(UINT index)
{
	HWAVEIN id = (HWAVEIN)(UINT_PTR)index;
	WCHAR link[1024] = {};
	if (!waveInMessage(id, DRV_QUERYDEVICEINTERFACE, (DWORD_PTR)link, sizeof(link))) {
		CharLowerBuffW(link, lstrlenW(link));
		if (wcsstr(link, L"vid_46f4&pid_474d")) return true;
	}
	WCHAR node[1024] = L"SWD\\MMDEVAPI\\";
	int n = lstrlenW(node);
	if (waveInMessage(id, DRV_QUERYFUNCTIONINSTANCEID, (DWORD_PTR)(node + n),
			  sizeof(node) - n * sizeof(WCHAR))) return false;
	DEVINST dev;
	if (CM_Locate_DevNodeW(&dev, node, CM_LOCATE_DEVNODE_NORMAL) != CR_SUCCESS) return false;
	for (unsigned depth = 0; depth < 8; depth++) {
		if (CM_Get_Device_IDW(dev, node, 1024, 0) != CR_SUCCESS) break;
		CharLowerBuffW(node, lstrlenW(node));
		if (wcsstr(node, L"usb\\vid_46f4&pid_474d")) return true;
		if (CM_Get_Parent(&dev, dev, 0) != CR_SUCCESS) break;
	}
	return false;
}

static bool microphone()
{
	WAVEFORMATEX fmt = { WAVE_FORMAT_PCM, 1, 48000, 96000, 2, 16, 0 };
	for (UINT i = 0; i < waveInGetNumDevs(); ++i) {
		if (!guesthouse_input(i)) continue;
		printf("Guesthouse USB microphone 46f4:474d matched\n");
		short pcm[24000] = {};
		HANDLE done = CreateEventW(NULL, FALSE, FALSE, NULL);
		HWAVEIN in = NULL;
		if (!done) return false;
		if (waveInOpen(&in, i, &fmt, (DWORD_PTR)done, 0, CALLBACK_EVENT)) { CloseHandle(done); return false; }
		WAVEHDR hdr = {};
		hdr.lpData = (LPSTR)pcm;
		hdr.dwBufferLength = sizeof(pcm);
		ResetEvent(done);
		bool ok = !waveInPrepareHeader(in, &hdr, sizeof(hdr)) && !waveInAddBuffer(in, &hdr, sizeof(hdr))
			  && !waveInStart(in) && WaitForSingleObject(done, 2000) == WAIT_OBJECT_0;
		waveInReset(in);
		waveInUnprepareHeader(in, &hdr, sizeof(hdr));
		waveInClose(in);
		CloseHandle(done);
		// 1 kHz at 48 kHz, allowing for silence inserted by the USB FIFO.
		int periods = 0, previous = -100;
		for (int j = 1; j < 24000; j++) {
			if (pcm[j-1] < 0 && pcm[j] >= 0) {
				if (abs(j - previous - 48) <= 1) periods++;
				previous = j;
			}
		}
		printf("microphone bytes=%lu 1kHz periods=%d\n", hdr.dwBytesRecorded, periods);
		return ok && hdr.dwBytesRecorded == sizeof(pcm) && periods > 200;
	}
	return false;
}

static bool camera()
{
	IMFAttributes *attr = NULL;
	if (FAILED(MFCreateAttributes(&attr, 1))) return false;
	attr->SetGUID(MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID);
	IMFActivate **sources = NULL;
	UINT32 count = 0;
	MFEnumDeviceSources(attr, &sources, &count);
	attr->Release();
	bool ok = false;
	for (UINT i = 0; i < count; ++i) {
		WCHAR link[1024] = {};
		sources[i]->GetString(MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, link, 1024, NULL);
		CharLowerBuffW(link, lstrlenW(link));
		if (wcsstr(link, L"vid_46f4&pid_4743")) {
			IMFMediaSource *device = NULL;
			IMFSourceReader *reader = NULL;
			HRESULT hr = sources[i]->ActivateObject(IID_PPV_ARGS(&device));
			if (SUCCEEDED(hr)) hr = MFCreateSourceReaderFromMediaSource(device, NULL, &reader);
			IMFMediaType *type = NULL;
			if (SUCCEEDED(hr)) hr = reader->GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM, &type);
			GUID format = {};
			if (SUCCEEDED(hr)) hr = type->GetGUID(MF_MT_SUBTYPE, &format);
			if (SUCCEEDED(hr) && !IsEqualGUID(format, MFVideoFormat_YUY2)) hr = E_FAIL;
			if (type) type->Release();
			for (int j = 0; j < 5 && SUCCEEDED(hr) && !ok; j++) {
				IMFSample *sample = NULL;
				DWORD flags = 0;
				hr = reader->ReadSample(MF_SOURCE_READER_FIRST_VIDEO_STREAM, 0, NULL, &flags, NULL, &sample);
				if (!sample) continue;
				IMFMediaBuffer *buf = NULL;
				hr = sample->ConvertToContiguousBuffer(&buf);
				if (SUCCEEDED(hr)) {
					BYTE *data;
					DWORD n;
					if (SUCCEEDED(buf->Lock(&data, NULL, &n))) {
						UINT w = n == 640*480*2 ? 640 : n == 160*120*2 ? 160 : 0;
						unsigned matches = 0;
						if (w) for (DWORD k = 0; k < n; k += 4) {
							BYTE y = (k/2)%w < w/2 ? 64 : 192;
							if (data[k] == y && data[k+1] == 128 &&
							    data[k+2] == y && data[k+3] == 128) matches++;
						}
						printf("camera bytes=%lu matching pairs=%u\n", n, matches);
						ok = w && matches == n/4;
						buf->Unlock();
					}
					buf->Release();
				}
				sample->Release();
			}
			printf("camera hr=0x%08lx\n", (unsigned long)hr);
			if (reader) reader->Release();
			if (device) { device->Shutdown(); device->Release(); }
			sources[i]->ShutdownObject();
		}
		sources[i]->Release();
	}
	CoTaskMemFree(sources);
	return ok;
}

int synthetic()
{
	bool sound = playback();
	printf("waveOut 500Hz completed=%d\n", sound);
	bool mic = microphone();
	printf("Guesthouse USB microphone=%d\n", mic);
	fflush(stdout);
	bool video = camera();
	printf("Guesthouse USB camera=%d\n", video);
	return !(sound && mic && video);
}
