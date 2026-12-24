// SPDX-License-Identifier: MIT
//
// vtprobe: decodes H.264, HEVC, VP9 and AV1 streams through ruxnmft.dll (IMFTransform
// backed by Mac VideoToolbox hardware decoding over com.ruxn.guesthouse.vdec),
// checks NV12 pixels, then converts NV12 -> BGRA8 on the GPU via Track 7a's
// ID3D11VideoProcessor::VideoProcessorBlt and checks final RGB quadrant accuracy.
//
//   vtprobe.exe [H264_FILE HEVC_FILE]           one picture each, as above
//   vtprobe.exe --cadence [N]                   N numbered 1080p frames without decoder input (default 60)
//   vtprobe.exe --registered [CODEC]            check registration, report current support separately
//   vtprobe.exe --seek-av1 hidden.av1           start, seek and resume with the sequence header outside the key sample
//   vtprobe.exe --fallback FILE                 check that the source reader can use another VP9 or AV1 decoder
//   vtprobe.exe --play STREAM CODEC W H [N]     registered COM, draw presentation frames 0..N-1 in a numbered GDI window
//   vtprobe.exe --order STREAM CODEC W H        a stream of many access units (STREAM.idx: offset, size and
//                                                presentation time in 1/60 s per line, as tools/mac-cost/vdec-bench
//                                                writes them) fed one at a time with times and durations, output
//                                                taken after each, drained at the end: every frame once, in
//                                                presentation order, with its duration
//   vtprobe.exe --restart STREAM CODEC W H KEY  pause before input 15 for a helper restart,
//                                                expect one discontinuity at presentation index KEY
//   vtprobe.exe --sets STREAM h264|hevc W H BYTES   as --order with this prefix only in the media type
//   vtprobe.exe --resize STREAM CODEC W H NEW_W NEW_H   as --order, expect one size change

#include <windows.h>
#include <dwmapi.h>
#include <stdint.h>
#include <initializer_list>
#include <condition_variable>
#include <mutex>
#include <thread>
#include <vector>
#include <initguid.h>
#include <d3d11.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mftransform.h>
#include <mferror.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#if defined(__aarch64__)
#include <arm_neon.h>
#endif

DEFINE_GUID(CLSID_RuxnVdecMft, 0x9d7a2f10, 0x6b22, 0x4c11, 0x88, 0x10, 0x52, 0x55, 0x58, 0x4e, 0x56, 0x01);

typedef HRESULT (WINAPI *PFN_DLL_GET_CLASS_OBJECT)(REFCLSID, REFIID, void **);

struct Codec { const char *name; const GUID *sub; };
static const Codec codecs[] = {
	{"h264", &MFVideoFormat_H264}, {"hevc", &MFVideoFormat_HEVC},
	{"vp9", &MFVideoFormat_VP90}, {"av1", &MFVideoFormat_AV1}
};

static int near_u8(unsigned got, unsigned want, int tol)
{
	int d = (int)got - (int)want;
	return d >= -tol && d <= tol;
}

static BYTE *read_file(const char *path, DWORD *out_len)
{
	HANDLE f = CreateFileA(path, GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, 0, NULL);
	if (f == INVALID_HANDLE_VALUE) return NULL;
	DWORD sz = GetFileSize(f, NULL), got = 0;
	BYTE *buf = (BYTE *)malloc(sz);
	if (buf && !ReadFile(f, buf, sz, &got, NULL)) got = 0;
	CloseHandle(f);
	*out_len = got;
	return buf;
}

