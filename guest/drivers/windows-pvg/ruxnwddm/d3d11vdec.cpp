// SPDX-License-Identifier: MIT
// One adapter and one D3D11 device per process. Exercise decoder output
// views, staging readback and both ways of submitting the decoder buffers.
#define NOMINMAX
#include <windows.h>
#include <d3d11_1.h>
#include <d3d11sdklayers.h>
#include <d3d10.h>
#include <d3dcompiler.h>
#include <initguid.h>
#include <dxva.h>
#include <wrl/client.h>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>
#include "vdec_request.h"

using Microsoft::WRL::ComPtr;
static_assert(sizeof(DXVA_PicParams_AV1) == 912 && sizeof(DXVA_Tile_AV1) == 16);
static_assert(sizeof(DXVA_PicParams_VP9) == 208 && sizeof(DXVA_Slice_VPx_Short) == 10);

static ComPtr<ID3D11InfoQueue> debug_queue;

static void debug_messages()
{
	if (!debug_queue) return;
	UINT64 n = debug_queue->GetNumStoredMessagesAllowedByRetrievalFilter();
	for (UINT64 i = n > 12 ? n - 12 : 0; i < n; ++i) {
		SIZE_T bytes = 0;
		if (FAILED(debug_queue->GetMessage(i, nullptr, &bytes)) || !bytes) continue;
		std::vector<BYTE> buffer(bytes);
		auto message = reinterpret_cast<D3D11_MESSAGE *>(buffer.data());
		if (SUCCEEDED(debug_queue->GetMessage(i, message, &bytes)))
			fprintf(stderr, "D3D11 %u %s\n", message->ID, message->pDescription);
	}
}

static void check(HRESULT hr, const char *what)
{
	if (FAILED(hr)) {
		debug_messages();
		fprintf(stderr, "%lu: %s failed: %08lx\n", GetCurrentProcessId(), what, hr);
		exit(1);
	}
}
#define CHECK(call) check((call), #call)

static void require(bool condition, const char *what)
{
	if (!condition) {
		fprintf(stderr, "%lu: %s\n", GetCurrentProcessId(), what);
		exit(1);
	}
}

static double now()
{
	LARGE_INTEGER q, freq;
	QueryPerformanceCounter(&q);
	QueryPerformanceFrequency(&freq);
	return 1000. * q.QuadPart / freq.QuadPart;
}

static constexpr UINT slices = 16;

struct Video {
	ComPtr<ID3D11Device> device;
	ComPtr<ID3D11DeviceContext> context;
	ComPtr<ID3D11VideoDevice1> vd;
	ComPtr<ID3D11VideoContext1> vc;
	ComPtr<ID3D11VideoDecoder> decoder;
	ComPtr<ID3D11Texture2D> array, staging;
	ComPtr<ID3D11VideoDecoderOutputView> views[slices];
	UINT width = 0, height = 0;
	bool ten_bit = false;

	DXGI_FORMAT format() const { return ten_bit ? DXGI_FORMAT_P010 : DXGI_FORMAT_NV12; }
	UINT bpc() const { return ten_bit ? 2u : 1u; }

