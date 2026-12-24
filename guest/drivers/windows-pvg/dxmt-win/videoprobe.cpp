// SPDX-License-Identifier: MIT
//
// videoprobe: tests Direct3D 11 video device and GPU VideoProcessorBlt
// (NV12/P010 -> BGRA8) on the default adapter. Returns 0 on pass, 1 on fail.

#include <windows.h>
#include <d3d11_1.h>
#include <stdio.h>
#include <stdlib.h>

static int near_u8(unsigned got, unsigned want, int tol)
{
	int d = (int)got - (int)want;
	return d >= -tol && d <= tol;
}

static int test_nv12_blt(ID3D11Device *device, ID3D11DeviceContext *context,
			 ID3D11VideoDevice *video, ID3D11VideoContext *vctx,
			 ID3D11VideoProcessorEnumerator *vpenum)
{
	const UINT W = 64, H = 64;
	ID3D11VideoProcessor *vp = NULL;
	ID3D11Texture2D *nv12 = NULL, *bgra = NULL, *stg = NULL;
	ID3D11VideoProcessorInputView *iv = NULL;
	ID3D11VideoProcessorOutputView *ov = NULL;
	HRESULT hr;

	hr = video->CreateVideoProcessor(vpenum, 0, &vp);
	printf("CreateVideoProcessor: 0x%08lx\n", (unsigned long)hr);
	if (FAILED(hr) || !vp)
		return 1;

	unsigned char *buf = (unsigned char *)calloc(W * (H + H / 2), 1);
	unsigned char *y_plane = buf;
	unsigned char *uv_plane = buf + W * H;
	for (UINT y = 0; y < H; y++) {
		for (UINT x = 0; x < W; x++) {
			// BT.709 limited-range Red (top-left), Green (top-right), Blue (bot-left), White (bot-right)
			bool top = y < H / 2, left = x < W / 2;
			unsigned char luma = top ? (left ? 63 : 173) : (left ? 32 : 235);
			y_plane[y * W + x] = luma;
			if ((x & 1) == 0 && (y & 1) == 0) {
				unsigned char cb = top ? (left ? 102 : 42) : (left ? 240 : 128);
				unsigned char cr = top ? (left ? 240 : 26) : (left ? 118 : 128);
				UINT uvy = y / 2;
				uv_plane[uvy * W + x + 0] = cb;
				uv_plane[uvy * W + x + 1] = cr;
			}
		}
	}

	D3D11_TEXTURE2D_DESC td = {};
	td.Width = W;
	td.Height = H;
	td.MipLevels = 1;
	td.ArraySize = 1;
	td.Format = DXGI_FORMAT_NV12;
	td.SampleDesc.Count = 1;
	td.Usage = D3D11_USAGE_DEFAULT;
	td.BindFlags = D3D11_BIND_DECODER | D3D11_BIND_SHADER_RESOURCE;
	D3D11_SUBRESOURCE_DATA init = { buf, W, 0 };
	hr = device->CreateTexture2D(&td, &init, &nv12);
	free(buf);
	printf("CreateTexture2D(NV12): 0x%08lx\n", (unsigned long)hr);
	if (FAILED(hr) || !nv12)
		return 1;

	td.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
	td.BindFlags = D3D11_BIND_RENDER_TARGET;
	hr = device->CreateTexture2D(&td, NULL, &bgra);
	if (FAILED(hr) || !bgra)
		return 1;

	td.Usage = D3D11_USAGE_STAGING;
	td.BindFlags = 0;
	td.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
	hr = device->CreateTexture2D(&td, NULL, &stg);
	if (FAILED(hr) || !stg)
		return 1;

	D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC ivd = {};
	ivd.ViewDimension = D3D11_VPIV_DIMENSION_TEXTURE2D;
	hr = video->CreateVideoProcessorInputView(nv12, vpenum, &ivd, &iv);
	printf("CreateVideoProcessorInputView: 0x%08lx\n", (unsigned long)hr);
	if (FAILED(hr) || !iv)
		return 1;

	D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC ovd = {};
	ovd.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2D;
	hr = video->CreateVideoProcessorOutputView(bgra, vpenum, &ovd, &ov);
	printf("CreateVideoProcessorOutputView: 0x%08lx\n", (unsigned long)hr);
	if (FAILED(hr) || !ov)
		return 1;

	D3D11_VIDEO_PROCESSOR_COLOR_SPACE cs = {};
	cs.YCbCr_Matrix = 1; // BT.709
	vctx->VideoProcessorSetStreamColorSpace(vp, 0, &cs);

	D3D11_VIDEO_PROCESSOR_STREAM st = {};
	st.Enable = TRUE;
	st.pInputSurface = iv;
	hr = vctx->VideoProcessorBlt(vp, ov, 0, 1, &st);
	printf("VideoProcessorBlt: 0x%08lx\n", (unsigned long)hr);
	if (FAILED(hr))
		return 1;

	context->CopyResource(stg, bgra);
	D3D11_MAPPED_SUBRESOURCE mapped = {};
	hr = context->Map(stg, 0, D3D11_MAP_READ, 0, &mapped);
	if (FAILED(hr))
		return 1;

	const UINT pts[4][2] = { {16, 16}, {48, 16}, {16, 48}, {48, 48} };
	const unsigned char want[4][3] = { {255, 0, 0}, {0, 255, 0}, {0, 0, 255}, {255, 255, 255} };
	const char *names[4] = { "red", "green", "blue", "white" };
	int bad = 0;
	for (int i = 0; i < 4; i++) {
		const unsigned char *px = (const unsigned char *)mapped.pData + pts[i][1] * mapped.RowPitch + pts[i][0] * 4;
		unsigned b = px[0], g = px[1], r = px[2], a = px[3];
		int ok = near_u8(r, want[i][0], 4) && near_u8(g, want[i][1], 4) && near_u8(b, want[i][2], 4) && a == 255;
		printf("  %-5s (%u,%u): RGBA=(%3u,%3u,%3u,%3u) want=(%3u,%3u,%3u,255) %s\n",
		       names[i], pts[i][0], pts[i][1], r, g, b, a, want[i][0], want[i][1], want[i][2], ok ? "OK" : "FAIL");
		if (!ok)
			bad++;
	}
	context->Unmap(stg, 0);

	ov->Release();
	iv->Release();
	stg->Release();
	bgra->Release();
	nv12->Release();
	vp->Release();
	return bad ? 1 : 0;
}