static int verify_nv12_via_gpu_vp(const BYTE *nv12, UINT w, UINT h)
{
	ID3D11Device *dev = NULL; ID3D11DeviceContext *ctx = NULL;
	ID3D11VideoDevice *video = NULL; ID3D11VideoContext *vctx = NULL;
	ID3D11VideoProcessorEnumerator *vpenum = NULL; ID3D11VideoProcessor *vp = NULL;
	ID3D11Texture2D *tex_nv12 = NULL, *tex_bgra = NULL, *tex_stg = NULL;
	ID3D11VideoProcessorInputView *iv = NULL; ID3D11VideoProcessorOutputView *ov = NULL;
	HRESULT hr = D3D11CreateDevice(NULL, D3D_DRIVER_TYPE_HARDWARE, NULL, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
				       NULL, 0, D3D11_SDK_VERSION, &dev, NULL, &ctx);
	if (FAILED(hr)) { printf("  D3D11CreateDevice failed: 0x%08lx\n", (unsigned long)hr); return 1; }
	dev->QueryInterface(__uuidof(ID3D11VideoDevice), (void **)&video);
	ctx->QueryInterface(__uuidof(ID3D11VideoContext), (void **)&vctx);
	if (!video || !vctx) { printf("  no ID3D11VideoDevice/Context\n"); return 1; }

	D3D11_VIDEO_PROCESSOR_CONTENT_DESC cd = {};
	cd.InputFrameFormat = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
	cd.InputWidth = w; cd.InputHeight = h;
	cd.OutputWidth = w; cd.OutputHeight = h;
	hr = video->CreateVideoProcessorEnumerator(&cd, &vpenum);
	if (FAILED(hr)) return 1;
	hr = video->CreateVideoProcessor(vpenum, 0, &vp);
	if (FAILED(hr)) return 1;

	D3D11_TEXTURE2D_DESC td = {};
	td.Width = w; td.Height = h; td.MipLevels = 1; td.ArraySize = 1;
	td.Format = DXGI_FORMAT_NV12; td.SampleDesc.Count = 1;
	td.Usage = D3D11_USAGE_DEFAULT;
	td.BindFlags = D3D11_BIND_DECODER | D3D11_BIND_SHADER_RESOURCE;
	D3D11_SUBRESOURCE_DATA init = { nv12, w, 0 };
	hr = dev->CreateTexture2D(&td, &init, &tex_nv12);
	if (FAILED(hr)) return 1;

	td.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
	td.BindFlags = D3D11_BIND_RENDER_TARGET;
	hr = dev->CreateTexture2D(&td, NULL, &tex_bgra);
	if (FAILED(hr)) return 1;

	td.Usage = D3D11_USAGE_STAGING; td.BindFlags = 0; td.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
	hr = dev->CreateTexture2D(&td, NULL, &tex_stg);
	if (FAILED(hr)) return 1;

	D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC ivd = {}; ivd.ViewDimension = D3D11_VPIV_DIMENSION_TEXTURE2D;
	hr = video->CreateVideoProcessorInputView(tex_nv12, vpenum, &ivd, &iv);
	if (FAILED(hr)) return 1;
	D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC ovd = {}; ovd.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2D;
	hr = video->CreateVideoProcessorOutputView(tex_bgra, vpenum, &ovd, &ov);
	if (FAILED(hr)) return 1;

	D3D11_VIDEO_PROCESSOR_COLOR_SPACE cs = {}; cs.YCbCr_Matrix = 1;
	vctx->VideoProcessorSetStreamColorSpace(vp, 0, &cs);
	D3D11_VIDEO_PROCESSOR_STREAM st = {}; st.Enable = TRUE; st.pInputSurface = iv;
	hr = vctx->VideoProcessorBlt(vp, ov, 0, 1, &st);
	if (FAILED(hr)) return 1;

	ctx->CopyResource(tex_stg, tex_bgra);
	D3D11_MAPPED_SUBRESOURCE mapped = {};
	hr = ctx->Map(tex_stg, 0, D3D11_MAP_READ, 0, &mapped);
	if (FAILED(hr)) return 1;

	const UINT pts[4][2] = { {w / 4, h / 4}, {3 * w / 4, h / 4}, {w / 4, 3 * h / 4}, {3 * w / 4, 3 * h / 4} };
	const unsigned char want[4][3] = { {255, 0, 0}, {0, 255, 0}, {0, 0, 255}, {255, 255, 255} };
	const char *names[4] = { "red", "green", "blue", "white" };
	int bad = 0;
	for (int i = 0; i < 4; i++) {
		const BYTE *px = (const BYTE *)mapped.pData + pts[i][1] * mapped.RowPitch + pts[i][0] * 4;
		int ok = near_u8(px[2], want[i][0], 16) && near_u8(px[1], want[i][1], 16) && near_u8(px[0], want[i][2], 16);
		printf("  %-5s (%3u,%3u): RGB=(%3u,%3u,%3u) want=(%3u,%3u,%3u) %s\n",
		       names[i], pts[i][0], pts[i][1], px[2], px[1], px[0],
		       want[i][0], want[i][1], want[i][2], ok ? "OK" : "FAIL");
		if (!ok) bad++;
	}
	ctx->Unmap(tex_stg, 0);
	ov->Release(); iv->Release(); tex_stg->Release(); tex_bgra->Release(); tex_nv12->Release();
	vp->Release(); vpenum->Release(); vctx->Release(); video->Release(); ctx->Release(); dev->Release();
	return bad ? 1 : 0;
}

static int run_codec(PFN_DLL_GET_CLASS_OBJECT get_co, const char *label, const GUID *subtype, const char *path)
{
	printf("=== %s (%s) ===\n", label, path);
	DWORD bs_len = 0;
	BYTE *bs = read_file(path, &bs_len);
	if (!bs || bs_len == 0) { printf("  failed to read %s\n", path); return 1; }

	IClassFactory *cf = NULL; IMFTransform *mft = NULL;
	HRESULT hr = get_co(CLSID_RuxnVdecMft, IID_IClassFactory, (void **)&cf);
	if (FAILED(hr) || !cf) { printf("  DllGetClassObject failed: 0x%08lx\n", (unsigned long)hr); free(bs); return 1; }
	hr = cf->CreateInstance(NULL, __uuidof(IMFTransform), (void **)&mft);
	cf->Release();
	if (FAILED(hr) || !mft) { printf("  CreateInstance failed: 0x%08lx\n", (unsigned long)hr); free(bs); return 1; }

	const UINT W = 128, H = 128;
	IMFMediaType *in_mt = NULL, *out_mt = NULL;
	MFCreateMediaType(&in_mt);
	in_mt->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
	in_mt->SetGUID(MF_MT_SUBTYPE, *subtype);
	MFSetAttributeSize(in_mt, MF_MT_FRAME_SIZE, W, H);
	hr = mft->SetInputType(0, in_mt, 0);
	in_mt->Release();
	if (FAILED(hr)) { printf("  SetInputType failed: 0x%08lx (check vioser & guesthouse-vdec)\n", (unsigned long)hr); mft->Release(); free(bs); return 1; }

	MFCreateMediaType(&out_mt);
	out_mt->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
	out_mt->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_NV12);
	MFSetAttributeSize(out_mt, MF_MT_FRAME_SIZE, W, H);
	hr = mft->SetOutputType(0, out_mt, 0);
	out_mt->Release();
	if (FAILED(hr)) { printf("  SetOutputType failed: 0x%08lx\n", (unsigned long)hr); mft->Release(); free(bs); return 1; }

	IMFSample *in_samp = NULL; IMFMediaBuffer *in_buf = NULL;
	MFCreateSample(&in_samp);
	MFCreateMemoryBuffer(bs_len, &in_buf);
	BYTE *p = NULL;
	in_buf->Lock(&p, NULL, NULL);
	memcpy(p, bs, bs_len);
	in_buf->Unlock();
	in_buf->SetCurrentLength(bs_len);
	in_samp->AddBuffer(in_buf);
	in_samp->SetSampleTime(0);
	in_buf->Release();
	free(bs);

	hr = mft->ProcessInput(0, in_samp, 0);
	in_samp->Release();
	if (FAILED(hr)) { printf("  ProcessInput failed: 0x%08lx\n", (unsigned long)hr); mft->Release(); return 1; }

	DWORD out_bytes = W * H + W * (H / 2);
	IMFSample *out_samp = NULL; IMFMediaBuffer *out_buf = NULL;
	MFCreateSample(&out_samp);
	MFCreateMemoryBuffer(out_bytes, &out_buf);
	out_samp->AddBuffer(out_buf);
	MFT_OUTPUT_DATA_BUFFER odb = {}; odb.pSample = out_samp;
	DWORD status = 0;
	hr = mft->ProcessOutput(0, 1, &odb, &status);
	if (hr == MF_E_TRANSFORM_NEED_MORE_INPUT) {
		// the decoder may hold a frame back for display order until the end of the stream
		mft->ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
		mft->ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
		hr = mft->ProcessOutput(0, 1, &odb, &status);
	}
	printf("  ProcessOutput: 0x%08lx\n", (unsigned long)hr);
	int rc = 1;
	if (SUCCEEDED(hr)) {
		BYTE *nv12 = NULL; DWORD nv_len = 0;
		out_buf->Lock(&nv12, NULL, &nv_len);
		printf("  Decoded NV12 bytes: %lu\n", (unsigned long)nv_len);
		rc = verify_nv12_via_gpu_vp(nv12, W, H);
		out_buf->Unlock();
	}
	out_buf->Release(); out_samp->Release(); mft->Release();
	printf("  %s: %s\n", label, rc == 0 ? "PASS" : "FAIL");
	return rc;
}