	void open(bool debug)
	{
		ComPtr<IDXGIFactory1> factory;
		ComPtr<IDXGIAdapter1> adapter;
		CHECK(CreateDXGIFactory1(IID_PPV_ARGS(&factory)));
		for (UINT i = 0;; i++) {
			CHECK(factory->EnumAdapters1(i, adapter.ReleaseAndGetAddressOf()));
			DXGI_ADAPTER_DESC1 desc;
			CHECK(adapter->GetDesc1(&desc));
			if (desc.VendorId == 0x1af4 && desc.DeviceId == 0x10f1) break;
		}
		D3D_FEATURE_LEVEL level;
		const D3D_FEATURE_LEVEL levels[] = {D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0};
		CHECK(D3D11CreateDevice(adapter.Get(), D3D_DRIVER_TYPE_UNKNOWN, nullptr,
					D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT |
					(debug ? D3D11_CREATE_DEVICE_DEBUG : 0),
					levels, ARRAYSIZE(levels), D3D11_SDK_VERSION, &device, &level, &context));
		if (debug) CHECK(device.As(&debug_queue));
		CHECK(device.As(&vd));
		CHECK(context.As(&vc));
		// As browsers and Media Foundation do. The runtime then holds a
		// lock of its own while the driver waits for its decoder thread.
		ComPtr<ID3D10Multithread> mt;
		CHECK(device.As(&mt));
		mt->SetMultithreadProtected(TRUE);
		UINT mask = 0, mask10 = 0;
		CHECK(device->CheckFormatSupport(DXGI_FORMAT_NV12, &mask));
		CHECK(device->CheckFormatSupport(DXGI_FORMAT_P010, &mask10));
		UINT n = vd->GetVideoDecoderProfileCount();
		printf("%lu: feature level %x, NV12 %08x (decoder %u), P010 %08x (decoder %u), %u profiles\n",
		       GetCurrentProcessId(), level, mask, !!(mask & D3D11_FORMAT_SUPPORT_DECODER_OUTPUT),
		       mask10, !!(mask10 & D3D11_FORMAT_SUPPORT_DECODER_OUTPUT), n);
		for (UINT i = 0; i < n; ++i) {
			GUID g;
			CHECK(vd->GetVideoDecoderProfile(i, &g));
			BOOL nv12 = FALSE, p010 = FALSE;
			CHECK(vd->CheckVideoDecoderFormat(&g, DXGI_FORMAT_NV12, &nv12));
			CHECK(vd->CheckVideoDecoderFormat(&g, DXGI_FORMAT_P010, &p010));
			WCHAR guid[40];
			StringFromGUID2(g, guid, ARRAYSIZE(guid));
			printf("  %ls NV12=%d P010=%d\n", guid, nv12, p010);
			const UINT sizes[][2] = {{1920,1080}, {3840,2160}, {8192,4352}, {8192,8192}};
			const DXGI_FORMAT fmts[2] = {DXGI_FORMAT_NV12, DXGI_FORMAT_P010};
			for (UINT f = 0; f < 2; ++f) {
				if (f == 0 && !nv12 && p010) continue;
				if (f == 1 && !p010) continue;
				for (const auto &size : sizes) {
					D3D11_VIDEO_DECODER_DESC d = {g, size[0], size[1], fmts[f]};
					UINT count = 0, caps = 0;
					HRESULT hr = vd->GetVideoDecoderConfigCount(&d, &count);
					DXGI_RATIONAL rate = {60,1};
					HRESULT caps_hr = vd->GetVideoDecoderCaps(&g, size[0], size[1], &rate, 0, nullptr, &caps);
					printf("    %s %ux%u configs=%u (%08lx) caps=%x (%08lx)\n",
					       f ? "P010" : "NV12", size[0], size[1], count, hr, caps, caps_hr);
					for (UINT k = 0; k < count; ++k) {
						D3D11_VIDEO_DECODER_CONFIG cfg;
						CHECK(vd->GetVideoDecoderConfig(&d, k, &cfg));
						printf("      raw=%u min=%u specific=%04x clear=%d\n", cfg.ConfigBitstreamRaw,
						       cfg.ConfigMinRenderTargetBuffCount, cfg.ConfigDecoderSpecific,
						       cfg.guidConfigBitstreamEncryption == DXVA_NoEncrypt);
					}
				}
			}
		}
	}

	void create(UINT codec, UINT w, UINT h, bool ten)
	{
		require(!ten || codec != VDEC_CODEC_H264, "H.264 has no 10-bit profile");
		width = w;
		height = h;
		ten_bit = ten;
		GUID g = codec == VDEC_CODEC_AV1 ? DXVA_ModeAV1_VLD_Profile0 :
			 codec == VDEC_CODEC_VP9 ? (ten ? DXVA_ModeVP9_VLD_10bit_Profile2 : DXVA_ModeVP9_VLD_Profile0) :
			 codec == VDEC_CODEC_H264 ? DXVA_ModeH264_E :
			 (ten ? DXVA_ModeHEVC_VLD_Main10 : DXVA_ModeHEVC_VLD_Main);
		D3D11_VIDEO_DECODER_DESC desc = {g, w, h, format()};
		D3D11_VIDEO_DECODER_CONFIG cfg;
		CHECK(vd->GetVideoDecoderConfig(&desc, 0, &cfg));
		require(cfg.ConfigBitstreamRaw == (codec == VDEC_CODEC_H264 ? 2u : 1u) && !(cfg.ConfigDecoderSpecific & 0x4000) &&
			cfg.guidConfigBitstreamEncryption == DXVA_NoEncrypt, "unexpected decoder configuration");
		CHECK(vd->CreateVideoDecoder(&desc, &cfg, &decoder));
		D3D11_TEXTURE2D_DESC t = {};
		t.Width = (w + 15) & ~15u;
		t.Height = (h + 15) & ~15u;
		t.MipLevels = t.SampleDesc.Count = 1;
		t.ArraySize = slices;
		t.Format = format();
		t.BindFlags = D3D11_BIND_DECODER | D3D11_BIND_SHADER_RESOURCE;
		t.MiscFlags = D3D11_RESOURCE_MISC_SHARED;
		CHECK(device->CreateTexture2D(&t, nullptr, &array));
		for (UINT i = 0; i < slices; ++i) {
			D3D11_VIDEO_DECODER_OUTPUT_VIEW_DESC v = {};
			v.DecodeProfile = g;
			v.ViewDimension = D3D11_VDOV_DIMENSION_TEXTURE2D;
			v.Texture2D.ArraySlice = i;
			CHECK(vd->CreateVideoDecoderOutputView(array.Get(), &v, &views[i]));
		}
		t.ArraySize = 1;
		t.Usage = D3D11_USAGE_STAGING;
		t.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
		t.BindFlags = t.MiscFlags = 0;
		CHECK(device->CreateTexture2D(&t, nullptr, &staging));
	}