static int test_p010_blt(ID3D11Device *device, ID3D11DeviceContext *context,
			 ID3D11VideoDevice *video, ID3D11VideoContext *vctx,
			 ID3D11VideoProcessorEnumerator *vpenum)
{
	const UINT W = 64, H = 64;
	ID3D11VideoProcessor *vp = NULL;
	ID3D11Texture2D *p010 = NULL, *bgra = NULL, *stg = NULL;
	ID3D11VideoProcessorInputView *iv = NULL;
	ID3D11VideoProcessorOutputView *ov = NULL;
	HRESULT hr;

	hr = video->CreateVideoProcessor(vpenum, 0, &vp);
	if (FAILED(hr) || !vp)
		return 1;

	unsigned short *buf = (unsigned short *)calloc((size_t)W * (H + H / 2), sizeof(unsigned short));
	unsigned short *y_plane = buf;
	unsigned short *uv_plane = buf + W * H;
	for (UINT y = 0; y < H; y++) {
		for (UINT x = 0; x < W; x++) {
			// BT.709 10-bit limited-range Red, Green, Blue, White (shifted << 6)
			bool top = y < H / 2, left = x < W / 2;
			unsigned short luma10 = top ? (left ? 250 : 691) : (left ? 127 : 940);
			y_plane[y * W + x] = (unsigned short)(luma10 << 6);
			if ((x & 1) == 0 && (y & 1) == 0) {
				unsigned short cb10 = top ? (left ? 409 : 167) : (left ? 960 : 512);
				unsigned short cr10 = top ? (left ? 960 : 105) : (left ? 471 : 512);
				UINT uvy = y / 2;
				uv_plane[uvy * W + x + 0] = (unsigned short)(cb10 << 6);
				uv_plane[uvy * W + x + 1] = (unsigned short)(cr10 << 6);
			}
		}
	}

	D3D11_TEXTURE2D_DESC td = {};
	td.Width = W;
	td.Height = H;
	td.MipLevels = 1;
	td.ArraySize = 1;
	td.Format = DXGI_FORMAT_P010;
	td.SampleDesc.Count = 1;
	td.Usage = D3D11_USAGE_DEFAULT;
	td.BindFlags = D3D11_BIND_DECODER | D3D11_BIND_SHADER_RESOURCE;
	D3D11_SUBRESOURCE_DATA init = { buf, W * 2, 0 };
	hr = device->CreateTexture2D(&td, &init, &p010);
	free(buf);
	printf("CreateTexture2D(P010): 0x%08lx\n", (unsigned long)hr);
	if (FAILED(hr) || !p010) {
		vp->Release();
		return 1;
	}

	td.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
	td.BindFlags = D3D11_BIND_RENDER_TARGET;
	hr = device->CreateTexture2D(&td, NULL, &bgra);
	if (FAILED(hr) || !bgra)
		return 1;

	td.Usage = D3D11_USAGE_STAGING;
	td.BindFlags = 0;
	td.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
	hr = device->CreateTexture2D(&td, NULL, &stg);
	if (FAILED(hr) || !stg)
		return 1;

	D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC ivd = {};
	ivd.ViewDimension = D3D11_VPIV_DIMENSION_TEXTURE2D;
	hr = video->CreateVideoProcessorInputView(p010, vpenum, &ivd, &iv);
	printf("CreateVideoProcessorInputView(P010): 0x%08lx\n", (unsigned long)hr);
	if (FAILED(hr) || !iv)
		return 1;

	D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC ovd = {};
	ovd.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2D;
	hr = video->CreateVideoProcessorOutputView(bgra, vpenum, &ovd, &ov);
	if (FAILED(hr) || !ov)
		return 1;

	D3D11_VIDEO_PROCESSOR_COLOR_SPACE cs = {};
	cs.YCbCr_Matrix = 1; // BT.709
	vctx->VideoProcessorSetStreamColorSpace(vp, 0, &cs);

	D3D11_VIDEO_PROCESSOR_STREAM st = {};
	st.Enable = TRUE;
	st.pInputSurface = iv;
	hr = vctx->VideoProcessorBlt(vp, ov, 0, 1, &st);
	printf("VideoProcessorBlt(P010): 0x%08lx\n", (unsigned long)hr);
	if (FAILED(hr))
		return 1;

	context->CopyResource(stg, bgra);
	D3D11_MAPPED_SUBRESOURCE mapped = {};
	hr = context->Map(stg, 0, D3D11_MAP_READ, 0, &mapped);
	if (FAILED(hr))
		return 1;

	const UINT pts[4][2] = { {16, 16}, {48, 16}, {16, 48}, {48, 48} };
	const unsigned char want[4][3] = { {255, 0, 0}, {0, 255, 0}, {0, 0, 255}, {255, 255, 255} };
	const char *names[4] = { "red", "green", "blue", "white" };
	int bad = 0;
	for (int i = 0; i < 4; i++) {
		const unsigned char *px = (const unsigned char *)mapped.pData + pts[i][1] * mapped.RowPitch + pts[i][0] * 4;
		unsigned b = px[0], g = px[1], r = px[2], a = px[3];
		int ok = near_u8(r, want[i][0], 4) && near_u8(g, want[i][1], 4) && near_u8(b, want[i][2], 4) && a == 255;
		printf("  P010 %-5s (%u,%u): RGBA=(%3u,%3u,%3u,%3u) want=(%3u,%3u,%3u,255) %s\n",
		       names[i], pts[i][0], pts[i][1], r, g, b, a, want[i][0], want[i][1], want[i][2], ok ? "OK" : "FAIL");
		if (!ok)
			bad++;
	}
	context->Unmap(stg, 0);

	ov->Release();
	iv->Release();
	stg->Release();
	bgra->Release();
	p010->Release();
	vp->Release();
	return bad ? 1 : 0;
}