static BYTE clip(int v) { return v < 0 ? 0 : v > 255 ? 255 : (BYTE)v; }

#if defined(__aarch64__)
// Each chroma term applies to two adjacent pixels. Keep the scalar coefficients
// at full precision, rounding and clipping only after adding luma.
static inline uint8x8_t channel(int32x4_t lo, int32x4_t hi, int32x4_t chroma)
{
	lo = vaddq_s32(lo, vzip1q_s32(chroma, chroma));
	hi = vaddq_s32(hi, vzip2q_s32(chroma, chroma));
	return vqmovn_u16(vcombine_u16(vqrshrun_n_s32(lo, 8), vqrshrun_n_s32(hi, 8)));
}

static inline int16x8_t centered(const BYTE *src, int offset)
{
	return vsubq_s16(vreinterpretq_s16_u16(vmovl_u8(vld1_u8(src))), vdupq_n_s16(offset));
}

static void nv12_bgrx(const BYTE *nv, DWORD *pixels, UINT w, UINT h, UINT columns)
{
	const BYTE *uv = nv + w * h;
	for (UINT y = 0; y < h; y += 2, uv += w) {
		for (UINT x = 0; x < columns; x += 8) {
			int16x8_t pairs = centered(uv + x, 128);
			int16x4x2_t c = vuzp_s16(vget_low_s16(pairs), vget_high_s16(pairs));
			int32x4_t b = vmull_n_s16(c.val[0], 541);
			int32x4_t g = vmlal_n_s16(vmull_n_s16(c.val[0], -55), c.val[1], -136);
			int32x4_t r = vmull_n_s16(c.val[1], 459);
			for (UINT row = y; row < y + 2; ++row) {
				UINT i = row * w + x;
				int16x8_t l = centered(nv + i, 16);
				int32x4_t lo = vmull_n_s16(vget_low_s16(l), 298);
				int32x4_t hi = vmull_n_s16(vget_high_s16(l), 298);
				uint8x8x4_t out = {{ channel(lo, hi, b), channel(lo, hi, g),
						     channel(lo, hi, r), vdup_n_u8(0) }};
				vst4_u8((BYTE *)(pixels + i), out);
			}
		}
	}
}
#endif

struct Colour {
	UINT32 range = MFNominalRange_16_235, matrix = MFVideoTransferMatrix_BT709;
	void read(IMFMediaType *mt) {
		range = MFGetAttributeUINT32(mt, MF_MT_VIDEO_NOMINAL_RANGE, 0);
		matrix = MFGetAttributeUINT32(mt, MF_MT_YUV_MATRIX, 0);
		printf("  range=%u matrix=%u primaries=%u transfer=%u\n", range, matrix,
		       MFGetAttributeUINT32(mt, MF_MT_VIDEO_PRIMARIES, 0),
		       MFGetAttributeUINT32(mt, MF_MT_TRANSFER_FUNCTION, 0));
	}
};

static void convert_frame(const BYTE *nv, UINT w, UINT h, DWORD *pixels, UINT width, UINT height, Colour c)
{
	UINT first = 0;
	bool full = c.range == MFNominalRange_0_255;
	bool sd = c.matrix == MFVideoTransferMatrix_BT601;
	bool wide = c.matrix == MFVideoTransferMatrix_BT2020_10;
#if defined(__aarch64__)
	if (!full && !sd && !wide && w == width && h == height) {
		first = w & ~7u;
		nv12_bgrx(nv, pixels, w, h, first);
		if (first == w) return;
	}
#endif
	// Scaled windows, non-ARM64 builds and any remaining columns.
	struct Coefficients { int rv, gu, gv, bu; };
	static const Coefficients rgb[][2] = {
		{{459, 55, 136, 541}, {403, 48, 120, 475}}, // BT.709, limited and full
		{{409, 100, 208, 516}, {359, 88, 183, 454}}, // BT.601
		{{430, 48, 167, 548}, {377, 42, 146, 482}}, // BT.2020
	};
	const auto &k = rgb[sd ? 1 : wide ? 2 : 0][full];
	for (UINT y = 0; y < height; ++y) {
		UINT row = y * h / height;
		const BYTE *uv = nv + w * h + (row / 2) * w;
		for (UINT x = first; x < width; ++x) {
			UINT col = x * w / width;
			int l = (full ? 256 : 298) * (nv[row * w + col] - (full ? 0 : 16)) + 128;
			int u = uv[col & ~1u] - 128, v = uv[col | 1u] - 128;
			pixels[y * width + x] = (clip((l + k.rv * v) >> 8) << 16) |
				(clip((l - k.gu * u - k.gv * v) >> 8) << 8) | clip((l + k.bu * u) >> 8);
		}
	}
}

class PlaybackClock {
	LARGE_INTEGER freq, start;
public:
	void start_clock() {
		QueryPerformanceFrequency(&freq);
		QueryPerformanceCounter(&start);
	}
	double seconds() const {
		LARGE_INTEGER now;
		QueryPerformanceCounter(&now);
		return (double)(now.QuadPart - start.QuadPart) / freq.QuadPart;
	}
};

constexpr int MAX_AU = 32768;