	void decode(UINT slice, const void *pp, UINT params, const void *control, UINT ctrl,
		    const BYTE *stream, UINT bytes, bool submit1, bool die, const DXVA_Qmatrix_H264 *matrix = nullptr)
	{
		CHECK(vc->DecoderBeginFrame(decoder.Get(), views[slice].Get(), 0, nullptr));
		const D3D11_VIDEO_DECODER_BUFFER_TYPE types[] = {
			D3D11_VIDEO_DECODER_BUFFER_PICTURE_PARAMETERS,
			D3D11_VIDEO_DECODER_BUFFER_SLICE_CONTROL,
			D3D11_VIDEO_DECODER_BUFFER_BITSTREAM,
			D3D11_VIDEO_DECODER_BUFFER_INVERSE_QUANTIZATION_MATRIX,
		};
		const void *data[] = {pp, control, stream, matrix};
		const UINT sizes[] = {params, ctrl, bytes, sizeof(*matrix)};
		const UINT count = matrix ? 4 : 3;
		D3D11_VIDEO_DECODER_BUFFER_DESC desc[4] = {};
		D3D11_VIDEO_DECODER_BUFFER_DESC1 d1[4] = {};
		for (UINT i = 0; i < count; i++) {
			UINT cap;
			void *p;
			CHECK(vc->GetDecoderBuffer(decoder.Get(), types[i], &cap, &p));
			require(p && sizes[i] <= cap, "decoder buffer too small");
			memcpy(p, data[i], sizes[i]);
			CHECK(vc->ReleaseDecoderBuffer(decoder.Get(), types[i]));
			desc[i].BufferType = d1[i].BufferType = types[i];
			desc[i].DataSize = d1[i].DataSize = sizes[i];
		}
		if (die) {
			printf("terminating during submit without closing the decoder (exit 77)\n");
			fflush(stdout);
			HANDLE killer = CreateThread(nullptr, 0, [](void *) -> DWORD {
				Sleep(1);
				TerminateProcess(GetCurrentProcess(), 77);
				return 0;
			}, nullptr, 0, nullptr);
			require(killer != nullptr, "CreateThread failed");
			CloseHandle(killer);
		}
		if (submit1) CHECK(vc->SubmitDecoderBuffers1(decoder.Get(), count, d1));
		else CHECK(vc->SubmitDecoderBuffers(decoder.Get(), count, desc));
		if (die) TerminateProcess(GetCurrentProcess(), 77);
		CHECK(vc->DecoderEndFrame(decoder.Get()));
	}

	uint64_t read(UINT slice)
	{
		context->CopySubresourceRegion(staging.Get(), 0, 0, 0, 0, array.Get(), slice, nullptr);
		D3D11_MAPPED_SUBRESOURCE map;
		CHECK(context->Map(staging.Get(), 0, D3D11_MAP_READ, 0, &map));
		UINT row_bytes = width * bpc();
		require(map.pData && map.RowPitch >= row_bytes, "bad YUV pitch");
		uint64_t hash = 14695981039346656037ull;
		for (UINT row = 0; row < height + height / 2; ++row) {
			UINT y = row < height ? row : ((height + 15) & ~15u) + row - height;
			const BYTE *p = (BYTE *)map.pData + (size_t)y * map.RowPitch;
			for (UINT col = 0; col < row_bytes; ++col) hash = (hash ^ p[col]) * 1099511628211ull;
		}
		context->Unmap(staging.Get(), 0);
		return hash;
	}
	// A pixel shader reads the luma of one slice. Bound before the picture
	// is submitted and drawn right after, it must see the new picture.
	ComPtr<ID3D11Texture2D> drawn, drawn_staging;
	ComPtr<ID3D11RenderTargetView> target;
	ComPtr<ID3D11VertexShader> vs;
	ComPtr<ID3D11PixelShader> ps;
	UINT sampled = slices;