int main(void)
{
	ID3D11Device *device = NULL;
	ID3D11DeviceContext *context = NULL;
	ID3D11VideoDevice *video = NULL;
	ID3D11VideoContext *video_context = NULL;
	ID3D11VideoProcessorEnumerator *processors = NULL;
	D3D11_VIDEO_PROCESSOR_CONTENT_DESC desc;
	D3D_FEATURE_LEVEL level;
	HRESULT hr;
	int failed = 0;

	hr = D3D11CreateDevice(NULL, D3D_DRIVER_TYPE_HARDWARE, NULL, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, NULL, 0,
			       D3D11_SDK_VERSION, &device, &level, &context);
	printf("D3D11CreateDevice with video support: 0x%08lx, level 0x%x\n", (unsigned long)hr, (unsigned)level);
	if (FAILED(hr))
		return 1;

	hr = device->QueryInterface(__uuidof(ID3D11VideoDevice), (void **)&video);
	printf("ID3D11VideoDevice: 0x%08lx\n", (unsigned long)hr);
	if (FAILED(hr) || !video)
		return 1;

	hr = context->QueryInterface(__uuidof(ID3D11VideoContext), (void **)&video_context);
	printf("ID3D11VideoContext: 0x%08lx\n", (unsigned long)hr);
	if (FAILED(hr) || !video_context)
		return 1;

	UINT profs = video->GetVideoDecoderProfileCount();
	printf("decoder profiles: %u\n", profs);
	for (UINT i = 0; i < profs; ++i) {
		GUID guid;
		BOOL nv12 = FALSE, p010 = FALSE;
		if (FAILED(video->GetVideoDecoderProfile(i, &guid)) ||
		    FAILED(video->CheckVideoDecoderFormat(&guid, DXGI_FORMAT_NV12, &nv12)) ||
		    FAILED(video->CheckVideoDecoderFormat(&guid, DXGI_FORMAT_P010, &p010)) ||
		    (!nv12 && !p010))
			failed = 1;
	}

	ZeroMemory(&desc, sizeof(desc));
	desc.InputFrameFormat = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
	desc.InputWidth = 64;
	desc.InputHeight = 64;
	desc.OutputWidth = 64;
	desc.OutputHeight = 64;
	desc.Usage = D3D11_VIDEO_USAGE_PLAYBACK_NORMAL;
	hr = video->CreateVideoProcessorEnumerator(&desc, &processors);
	printf("CreateVideoProcessorEnumerator: 0x%08lx\n", (unsigned long)hr);
	if (FAILED(hr) || !processors)
		return 1;

	UINT nv12_sup = 0, p010_sup = 0, bgra_sup = 0;
	processors->CheckVideoProcessorFormat(DXGI_FORMAT_NV12, &nv12_sup);
	processors->CheckVideoProcessorFormat(DXGI_FORMAT_P010, &p010_sup);
	processors->CheckVideoProcessorFormat(DXGI_FORMAT_B8G8R8A8_UNORM, &bgra_sup);
	printf("CheckVideoProcessorFormat: NV12=0x%x P010=0x%x BGRA8=0x%x\n", nv12_sup, p010_sup, bgra_sup);
	if (!(nv12_sup & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT) ||
	    !(p010_sup & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT) ||
	    (p010_sup & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT) ||
	    !(bgra_sup & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT))
		failed = 1;

	ID3D11VideoProcessorEnumerator1 *enum1 = NULL;
	if (SUCCEEDED(processors->QueryInterface(__uuidof(ID3D11VideoProcessorEnumerator1), (void **)&enum1)) && enum1) {
		BOOL sdr = FALSE, pq_to_sdr = TRUE, hlg_to_sdr = TRUE, pq_to_pq = FALSE;
		enum1->CheckVideoProcessorFormatConversion(DXGI_FORMAT_P010, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
							   DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, &sdr);
		enum1->CheckVideoProcessorFormatConversion(DXGI_FORMAT_P010, DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
							   DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, &pq_to_sdr);
		enum1->CheckVideoProcessorFormatConversion(DXGI_FORMAT_P010, DXGI_COLOR_SPACE_YCBCR_STUDIO_GHLG_TOPLEFT_P2020,
							   DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, &hlg_to_sdr);
		enum1->CheckVideoProcessorFormatConversion(DXGI_FORMAT_P010, DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020,
							   DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, &pq_to_pq);
		printf("CheckVideoProcessorFormatConversion(P010): sdr=%d pq->sdr=%d hlg->sdr=%d pq->pq=%d\n",
		       sdr, pq_to_sdr, hlg_to_sdr, pq_to_pq);
		if (!sdr || pq_to_sdr || hlg_to_sdr || !pq_to_pq)
			failed = 1;
		enum1->Release();
	}

	if (test_nv12_blt(device, context, video, video_context, processors))
		failed = 1;
	if (test_p010_blt(device, context, video, video_context, processors))
		failed = 1;

	processors->Release();
	video_context->Release();
	video->Release();
	context->Release();
	device->Release();
	printf("videoprobe: %s\n", failed ? "FAIL" : "PASS");
	return failed;
}