// A GDI window works even if no default D3D video adapter is present. The marker
// belongs to the same bitmap as the frame. Count it independently on the Mac.
class Playback : public PlaybackClock {
	HWND window = NULL;
	HDC dc = NULL;
	DWORD *pixels = NULL;
	int width, height;
	HANDLE timer = NULL;
	bool synchronized = false;
	double min_spacing = 0;
	struct Stamp { double target, ready, drawn; };
	std::vector<Stamp> trace;
	double pts_origin = 0, first_gdi = 0, last_gdi = 0, min_gap = 0, max_gap = 0;

	static void pump_messages() {
		MSG msg;
		while (PeekMessage(&msg, NULL, 0, 0, PM_REMOVE)) {
			TranslateMessage(&msg);
			DispatchMessage(&msg);
		}
	}

	bool blit() {
		BITMAPINFO info = {};
		info.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
		info.bmiHeader.biWidth = width;
		info.bmiHeader.biHeight = -height;
		info.bmiHeader.biPlanes = 1;
		info.bmiHeader.biBitCount = 32;
		return SetDIBitsToDevice(dc, 0, 0, width, height, 0, 0, 0, height, pixels, &info, DIB_RGB_COLORS) == height
			&& GdiFlush();
	}

	void wait_until(double target) {
		// Sleep through most of the gap, then use QPC for the final fraction
		// of a millisecond. Keep the original PTS origin through a stall.
		const double spin = 0.0003;
		for (;;) {
			double left = target - seconds();
			if (left <= 0) return;
			if (timer && left > spin) {
				LARGE_INTEGER due;
				due.QuadPart = -1 - (LONGLONG)((left - spin) * 10000000);
				if (SetWaitableTimer(timer, &due, 0, NULL, NULL, FALSE) &&
				    WaitForSingleObject(timer, INFINITE) == WAIT_OBJECT_0) continue;
			}
			if (left >= 0.002) Sleep((DWORD)(left * 1000) - 1);
			else YieldProcessor();
		}
	}
public:
	int submitted = 0, by_deadline = 0;
	explicit Playback(const PlaybackClock &clock) : PlaybackClock(clock) {}
	bool open(UINT w, UINT h) {
		SetProcessDPIAware();
		width = GetSystemMetrics(SM_CXSCREEN); if (width > (int)w) width = (int)w;
		height = GetSystemMetrics(SM_CYSCREEN); if (height > (int)h) height = (int)h;
		if (width < 256 || height < 128) return false;
		window = CreateWindowExW(WS_EX_TOPMOST, L"STATIC", L"Guesthouse VideoToolbox", WS_POPUP | WS_VISIBLE,
					 0, 0, width, height, NULL, NULL, GetModuleHandle(NULL), NULL);
		if (!window) return false;
		UpdateWindow(window);
		dc = GetDC(window);
		pixels = (DWORD *)malloc((size_t)width * height * 4);
		timer = CreateWaitableTimerExW(NULL, NULL, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
					       TIMER_MODIFY_STATE | SYNCHRONIZE);
		if (!dc || !pixels) return false;
		const int hz = GetDeviceCaps(dc, VREFRESH);
		printf("desktop output %dx%d refresh_hz=%d\n", width, height, hz);
		char stats[2];
		if (GetEnvironmentVariableA("GUESTHOUSE_VDEC_STATS", stats, sizeof(stats)) == 1 && stats[0] == '1')
			trace.reserve(MAX_AU);
		// Prime the actual blit path while the decoder fills the ring. Drain
		// deferred window setup before the first timestamp, including on fast
		// desktops where subsequent presentation uses the PTS clock alone.
		SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
		memset(pixels, 0, (size_t)width * height * 4);
		bool composed = true;
		int warmup = hz > 60 ? (hz + 14) / 15 : 3;
		for (int i = 0; i < warmup && composed; ++i) {
			pump_messages();
			if (!blit()) return false;
			composed = SUCCEEDED(DwmFlush());
		}
		synchronized = composed && hz == 60;
		if (composed && hz >= 90) min_spacing = 0.75 / 60;
		return true;
	}
	void prepare(const BYTE *nv, UINT w, UINT h, unsigned id, Colour colour) {
		pump_messages();
		convert_frame(nv, w, h, pixels, width, height, colour);
		// Keep the original clip and low byte on top. A second signature
		// carries the high byte so long runs have unique desktop markers.
		for (int y = 0; y < 48; ++y) {
			unsigned stamp = y < 24 ? 0xa000 | (id & 0xfff) : 0x5a00 | (id >> 16);
			for (int x = 0; x < 256; ++x)
				pixels[y * width + x] = (stamp >> (x / 16)) & 1 ? 0xffffff : 0;
		}
	}
	bool show(LONGLONG pts, double deadline) {
		// Anchor PTS at the first prepared bitmap. The deadline clock still
		// includes decoder startup and conversion of that bitmap.
		double timestamp = pts / 10000000.0;
		double ready = seconds();
		if (!submitted) {
			if (synchronized && FAILED(DwmFlush())) synchronized = false;
			pts_origin = seconds() - timestamp;
		} else if (!synchronized || timestamp + pts_origin > seconds() + 0.024) {
			// Do not overwrite a late bitmap immediately with the next one.
			// Recover at most a quarter of a frame per tick on a fast screen.
			double target = pts_origin + timestamp;
			if (min_spacing && target < last_gdi + min_spacing) target = last_gdi + min_spacing;
			wait_until(target);
		}
		if (!blit()) return false;
		if (synchronized && FAILED(DwmFlush())) synchronized = false;
		double now = seconds();
		// A slow first blit must not shift every later PTS on a fast screen.
		if (trace.size() < trace.capacity()) trace.push_back({pts_origin + timestamp, ready, now});
		if (!submitted) {
			first_gdi = now;
			if (synchronized) pts_origin = now - timestamp;
		} else {
			double gap = now - last_gdi;
			if (submitted == 1 || gap < min_gap) min_gap = gap;
			if (gap > max_gap) max_gap = gap;
		}
		last_gdi = now;
		submitted++;
		if (now <= deadline) by_deadline++;
		return true;
	}
	void report(double elapsed) const {
		if (!submitted) return;
		double span = last_gdi - first_gdi;
		printf("  dwm_sync=%d first_gdi_seconds=%.6f seconds_from_first_gdi=%.6f gdi_span_seconds=%.6f gdi_intervals=%d",
		       synchronized, first_gdi, elapsed - first_gdi, span, submitted - 1);
		if (submitted > 1)
			printf(" gdi_interval_ms_min=%.3f gdi_interval_ms_avg=%.3f gdi_interval_ms_max=%.3f",
			       min_gap * 1000, span * 1000 / (submitted - 1), max_gap * 1000);
		printf("\n");
		// Emit after the last frame to keep log writes off the presentation path.
		for (size_t i = 0; i < trace.size(); ++i)
			printf("GDI %zu %.6f %.6f %.6f\n", i + 1, trace[i].target, trace[i].ready, trace[i].drawn);
	}
	~Playback() {
		if (timer) CloseHandle(timer);
		if (dc) ReleaseDC(window, dc);
		if (window) DestroyWindow(window);
		free(pixels);
	}
};