	void bind_sample(UINT slice)
	{
		const DXGI_FORMAT luma = ten_bit ? DXGI_FORMAT_R16_UNORM : DXGI_FORMAT_R8_UNORM;
		if (!drawn) {
			static const char code[] =
				"Texture2DArray<float> t : register(t0);"
				"float4 vs(uint i : SV_VertexID) : SV_Position { return float4(i == 2 ? 3 : -1, i == 1 ? 3 : -1, 0, 1); }"
				"float4 ps(float4 p : SV_Position) : SV_Target { return t.Load(int4(p.xy, 0, 0)); }";
			HMODULE dll = LoadLibraryW(L"d3dcompiler_47.dll");
			require(dll != nullptr, "no d3dcompiler_47.dll");
			auto compile = reinterpret_cast<decltype(&D3DCompile)>(reinterpret_cast<void *>(GetProcAddress(dll, "D3DCompile")));
			ComPtr<ID3DBlob> v, p;
			CHECK(compile(code, sizeof(code) - 1, nullptr, nullptr, nullptr, "vs", "vs_5_0", 0, 0, &v, nullptr));
			CHECK(compile(code, sizeof(code) - 1, nullptr, nullptr, nullptr, "ps", "ps_5_0", 0, 0, &p, nullptr));
			CHECK(device->CreateVertexShader(v->GetBufferPointer(), v->GetBufferSize(), nullptr, &vs));
			CHECK(device->CreatePixelShader(p->GetBufferPointer(), p->GetBufferSize(), nullptr, &ps));
			D3D11_TEXTURE2D_DESC t = {width, height, 1, 1, luma, {1, 0}, D3D11_USAGE_DEFAULT, D3D11_BIND_RENDER_TARGET, 0, 0};
			CHECK(device->CreateTexture2D(&t, nullptr, &drawn));
			CHECK(device->CreateRenderTargetView(drawn.Get(), nullptr, &target));
			t.BindFlags = 0;
			t.Usage = D3D11_USAGE_STAGING;
			t.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
			CHECK(device->CreateTexture2D(&t, nullptr, &drawn_staging));
			D3D11_VIEWPORT port = {0.f, 0.f, (float)width, (float)height, 0.f, 1.f};
			context->RSSetViewports(1, &port);
			context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
			context->VSSetShader(vs.Get(), nullptr, 0);
			context->PSSetShader(ps.Get(), nullptr, 0);
			context->OMSetRenderTargets(1, target.GetAddressOf(), nullptr);
		}
		if (sampled == slice) return;
		D3D11_SHADER_RESOURCE_VIEW_DESC d = {};
		d.Format = luma;
		d.ViewDimension = D3D11_SRV_DIMENSION_TEXTURE2DARRAY;
		d.Texture2DArray = {0, 1, slice, 1};
		ComPtr<ID3D11ShaderResourceView> srv;
		CHECK(device->CreateShaderResourceView(array.Get(), &d, &srv));
		context->PSSetShaderResources(0, 1, srv.GetAddressOf());
		sampled = slice;
	}

	void check_sample(UINT slice)
	{
		bind_sample(slice);
		context->Draw(3, 0);
		context->CopyResource(drawn_staging.Get(), drawn.Get());
		context->CopySubresourceRegion(staging.Get(), 0, 0, 0, 0, array.Get(), slice, nullptr);
		D3D11_MAPPED_SUBRESOURCE a, b;
		CHECK(context->Map(drawn_staging.Get(), 0, D3D11_MAP_READ, 0, &a));
		CHECK(context->Map(staging.Get(), 0, D3D11_MAP_READ, 0, &b));
		UINT wrong = 0;
		for (UINT y = 0; y < height; ++y) {
			const BYTE *p = (BYTE *)a.pData + (size_t)y * a.RowPitch, *q = (BYTE *)b.pData + (size_t)y * b.RowPitch;
			for (UINT x = 0; x < width * bpc(); ++x)
				if (p[x] != q[x] && !wrong++)
					fprintf(stderr, "slice %u, first at byte %u of row %u: %u, not %u\n", slice, x, y, p[x], q[x]);
		}
		if (wrong) fprintf(stderr, "%u of %u bytes differ\n", wrong, width * height * bpc());
		require(!wrong, "a shader saw another picture");
		context->Unmap(staging.Get(), 0);
		context->Unmap(drawn_staging.Get(), 0);
	}