// Keep a small, bounded NV12 queue so B-frame bursts do not dictate the
// presentation cadence. The display thread owns its window and its GDI DC.
class Presenter {
	struct Frame {
		std::vector<BYTE> bytes;
		unsigned id;
		LONGLONG pts;
		Colour colour;
	};
	Frame ring[6];
	unsigned capacity = 6;
	std::mutex mutex;
	std::condition_variable changed;
	std::thread thread;
	unsigned head = 0, count = 0;
	bool done = false, failed = false;
public:
	PlaybackClock clock;
	int submitted = 0, by_deadline = 0;
	void start(UINT w, UINT h, double deadline) {
		// Limit the additional storage on large surfaces.
		if ((uint64_t)w * h > 1920u * 1080u) capacity = 2;
		clock.start_clock();
		thread = std::thread([this, w, h, deadline]() {
			Playback view(clock);
			bool ok = view.open(w, h);
			std::unique_lock<std::mutex> lock(mutex);
			while (ok) {
				changed.wait(lock, [&]{ return done || count >= (view.submitted ? 1u : capacity); });
				if (!count) break;
				Frame &f = ring[head];
				lock.unlock();
				view.prepare(f.bytes.data(), w, h, f.id, f.colour);
				ok = view.show(f.pts, deadline);
				lock.lock();
				head = (head + 1) % capacity;
				count--;
				changed.notify_one();
			}
			failed = !ok;
			submitted = view.submitted;
			by_deadline = view.by_deadline;
			changed.notify_one();
			lock.unlock();
			view.report(view.seconds());
			if (submitted) Sleep(100);
		});
	}
	bool push(const BYTE *data, size_t bytes, unsigned id, LONGLONG pts, Colour colour = {}) {
		std::unique_lock<std::mutex> lock(mutex);
		changed.wait(lock, [&]{ return failed || count < capacity; });
		if (failed) return false;
		// There is only one producer. Until count advances the consumer
		// cannot reach this slot, even if it drains every preceding frame.
		Frame &f = ring[(head + count) % capacity];
		lock.unlock();
		f.bytes.assign(data, data + bytes);
		f.id = id;
		f.pts = pts;
		f.colour = colour;
		lock.lock();
		if (failed) return false;
		count++;
		changed.notify_one();
		return true;
	}
	bool finish() {
		if (thread.joinable()) {
			{
				std::lock_guard<std::mutex> lock(mutex);
				done = true;
				changed.notify_one();
			}
			thread.join();
		}
		return !failed;
	}
	~Presenter() { finish(); }
};

static int cadence(int frames)
{
	std::vector<BYTE> nv(1920 * 1080 * 3 / 2, 128);
	Presenter screen;
	screen.start(1920, 1080, frames / 60.0);
	for (int k = 0; k < frames; ++k) {
		memset(nv.data(), 32 + (k % 60) * 3, 1920 * 1080);
		if (!screen.push(nv.data(), nv.size(), 0x300 + k + 1, k * 10000000LL / 60)) return 1;
	}
	return !screen.finish() || screen.submitted != frames;
}

static int run_order(PFN_DLL_GET_CLASS_OBJECT get_co, const char *path, const char *codec, UINT W, UINT H,
		     bool display, int limit = 0, UINT new_w = 0, UINT new_h = 0, UINT header = 0, int restart = -1)
{
	printf("=== order %s (%s %ux%u) ===\n", path, codec, W, H);
	const GUID *subtype = nullptr;
	for (const auto &c : codecs) if (!strcmp(codec, c.name)) subtype = c.sub;
	if (!subtype) { printf("  expected h264, hevc, vp9 or av1\n"); return 1; }
	bool temporal = subtype == &MFVideoFormat_VP90 || subtype == &MFVideoFormat_AV1;
	DWORD bs_len = 0;
	BYTE *bs = read_file(path, &bs_len);
	char idx_path[MAX_PATH];
	snprintf(idx_path, sizeof(idx_path), "%s.idx", path);
	FILE *idx = fopen(idx_path, "r");
	if (!bs || !idx) { printf("  cannot read %s or %s\n", path, idx_path); return 1; }
	static unsigned long off[MAX_AU], len[MAX_AU], pts[MAX_AU];
	static int seen[MAX_AU];
	int n = 0, needed = limit, pictures = 0;
	constexpr unsigned long hidden = ~0ul; // -1 in the index for a unit with no shown picture
	// B-frames in the requested interval can depend on a later presentation time.
	// Keep the reference input but do not count it towards the display deadline.
	bool indexed[MAX_AU] = {};
	DWORD largest = 0;
	while (n < MAX_AU && fscanf(idx, "%lu %lu %lu", &off[n], &len[n], &pts[n]) == 3) {
		if (off[n] > bs_len || !len[n] || len[n] > bs_len - off[n] ||
		    (pts[n] >= MAX_AU && !(temporal && pts[n] == hidden))) { printf("  bad index line %d\n", n); return 1; }
		if (len[n] > largest) largest = len[n];
		if (pts[n] == hidden) { n++; continue; }
		if (indexed[pts[n]]) { printf("  duplicate presentation index\n"); return 1; }
		indexed[pts[n]] = true;
		pictures++;
		if (limit && pts[n] < (unsigned)limit) needed--;
		n++;
		if (limit && !needed) break;
	}
	fclose(idx);
	if (needed) { printf("  incomplete presentation interval\n"); return 1; }

	if (!pictures || !W || !H || (display && ((W | H) & 1)) || W > 8192 || H > 8192) return 1;
	Presenter playback;
	IClassFactory *cf = NULL; IMFTransform *mft = NULL;
	HRESULT hr = get_co ? get_co(CLSID_RuxnVdecMft, IID_IClassFactory, (void **)&cf) :
		CoGetClassObject(CLSID_RuxnVdecMft, CLSCTX_INPROC_SERVER, NULL, IID_PPV_ARGS(&cf));
	if (FAILED(hr) || !cf) { printf("  DllGetClassObject failed: 0x%08lx\n", (unsigned long)hr); return 1; }
	hr = cf->CreateInstance(NULL, __uuidof(IMFTransform), (void **)&mft);
	cf->Release();
	if (FAILED(hr) || !mft) { printf("  CreateInstance failed: 0x%08lx\n", (unsigned long)hr); return 1; }
	Colour colour;
	for (int i = 0; i < 2; i++) {
		IMFMediaType *mt = NULL;
		if (i && temporal) {
			hr = mft->GetOutputAvailableType(0, 0, &mt);
			if (FAILED(hr)) { mft->Release(); free(bs); return 1; }
			colour.read(mt);
		} else MFCreateMediaType(&mt);
		mt->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
		mt->SetGUID(MF_MT_SUBTYPE, i ? MFVideoFormat_NV12 : *subtype);
		if (!i && header) {
			if (header >= len[0] || FAILED(mt->SetBlob(MF_MT_MPEG_SEQUENCE_HEADER, bs + off[0], header))) {
				mt->Release(); mft->Release(); free(bs); return 1;
			}
			off[0] += header;
			len[0] -= header;
		}
		if (!i && new_w) mt->SetUINT32(MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709);
		MFSetAttributeSize(mt, MF_MT_FRAME_SIZE, W, H);
		hr = i ? mft->SetOutputType(0, mt, 0) : mft->SetInputType(0, mt, 0);
		mt->Release();
		if (FAILED(hr)) { printf("  Set%sType failed: 0x%08lx\n", i ? "Output" : "Input", (unsigned long)hr); mft->Release(); return 1; }
	}
	const LONGLONG step = 10000000LL / 60;
	DWORD out_bytes = ((W + 1) & ~1u) * (H + (H + 1) / 2);
	bool resized = false;
	int last_change = -1;
	IMFSample *in_samp = NULL, *out_samp = NULL;
	IMFMediaBuffer *in_buf = NULL, *out_buf = NULL;
	IMFSample *untimed = NULL;
	MFCreateSample(&in_samp); MFCreateMemoryBuffer(largest, &in_buf); in_samp->AddBuffer(in_buf);
	MFCreateSample(&untimed); untimed->AddBuffer(in_buf);
	MFCreateSample(&out_samp); MFCreateMemoryBuffer(out_bytes, &out_buf); out_samp->AddBuffer(out_buf);


	int ready = 0;
	double deadline = (limit ? limit : pictures) / 60.0;
	if (display) playback.start(W, H, deadline);
	else playback.clock.start_clock();
	int gaps = 0, resumed = -1;
	ULONGLONG longest = 0;
	int got = 0, backwards = 0, doubled = 0, foreign = 0, bad_duration = 0, bad_size = 0, lag_max = 0, sent = 0;
	LONGLONG prev = -1;
	HRESULT err = S_OK;
	auto pull = [&]() {
		for (;;) {
			MFT_OUTPUT_DATA_BUFFER odb = {}; odb.pSample = out_samp;
			DWORD status = 0;
			HRESULT h = mft->ProcessOutput(0, 1, &odb, &status);
			if (h == MF_E_TRANSFORM_NEED_MORE_INPUT) return;
			if (h == MF_E_TRANSFORM_STREAM_CHANGE && last_change != got && (temporal || new_w) &&
			    odb.dwStatus == MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE) {
				last_change = got;
				DWORD input = 0, output = 0;
				if (FAILED(mft->GetInputStatus(0, &input)) || input ||
				    FAILED(mft->GetOutputStatus(&output)) || output) {
					err = E_FAIL; return;
				}
				IMFMediaType *mt = NULL;
				UINT w = 0, hgt = 0;
				err = mft->GetOutputAvailableType(0, 0, &mt);
				if (FAILED(err)) return;
				err = MFGetAttributeSize(mt, MF_MT_FRAME_SIZE, &w, &hgt);
				if (w != (resized ? new_w : W) || hgt != (resized ? new_h : H)) {
					if (resized || !got || !new_w || w != new_w || hgt != new_h) err = MF_E_INVALIDMEDIATYPE;
					resized = true;
				} else if (!temporal) err = MF_E_INVALIDMEDIATYPE;
				colour.read(mt);
				if (!temporal && (colour.range != MFNominalRange_16_235 || colour.matrix != MFVideoTransferMatrix_BT709))
					err = MF_E_INVALIDMEDIATYPE;
				if (SUCCEEDED(err)) err = mft->SetOutputType(0, mt, MFT_SET_TYPE_TEST_ONLY);
				if (SUCCEEDED(err)) err = mft->SetOutputType(0, mt, 0);
				mt->Release();
				if (FAILED(err)) return;
				if (FAILED(mft->GetOutputStatus(&output)) || output != MFT_OUTPUT_STATUS_SAMPLE_READY) {
					err = E_FAIL; return;
				}
				MFT_OUTPUT_STREAM_INFO info = {};
				out_bytes = ((w + 1) & ~1u) * (hgt + (hgt + 1) / 2);
				if (FAILED(mft->GetOutputStreamInfo(0, &info)) || info.cbSize != out_bytes) {
					err = E_FAIL; return;
				}
				IMFMediaBuffer *next = NULL;
				err = MFCreateMemoryBuffer(out_bytes, &next);
				if (FAILED(err)) return;
				out_buf->Release();
				out_buf = next;
				err = out_samp->RemoveAllBuffers();
				if (SUCCEEDED(err)) err = out_samp->AddBuffer(next);
				if (FAILED(err)) return;
				printf("  format change after %d frames to %ux%u\n", got, w, hgt);
				continue;
			}
			if (FAILED(h)) { err = h; return; }
			LONGLONG t = 0, d = 0;
			DWORD used = 0;
			if (FAILED(out_samp->GetSampleTime(&t))) { err = MF_E_NO_SAMPLE_TIMESTAMP; return; }
			if (FAILED(out_samp->GetSampleDuration(&d))) d = 0;
			out_buf->GetCurrentLength(&used);
			if (used != out_bytes) bad_size++;
			int k = -1;
			if (t >= 0 && t < MAX_AU * 10000000LL / 60)
				k = (int)((t * 60 + 5000000) / 10000000);
			if (restart >= 0 && MFGetAttributeUINT32(out_samp, MFSampleExtension_Discontinuity, FALSE)) {
				gaps++;
				resumed = k;
			}
			if (t < prev) backwards++;
			prev = t;
			bool known = k >= 0 && k < MAX_AU && indexed[k];
			if (!known) foreign++;
			else if (seen[k]++) doubled++;
			if (d < step - 1 || d > step + 1) bad_duration++;
			if (known && sent - k > lag_max) lag_max = sent - k;
			got++;
			if (!known || (limit && k >= limit) || used != out_bytes) continue;
			if (playback.clock.seconds() <= deadline) ready++;
			if (display) {
				BYTE *nv = NULL;
				if (FAILED(out_buf->Lock(&nv, NULL, NULL))) { err = E_FAIL; return; }
				unsigned base = (H > 1080 ? 512 : 0) + (temporal ? 1024 : 0) +
					(subtype == &MFVideoFormat_HEVC || subtype == &MFVideoFormat_AV1 ? 256 : 0);
				unsigned ordinal = limit ? (unsigned)k + 1 : (unsigned)got;
				unsigned mark = base | (ordinal & 255) | ((ordinal >> 8) << 16);
				bool ok = playback.push(nv, used, mark, t, colour);
				out_buf->Unlock();
				if (!ok) { err = E_FAIL; return; }
			}
		}
	};
	for (int i = 0; i < n && err == S_OK; i++) {
		BYTE *p = NULL;
		in_buf->Lock(&p, NULL, NULL);
		memcpy(p, bs + off[i], len[i]);
		in_buf->Unlock();
		in_buf->SetCurrentLength(len[i]);
		IMFSample *sample = pts[i] == hidden ? untimed : in_samp;
		if (pts[i] != hidden) {
			sample->SetSampleTime((LONGLONG)pts[i] * 10000000LL / 60);
			sample->SetSampleDuration(step);
		}
		if (restart >= 0 && i == 15) {
			printf("  restart the lane decoder now (10 seconds)\n");
			fflush(stdout);
			Sleep(10000);
		}
		ULONGLONG start = restart >= 0 ? GetTickCount64() : 0;
		hr = mft->ProcessInput(0, sample, 0);
		if (hr == MF_E_NOTACCEPTING) {
			pull();
			if (FAILED(err)) break;
			hr = mft->ProcessInput(0, sample, 0);
		}
		ULONGLONG elapsed_ms = restart >= 0 ? GetTickCount64() - start : 0;
		if (elapsed_ms > longest) longest = elapsed_ms;
		if (FAILED(hr)) { printf("  ProcessInput %d failed: 0x%08lx\n", i, (unsigned long)hr); err = hr; break; }
		sent++;
		pull();
	}
	int before_drain = got;
	if (err == S_OK) {
		mft->ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
		hr = mft->ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
		if (FAILED(hr)) err = hr;
		else pull();
	}
	double elapsed = playback.clock.seconds();
	if (!playback.finish()) err = E_FAIL;
	printf("  decoder_seconds=%.5f decoded=%d ready_by_deadline=%d gdi_submitted=%d gdi_by_deadline=%d\n",
	       elapsed, got, ready, playback.submitted, playback.by_deadline);

	int missing = 0;
	for (int i = 0; i < n; i++)
		if (pts[i] != hidden && !seen[pts[i]]) missing++;
	untimed->Release(); in_buf->Release(); in_samp->Release(); out_buf->Release(); out_samp->Release(); mft->Release(); free(bs);
	bool pass = err == S_OK && got == pictures && !backwards && !missing && !doubled && !foreign && !bad_duration && !bad_size;
	if (restart >= 0) {
		printf("  discontinuities=%d resumed=%d longest_input_ms=%llu\n", gaps, resumed, longest);
		// Frames in the old decoder and the dependent pictures are lost.
		pass = err == S_OK && gaps == 1 && resumed == restart && missing && seen[0] &&
		       !backwards && !doubled && !foreign && !bad_duration && !bad_size && longest < 11000;
		for (int i = 0; i < n; ++i)
			if (pts[i] != hidden && pts[i] >= (unsigned)restart && !seen[pts[i]]) pass = false;
	}
	if (new_w && !resized) pass = false;
	if (display && playback.submitted != (limit ? limit : pictures)) pass = false;
	printf("  frames %d/%d, after drain %d, backwards %d, missing %d, doubled %d, foreign %d, wrong duration %d, "
	       "wrong size %d, lag max %d access units, error 0x%08lx\n",
	       got, pictures, got - before_drain, backwards, missing, doubled, foreign, bad_duration, bad_size, lag_max,
	       (unsigned long)err);
	printf("  order: %s\n", pass ? "PASS" : "FAIL");
	return pass ? 0 : 1;
}