	// Media Foundation clears decoder views before submitting a picture.
	// Use different chroma components to detect swapped planes and strides.
	void check_clear()
	{
		ComPtr<ID3D11DeviceContext1> c;
		CHECK(context.As(&c));
		const FLOAT black8[4] = {16, 128, 128, 255}, tint8[4] = {93, 182, 75, 255};
		const FLOAT black10[4] = {4096, 32768, 32768, 65535}, tint10[4] = {23808, 46656, 19264, 65535};
		const FLOAT *black = ten_bit ? black10 : black8;
		const FLOAT *tint = ten_bit ? tint10 : tint8;
		const D3D11_RECT rect = {2, 4, 10, 12};
		require(width >= 10 && height >= 12, "clear test requires at least 10x12");
		c->ClearView(views[0].Get(), black, nullptr, 0);
		c->ClearView(views[1].Get(), tint, nullptr, 0);
		c->ClearView(views[0].Get(), tint, &rect, 1);
		for (UINT slice = 0; slice < 2; ++slice) {
			uint64_t hash = 14695981039346656037ull;
			for (UINT row = 0; row < height + height / 2; ++row) {
				LONG y = row < height ? row : (row - height) * 2;
				for (LONG x = 0; x < (LONG)width; ++x) {
					bool patch = x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom;
					UINT val = (UINT)(slice || patch ? tint : black)[row < height ? 0 : 1 + x % 2];
					if (ten_bit) {
						hash = (hash ^ (BYTE)(val & 0xffu)) * 1099511628211ull;
						hash = (hash ^ (BYTE)((val >> 8) & 0xffu)) * 1099511628211ull;
					} else {
						hash = (hash ^ (BYTE)val) * 1099511628211ull;
					}
				}
			}
			require(read(slice) == hash, slice ? "full video clear failed" : "partial video clear failed");
		}
		printf("decoder ClearView matched both %s array slices\n", ten_bit ? "P010" : "NV12");
	}

	// Verify Chromium-style Y/UV plane SRVs and VideoProcessor colour-space answers.
	void check_vp(bool p010)
	{
		DXGI_FORMAT fmt = p010 ? DXGI_FORMAT_P010 : DXGI_FORMAT_NV12;
		ComPtr<ID3D11Texture2D> src = array;
		UINT arr = slices;
		if (!src) {
			arr = 2;
			D3D11_TEXTURE2D_DESC td = {};
			td.Width = td.Height = 64;
			td.MipLevels = td.SampleDesc.Count = 1;
			td.ArraySize = arr;
			td.Format = fmt;
			td.BindFlags = D3D11_BIND_DECODER | D3D11_BIND_SHADER_RESOURCE;
			CHECK(device->CreateTexture2D(&td, nullptr, &src));
		}
		D3D11_SHADER_RESOURCE_VIEW_DESC sd = {};
		sd.ViewDimension = D3D11_SRV_DIMENSION_TEXTURE2DARRAY;
		sd.Texture2DArray.MostDetailedMip = 0;
		sd.Texture2DArray.MipLevels = 1;
		sd.Texture2DArray.FirstArraySlice = 0;
		sd.Texture2DArray.ArraySize = 1;
		ComPtr<ID3D11ShaderResourceView> y_srv, uv_srv;
		sd.Format = p010 ? DXGI_FORMAT_R16_UNORM : DXGI_FORMAT_R8_UNORM;
		CHECK(device->CreateShaderResourceView(src.Get(), &sd, &y_srv));
		sd.Format = p010 ? DXGI_FORMAT_R16G16_UNORM : DXGI_FORMAT_R8G8_UNORM;
		CHECK(device->CreateShaderResourceView(src.Get(), &sd, &uv_srv));

		D3D11_VIDEO_PROCESSOR_CONTENT_DESC cd = {};
		cd.InputFrameFormat = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
		cd.InputWidth = cd.OutputWidth = 64;
		cd.InputHeight = cd.OutputHeight = 64;
		cd.Usage = D3D11_VIDEO_USAGE_PLAYBACK_NORMAL;
		ComPtr<ID3D11VideoProcessorEnumerator> vpe;
		ComPtr<ID3D11VideoProcessorEnumerator1> vpe1;
		CHECK(vd->CreateVideoProcessorEnumerator(&cd, &vpe));
		CHECK(vpe.As(&vpe1));
		UINT sup = 0;
		CHECK(vpe->CheckVideoProcessorFormat(fmt, &sup));
		require((sup & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT) &&
			!(sup & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT), "unexpected VP format support");
		BOOL sdr = FALSE, pq_sdr = TRUE, hlg_sdr = TRUE, pq_pq = FALSE;
		CHECK(vpe1->CheckVideoProcessorFormatConversion(
			fmt, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
			DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, &sdr));
		CHECK(vpe1->CheckVideoProcessorFormatConversion(
			fmt, DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
			DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, &pq_sdr));
		CHECK(vpe1->CheckVideoProcessorFormatConversion(
			fmt, DXGI_COLOR_SPACE_YCBCR_STUDIO_GHLG_TOPLEFT_P2020,
			DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, &hlg_sdr));
		CHECK(vpe1->CheckVideoProcessorFormatConversion(
			fmt, DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
			DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, &pq_pq));
		require(sdr && !pq_sdr && !hlg_sdr && pq_pq, "unexpected VP colour-space conversion support");
		printf("%s plane SRVs and VP colour-space checks passed\n", p010 ? "P010" : "NV12");
	}

};

static void play(Video &video, UINT codec, const wchar_t *path, UINT limit, bool submit1, bool die, bool burst,
		 bool sample, UINT rounds)
{
	bool av1 = codec == VDEC_CODEC_AV1, h264 = codec == VDEC_CODEC_H264;
	bool nal = h264 || codec == VDEC_CODEC_HEVC;
	FILE *file = _wfopen(path, L"rb");
	std::wstring side = std::wstring(path) + (codec == VDEC_CODEC_VP9 ? L".idx" : L".dxva");
	FILE *idx = _wfopen(side.c_str(), L"rb");
	require(file && idx, "cannot open stream or index");
	if (av1) {
		UINT header[3];
		require(fread(header, sizeof(header), 1, idx) && header[0] == 0x31415844u &&
			header[1] == video.width && header[2] == video.height, "bad AV1 index");
	} else if (nal) {
		UINT header[4];
		require(fread(header, sizeof(header), 1, idx) && header[0] == 0x314e5844u &&
			header[1] == video.width && header[2] == video.height && header[3] == codec, "bad NAL index");
	}
	std::vector<BYTE> stream, controls;
	bool valid[slices] = {};
	UINT shown = 0, decoded = 0, last = 0;
	double sum = 0;
	struct Pending { UINT slice; double ms; };
	Pending pending[slices];
	UINT count = 0;
	auto read_batch = [&]() {
		for (UINT i = 0; i < count; ++i) {
			if (sample) video.check_sample(pending[i].slice);
			double start = now();
			uint64_t hash = video.read(pending[i].slice);
			printf("%lu picture=%u slice=%u fnv1a=%016llx decode_ms=%.3f read_hash_ms=%.3f\n",
			       GetCurrentProcessId(), shown++, pending[i].slice, hash, pending[i].ms, now() - start);
			fflush(stdout);
		}
		count = 0;
	};
	// Rounds before the last read back only their last picture.
	const long first = ftell(idx);
	uint64_t expected = 0;
	double worst = 0;
	while (shown + count < limit) {
		int next = rounds > 1 ? fgetc(idx) : 0;
		while (rounds > 1 && codec == VDEC_CODEC_VP9 && (next == '\n' || next == '\r')) next = fgetc(idx);
		if (next == EOF) {
			uint64_t hash = video.read(last);
			require(!expected || hash == expected, "a round ended with another picture");
			expected = hash;
			printf("round with %u left: %u decoded, longest submit %.3f ms\n", --rounds, decoded, worst);
			fflush(stdout);
			clearerr(file);
			fseek(idx, first, SEEK_SET);
			worst = 0;
			continue;
		}
		if (rounds > 1) ungetc(next, idx);
		UINT bytes, slice;
		unsigned long long offset;
		DXVA_PicParams_AV1 p = {};
		DXVA_PicParams_H264 avc = {};
		DXVA_PicParams_HEVC hevc = {};
		void *picture = h264 ? static_cast<void *>(&avc) : static_cast<void *>(&hevc);
		UINT pp_size = h264 ? sizeof(avc) : sizeof(hevc);
		if (nal) {
			UINT record[4];
			size_t got = fread(record, 1, sizeof(record), idx);
			if (!got && feof(idx)) break;
			require(got == sizeof(record) && record[1] && record[2] == pp_size && record[3] &&
				record[3] <= 1024 * 10 && !(record[3] % 10), "bad NAL record");
			offset = record[0];
			bytes = record[1];
			controls.resize(record[3]);
			require(fread(picture, pp_size, 1, idx) && fread(controls.data(), record[3], 1, idx),
				"short NAL record");
			slice = decoded % slices;
			if (h264) {
				avc.CurrPic.bPicEntry = slice;
				avc.StatusReportFeedbackNumber = decoded + 1;
			} else {
				hevc.CurrPic.bPicEntry = slice;
				hevc.StatusReportFeedbackNumber = decoded + 1;
			}
		} else if (av1) {
			UINT at;
			size_t got = fread(&at, 1, sizeof(at), idx);
			if (!got && feof(idx)) break;
			require(got == sizeof(at), "short AV1 offset");
			offset = at;
			require(fread(&bytes, sizeof(bytes), 1, idx) && fread(&p, sizeof(p), 1, idx), "short AV1 record");
			slice = p.CurrPicTextureIndex;
			require(slice < slices && (bytes || valid[slice]), "invalid AV1 slice");
		} else {
			unsigned long long pts;
			int n = fscanf(idx, "%llu %u %llu", &offset, &bytes, &pts);
			if (n == EOF && feof(idx)) break;
			require(n == 3 && bytes, "bad VP9 index");
			slice = decoded % slices;
		}
		double ms = 0;
		if (bytes) {
			require(bytes <= VDEC_MAX_AU && offset <= INT64_MAX &&
				!_fseeki64(file, offset, SEEK_SET), "bad frame range");
			stream.resize((bytes + 127) & ~127u);
			require(fread(stream.data(), 1, bytes, file) == bytes, "short frame");
			memset(stream.data() + bytes, 0, stream.size() - bytes);
			double start = now();
			bool kill = die && decoded == 2;
			if (sample && !burst) video.bind_sample(slice);
			if (nal) {
				// dxva-nal.py uses flat H.264 scaling lists and no HEVC lists.
				DXVA_Qmatrix_H264 matrix;
				memset(&matrix, 16, sizeof(matrix));
				video.decode(slice, picture, pp_size, controls.data(), controls.size(), stream.data(),
					     stream.size(), submit1, kill, h264 ? &matrix : nullptr);
			} else if (av1) {
				DXVA_Tile_AV1 tile = {0, bytes, 0, 0, 0, 255, 0};
				video.decode(slice, &p, sizeof(p), &tile, sizeof(tile), stream.data(), stream.size(), submit1, kill);
			} else {
				DXVA_PicParams_VP9 v = {};
				v.width = video.width;
				v.height = video.height;
				v.CurrPic.Index7Bits = slice;
				v.subsampling_x = v.subsampling_y = 1;
				if (video.ten_bit) {
					v.profile = 2;
					v.BitDepthMinus8Luma = 2;
					v.BitDepthMinus8Chroma = 2;
				}
				v.frame_type = (stream[0] >> 2) & 1;
				v.show_frame = (stream[0] >> 1) & 1;
				v.StatusReportFeedbackNumber = decoded + 1;
				DXVA_Slice_VPx_Short control = {0, (UINT)stream.size(), 0};
				video.decode(slice, &v, sizeof(v), &control, sizeof(control), stream.data(), stream.size(), submit1, kill);
			}
			ms = now() - start;
			sum += ms;
			decoded++;
			valid[slice] = true;
			if (ms > worst) worst = ms;
			if (av1 && !p.format.show_frame) continue;
		}
		last = slice;
		if (rounds > 1) continue;
		pending[count++] = {slice, ms};
		if (!burst || count == slices) read_batch();
	}
	read_batch();
	require(shown && decoded && !die, "input ended too soon");
	printf("%lu: %u decoded, %u shown, %.3f ms/decode excluding readback\n",
	       GetCurrentProcessId(), decoded, shown, sum / decoded);
	fclose(idx);
	fclose(file);
}