// A player can hold the port or the Mac can lack a decoder while the class stays registered.
static int registered(bool expected, const char *only)
{
	IMFTransform *mft = NULL;
	HRESULT hr = CoCreateInstance(CLSID_RuxnVdecMft, NULL, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&mft));
	printf("CoCreateInstance=%08lx\n", (unsigned long)hr);
	if (expected ? FAILED(hr) : hr != REGDB_E_CLASSNOTREG) {
		if (mft) mft->Release();
		return 1;
	}
	bool checked = false, pass = true;
	for (const auto &codec : codecs) {
		if (only && strcmp(only, codec.name)) continue;
		checked = true;
		MFT_REGISTER_TYPE_INFO in = { MFMediaType_Video, *codec.sub }, out = { MFMediaType_Video, MFVideoFormat_NV12 };
		CLSID *ids = NULL;
		UINT32 n = 0;
		hr = MFTEnum(MFT_CATEGORY_VIDEO_DECODER, 0, &in, &out, NULL, &ids, &n);
		bool found = false;
		if (SUCCEEDED(hr)) for (UINT32 i = 0; i < n; ++i)
			if (IsEqualGUID(ids[i], CLSID_RuxnVdecMft)) found = true;
		CoTaskMemFree(ids);
		bool supported = false;
		if (mft) {
			IMFMediaType *mt = NULL;
			if (FAILED(MFCreateMediaType(&mt))) { pass = false; break; }
			mt->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video);
			mt->SetGUID(MF_MT_SUBTYPE, *codec.sub);
			HRESULT test = mft->SetInputType(0, mt, MFT_SET_TYPE_TEST_ONLY);
			mt->Release();
			supported = SUCCEEDED(test);
			if (!supported && (test != MF_E_INVALIDMEDIATYPE ||
			    codec.sub == &MFVideoFormat_H264 || codec.sub == &MFVideoFormat_HEVC)) pass = false;
		}
		printf("%s codec=%08lx enumerated=%d supported=%d hr=%08lx\n",
		       codec.name, codec.sub->Data1, found, supported, (unsigned long)hr);
		if (FAILED(hr) || found != expected) pass = false;
	}
	if (mft) mft->Release();
	return !checked || !pass;
}