int wmain(int argc, wchar_t **argv)
{
	bool two = false, die = false, submit1 = false, debug = false, clear = false, burst = false;
	UINT rounds = 1;
	bool ten_bit = false, vp = false, sample = false;
	std::wstring child;
	int arg = 1;
	while (arg < argc && !wcsncmp(argv[arg], L"--", 2)) {
		if (!wcscmp(argv[arg], L"--debug")) debug = true;
		else if (!wcscmp(argv[arg], L"--clear")) clear = true;
		else if (!wcscmp(argv[arg], L"--burst")) burst = true;
		else if (!wcscmp(argv[arg], L"--two")) two = true;
		else if (!wcscmp(argv[arg], L"--exit")) die = true;
		else if (!wcscmp(argv[arg], L"--submit1")) submit1 = true;
		else if (!wcscmp(argv[arg], L"--rounds") && arg + 1 < argc) rounds = (UINT)_wtoi(argv[++arg]);
		else if (!wcscmp(argv[arg], L"--10bit")) ten_bit = true;
		else if (!wcscmp(argv[arg], L"--vp")) vp = true;
		else if (!wcscmp(argv[arg], L"--sample")) sample = true;
		else if (!wcscmp(argv[arg], L"--child") && arg + 1 < argc) child = argv[++arg];
		else if (wcscmp(argv[arg], L"--list")) return 2;
		arg++;
	}
	Video v;
	v.open(debug);
	if (arg == argc) {
		if (vp) v.check_vp(ten_bit);
		return 0;
	}
	require(argc - arg == 4 || argc - arg == 5,
		"d3d11vdec [--debug] [--clear] [--vp] [--10bit] [--burst] [--two] [--exit] [--submit1] [--sample] [--rounds N] vp9|av1|h264|hevc FILE WIDTH HEIGHT [SHOWN]");
	UINT codec = !wcscmp(argv[arg], L"vp9") ? VDEC_CODEC_VP9 :
		     !wcscmp(argv[arg], L"av1") ? VDEC_CODEC_AV1 :
		     !wcscmp(argv[arg], L"h264") ? VDEC_CODEC_H264 :
		     !wcscmp(argv[arg], L"hevc") ? VDEC_CODEC_HEVC : 0;
	require(codec, "unknown codec");
	// Only VP9 rotates through every slice without reusing a reference.
	require(!burst || codec == VDEC_CODEC_VP9, "--burst needs VP9");
	UINT w = _wtoi(argv[arg+2]), h = _wtoi(argv[arg+3]);
	UINT limit = argc - arg == 5 ? (UINT)_wtoi(argv[arg+4]) : UINT_MAX;
	require(video_size(w, h) && !((w | h) & 1), "expected even YUV size");
	v.create(codec, w, h, ten_bit);
	if (clear) v.check_clear();
	if (vp) v.check_vp(ten_bit);
	PROCESS_INFORMATION pi = {};
	if (two && child.empty()) {
		std::wstring name = L"Local\\d3d11vdec-" + std::to_wstring(GetCurrentProcessId());
		HANDLE ready = CreateEventW(nullptr, TRUE, FALSE, name.c_str());
		require(ready && GetLastError() != ERROR_ALREADY_EXISTS, "CreateEvent failed");
		WCHAR exe[32768];
		DWORD length = GetModuleFileNameW(nullptr, exe, ARRAYSIZE(exe));
		require(length && length < ARRAYSIZE(exe), "cannot get executable path");
		std::wstring cmd = std::wstring(L"\"") + exe + L"\" --child " + name + L" --submit1";
		if (burst) cmd += L" --burst";
		if (ten_bit) cmd += L" --10bit";
		for (int i = arg; i < argc; ++i) cmd += std::wstring(L" \"") + argv[i] + L"\"";
		STARTUPINFOW si = {};
		si.cb = sizeof(si);
		// Inherit stdout so a redirected run can check both sequences.
		fflush(stdout);
		require(CreateProcessW(exe, cmd.data(), nullptr, nullptr, TRUE, 0, nullptr, nullptr, &si, &pi),
			"child did not start");
		CloseHandle(pi.hThread);
		HANDLE handles[] = {ready, pi.hProcess};
		require(WaitForMultipleObjects(2, handles, FALSE, 30000) == WAIT_OBJECT_0, "child decoder did not open");
		CloseHandle(ready);
	} else if (!child.empty()) {
		HANDLE ready = OpenEventW(EVENT_MODIFY_STATE, FALSE, child.c_str());
		require(ready && SetEvent(ready), "parent vanished");
		CloseHandle(ready);
	}
	play(v, codec, argv[arg+1], limit, submit1, die, burst, sample, rounds);
	if (pi.hProcess) {
		DWORD code;
		require(WaitForSingleObject(pi.hProcess, 120000) == WAIT_OBJECT_0 &&
			GetExitCodeProcess(pi.hProcess, &code) && !code, "child decode failed");
		CloseHandle(pi.hProcess);
	}
	return 0;
}