int synthetic();
int fallback(const char *path);
int seek_av1(IClassFactory *factory, const BYTE *clip, DWORD size);

int main(int argc, char **argv)
{
	const char *h264 = argc > 1 && strcmp(argv[1], "--order") ? argv[1] : "C:\\m1\\test_h264.h264";
	const char *hevc = argc > 2 ? argv[2] : "C:\\m1\\test_hevc.hevc";
	setvbuf(stdout, NULL, _IONBF, 0);
	if ((argc == 2 || argc == 3) && !strcmp(argv[1], "--cadence")) {
		int frames = argc == 3 ? atoi(argv[2]) : 60;
		return frames > 0 && frames <= 255 ? cadence(frames) : 1;
	}
	if (FAILED(MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET))) return 1;
	bool check_fallback = argc == 3 && !strcmp(argv[1], "--fallback");
	if (check_fallback || (argc == 2 && !strcmp(argv[1], "--synthetic")) ||
	    ((argc == 2 || argc == 3) && (!strcmp(argv[1], "--registered") || !strcmp(argv[1], "--unregistered")))) {
		if (FAILED(CoInitializeEx(NULL, COINIT_MULTITHREADED))) return 1;
		int rc = check_fallback ? fallback(argv[2]) : !strcmp(argv[1], "--synthetic") ? synthetic() :
			registered(!strcmp(argv[1], "--registered"), argc == 3 ? argv[2] : NULL);
		MFShutdown();
		CoUninitialize();
		return rc;
	}
	if ((argc == 6 || argc == 7) && !strcmp(argv[1], "--play")) {
		int limit = argc == 7 ? atoi(argv[6]) : 0;
		if (argc == 7 && (limit < 1 || limit > MAX_AU)) return 1;
		if (FAILED(CoInitializeEx(NULL, COINIT_MULTITHREADED))) return 1;
		int rc = run_order(NULL, argv[2], argv[3], (UINT)atoi(argv[4]), (UINT)atoi(argv[5]), true, limit);
		MFShutdown();
		CoUninitialize();
		return rc;
	}
	HMODULE dll = LoadLibraryExW(L"ruxnmft.dll", NULL, LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);
	PFN_DLL_GET_CLASS_OBJECT get_co = dll ? (PFN_DLL_GET_CLASS_OBJECT)(void *)GetProcAddress(dll, "DllGetClassObject") : NULL;
	if (!get_co) { printf("FAIL: cannot load ruxnmft.dll\n"); return 1; }
	if (argc == 3 && !strcmp(argv[1], "--seek-av1")) {
		IClassFactory *factory = NULL;
		if (FAILED(get_co(CLSID_RuxnVdecMft, IID_PPV_ARGS(&factory)))) return 1;
		DWORD size = 0;
		BYTE *clip = read_file(argv[2], &size);
		int rc = seek_av1(factory, clip, size);
		free(clip);
		factory->Release();
		MFShutdown();
		return rc;
	}
	if (argc == 7 && !strcmp(argv[1], "--restart")) {
		int key = atoi(argv[6]);
		if (key <= 15 || key >= MAX_AU) return 1;
		int rc = run_order(get_co, argv[2], argv[3], (UINT)atoi(argv[4]), (UINT)atoi(argv[5]), false, 0, 0, 0, 0, key);
		MFShutdown();
		return rc;
	}
	if (argc == 7 && !strcmp(argv[1], "--sets")) {
		int header = atoi(argv[6]);
		if (header <= 0) return 1;
		int rc = run_order(get_co, argv[2], argv[3], (UINT)atoi(argv[4]), (UINT)atoi(argv[5]), false, 0, 0, 0, (UINT)header);
		MFShutdown();
		return rc;
	}
	if (argc == 8 && !strcmp(argv[1], "--resize")) {
		UINT w = (UINT)atoi(argv[6]), h = (UINT)atoi(argv[7]);
		if (!w || !h || w > 8192 || h > 8192) return 1;
		int rc = run_order(get_co, argv[2], argv[3], (UINT)atoi(argv[4]), (UINT)atoi(argv[5]), false, 0, w, h);
		MFShutdown();
		return rc;
	}
	if (argc == 6 && (!strcmp(argv[1], "--order") || !strcmp(argv[1], "--local-play"))) {
		int rc = run_order(get_co, argv[2], argv[3], (UINT)atoi(argv[4]), (UINT)atoi(argv[5]), !strcmp(argv[1], "--local-play"));
		MFShutdown();
		return rc;
	}
	int fail = 0;
	fail |= run_codec(get_co, "H264", &MFVideoFormat_H264, h264);
	fail |= run_codec(get_co, "HEVC", &MFVideoFormat_HEVC, hevc);
	MFShutdown();
	printf("vtprobe: %s\n", fail ? "FAIL" : "PASS");
	return fail;
}
