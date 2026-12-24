// SPDX-License-Identifier: MIT
//
// Direct3D 11.1 VideoProcessor DDI (D3D11_1DDI_VIDEO_FUNCTIONS): GPU NV12/P010/RGB
// color conversion and scaling via DXMT's inner ID3D11Device1/Context1 with
// zero CPU copy. Decoder entry points live in umd_decoder.c.

#include "umd_inner.h"
#include "umd_video_shaders.h"
#include "umd_video_cs.h"

#define VP_MAX_STREAMS 8

void umd_video_fill_stubs(D3D11_1DDI_VIDEODEVICEFUNCS *f);
void umd_video_fill_wddm2_0_stubs(D3DWDDM2_0DDI_VIDEODEVICEFUNCS *f);

struct umd_video_state {
	ID3D11VertexShader *vs;
	ID3D11PixelShader *ps;
	ID3D11SamplerState *sampler;
	ID3D11RasterizerState *rs;
	ID3D11DepthStencilState *dss;
	ID3D11BlendState *bs;
	ID3D11Buffer *vs_cb;
	ID3D11Buffer *ps_cb;
	BOOL broken;
};

struct umd_vp_enum {
	D3D11_1DDI_VIDEO_PROCESSOR_CONTENT_DESC desc;
};

struct umd_vp_stream_state {
	BOOL has_src_rect, has_dst_rect, has_alpha, has_color_space, has_rotation;
	RECT src_rect, dst_rect;
	FLOAT alpha;
	D3D11_1DDI_VIDEO_PROCESSOR_COLOR_SPACE color_space;
	enum vp_matrix matrix;
	BOOL full_range;
	D3D11_1DDI_VIDEO_PROCESSOR_ROTATION rotation;
};

struct umd_vp {
	struct umd_vp_enum *vp_enum;
	BOOL has_target_rect, has_bg_color, has_out_cs1;
	RECT target_rect;
	D3D11_1DDI_VIDEO_COLOR bg_color;
	D3D11_1DDI_VIDEO_PROCESSOR_COLOR_SPACE out_cs;
	D3DDDI_COLOR_SPACE_TYPE out_cs1;
	D3D11_1DDI_VIDEO_PROCESSOR_ALPHA_FILL_MODE alpha_fill;
	struct umd_vp_stream_state streams[VP_MAX_STREAMS];
};

struct vp_vs_cb { FLOAT src_rect[4]; FLOAT dst_rect[4]; };
struct vp_ps_cb { FLOAT r_row[4]; FLOAT g_row[4]; FLOAT b_row[4]; FLOAT params[4]; };

static DXGI_FORMAT concrete_tex_format(UINT fmt)
{
	switch (fmt) {
	case DXGI_FORMAT_B8G8R8A8_TYPELESS: return DXGI_FORMAT_B8G8R8A8_UNORM;
	case DXGI_FORMAT_B8G8R8X8_TYPELESS: return DXGI_FORMAT_B8G8R8X8_UNORM;
	case DXGI_FORMAT_R8G8B8A8_TYPELESS: return DXGI_FORMAT_R8G8B8A8_UNORM;
	case DXGI_FORMAT_R10G10B10A2_TYPELESS: return DXGI_FORMAT_R10G10B10A2_UNORM;
	case DXGI_FORMAT_R16G16B16A16_TYPELESS: return DXGI_FORMAT_R16G16B16A16_FLOAT;
	default: return (DXGI_FORMAT)fmt;
	}
}

static SIZE_T APIENTRY vp_calc_enum_size(D3D10DDI_HDEVICE h, const D3D11_1DDIARG_CREATEVIDEOPROCESSORENUM *d)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(d);
	return sizeof(struct umd_vp_enum);
}

static HRESULT APIENTRY vp_create_enum(D3D10DDI_HDEVICE h, const D3D11_1DDIARG_CREATEVIDEOPROCESSORENUM *d,
				       D3D11_1DDI_HVIDEOPROCESSORENUM henum, D3D11_1DDI_HRTVIDEOPROCESSORENUM hrt)
{
	struct umd_vp_enum *e = henum.pDrvPrivate;

	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hrt);
	if (!d || !e) return E_INVALIDARG;
	e->desc = d->Desc;
	return S_OK;
}

static void APIENTRY vp_destroy_enum(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSORENUM henum)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(henum);
}

static void APIENTRY vp_check_format(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSORENUM henum,
				     DXGI_FORMAT fmt, UINT *flags)
{
	UINT out = 0;

	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(henum);
	if (vp_input_format_ok(fmt)) out |= D3D11_1DDI_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT;
	if (vp_output_format_ok(fmt)) out |= D3D11_1DDI_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT;
	if (flags) *flags = out;
}

static void APIENTRY vp_get_caps(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSORENUM henum,
				 D3D11_1DDI_VIDEO_PROCESSOR_CAPS *caps)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(henum);
	if (!caps) return;
	umd_zero(caps, sizeof(*caps));
	caps->DeviceCaps = D3D11_1DDI_VIDEO_PROCESSOR_DEVICE_CAPS_RGB_RANGE_CONVERSION |
			   D3D11_1DDI_VIDEO_PROCESSOR_DEVICE_CAPS_YCbCr_MATRIX_CONVERSION |
			   D3D11_1DDI_VIDEO_PROCESSOR_DEVICE_CAPS_NOMINAL_RANGE;
	caps->FeatureCaps = D3D11_1DDI_VIDEO_PROCESSOR_FEATURE_CAPS_ALPHA_FILL;
	caps->InputFormatCaps = 0;
	caps->RateConversionCapsCount = 1;
	caps->MaxInputStreams = VP_MAX_STREAMS;
	caps->MaxStreamStates = VP_MAX_STREAMS;
}

static void APIENTRY vp_get_rate_caps(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSORENUM henum,
				      UINT idx, D3D11_1DDI_VIDEO_PROCESSOR_RATE_CONVERSION_CAPS *caps)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(henum); UNREFERENCED_PARAMETER(idx);
	if (!caps) return;
	umd_zero(caps, sizeof(*caps));
	caps->ConversionCaps = D3D11_1DDI_VIDEO_PROCESSOR_CONVERSION_CAPS_DEINTERLACE_BOB;
}

static void APIENTRY vp_get_custom_rate(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSORENUM henum,
					UINT idx, UINT rate_idx, D3D11_1DDI_VIDEO_PROCESSOR_CUSTOM_RATE *rate)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(henum); UNREFERENCED_PARAMETER(idx); UNREFERENCED_PARAMETER(rate_idx);
	if (rate) umd_zero(rate, sizeof(*rate));
}

static void APIENTRY vp_get_filter_range(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSORENUM henum,
					 D3D11_1DDI_VIDEO_PROCESSOR_FILTER filter,
					 D3D11_1DDI_VIDEO_PROCESSOR_FILTER_RANGE *range)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(henum); UNREFERENCED_PARAMETER(filter);
	if (range) { umd_zero(range, sizeof(*range)); range->Multiplier = 1.0f; }
}

static SIZE_T APIENTRY vp_calc_size(D3D10DDI_HDEVICE h, const D3D11_1DDIARG_CREATEVIDEOPROCESSOR *d)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(d);
	return sizeof(struct umd_vp);
}

static HRESULT APIENTRY vp_create(D3D10DDI_HDEVICE h, const D3D11_1DDIARG_CREATEVIDEOPROCESSOR *d,
				  D3D11_1DDI_HVIDEOPROCESSOR hvp, D3D11_1DDI_HRTVIDEOPROCESSOR hrt)
{
	struct umd_vp *vp = hvp.pDrvPrivate;

	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hrt);
	if (!d || !vp) return E_INVALIDARG;
	umd_zero(vp, sizeof(*vp));
	vp->vp_enum = d->hVideoProcessorEnum.pDrvPrivate;
	return S_OK;
}

static void APIENTRY vp_destroy(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hvp);
}

static void APIENTRY vp_set_target_rect(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp, BOOL enable, const RECT *r)
{
	struct umd_vp *vp = hvp.pDrvPrivate;
	UNREFERENCED_PARAMETER(h);
	if (vp) { vp->has_target_rect = enable && r; if (enable && r) vp->target_rect = *r; }
}

static void APIENTRY vp_set_bg_color(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
				     BOOL ycbcr, const D3D11_1DDI_VIDEO_COLOR *color)
{
	struct umd_vp *vp = hvp.pDrvPrivate;
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(ycbcr);
	if (vp && color) { vp->has_bg_color = TRUE; vp->bg_color = *color; }
}

static void APIENTRY vp_set_out_cs(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
				   const D3D11_1DDI_VIDEO_PROCESSOR_COLOR_SPACE *cs)
{
	struct umd_vp *vp = hvp.pDrvPrivate;
	UNREFERENCED_PARAMETER(h);
	if (vp && cs) vp->out_cs = *cs;
}

static void APIENTRY vp_set_out_alpha(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
				      D3D11_1DDI_VIDEO_PROCESSOR_ALPHA_FILL_MODE mode, UINT idx)
{
	struct umd_vp *vp = hvp.pDrvPrivate;
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(idx);
	if (vp) vp->alpha_fill = mode;
}

static void APIENTRY vp_set_stream_cs(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
				      UINT idx, const D3D11_1DDI_VIDEO_PROCESSOR_COLOR_SPACE *cs)
{
	struct umd_vp *vp = hvp.pDrvPrivate;
	UNREFERENCED_PARAMETER(h);
	if (vp && idx < VP_MAX_STREAMS && cs) {
		vp->streams[idx].has_color_space = TRUE;
		vp->streams[idx].color_space = *cs;
		vp->streams[idx].matrix = cs->YCbCr_Matrix ? VP_MATRIX_BT709 : VP_MATRIX_BT601;
		vp->streams[idx].full_range = cs->Nominal_Range == D3D11_1DDI_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255;
	}
}

static void APIENTRY vp_set_stream_src_rect(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
					    UINT idx, BOOL enable, const RECT *r)
{
	struct umd_vp *vp = hvp.pDrvPrivate;
	UNREFERENCED_PARAMETER(h);
	if (vp && idx < VP_MAX_STREAMS) { vp->streams[idx].has_src_rect = enable && r; if (enable && r) vp->streams[idx].src_rect = *r; }
}

static void APIENTRY vp_set_stream_dst_rect(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
					    UINT idx, BOOL enable, const RECT *r)
{
	struct umd_vp *vp = hvp.pDrvPrivate;
	UNREFERENCED_PARAMETER(h);
	if (vp && idx < VP_MAX_STREAMS) { vp->streams[idx].has_dst_rect = enable && r; if (enable && r) vp->streams[idx].dst_rect = *r; }
}

static void APIENTRY vp_set_stream_alpha(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
					 UINT idx, BOOL enable, FLOAT alpha)
{
	struct umd_vp *vp = hvp.pDrvPrivate;
	UNREFERENCED_PARAMETER(h);
	if (vp && idx < VP_MAX_STREAMS) { vp->streams[idx].has_alpha = enable; vp->streams[idx].alpha = alpha; }
}

static void APIENTRY vp_set_stream_rotation(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
					    UINT idx, BOOL e, D3D11_1DDI_VIDEO_PROCESSOR_ROTATION rot)
{
	struct umd_vp *vp = hvp.pDrvPrivate;
	UNREFERENCED_PARAMETER(h);
	if (vp && idx < VP_MAX_STREAMS) { vp->streams[idx].has_rotation = e; vp->streams[idx].rotation = rot; }
}

static SIZE_T APIENTRY vp_calc_iv_size(D3D10DDI_HDEVICE h, const D3D11_1DDIARG_CREATEVIDEOPROCESSORINPUTVIEW *d)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(d);
	return sizeof(struct umd_video_view);
}

static HRESULT APIENTRY vp_create_iv(D3D10DDI_HDEVICE h, const D3D11_1DDIARG_CREATEVIDEOPROCESSORINPUTVIEW *d,
				     D3D11_1DDI_HVIDEOPROCESSORINPUTVIEW hiv, D3D11_1DDI_HRTVIDEOPROCESSORINPUTVIEW hrt)
{
	struct umd_video_view *v = hiv.pDrvPrivate;
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hrt);
	if (!d || !v) return E_INVALIDARG;
	v->res = d->hDrvResource.pDrvPrivate;
	if (!v->res || !v->res->inner || !vp_input_format_ok((DXGI_FORMAT)v->res->format)) return E_INVALIDARG;
	if (umd_is_yuv420(v->res->format) && !v->res->inner_uv) return E_INVALIDARG;
	v->codec = 0;
	v->mip_slice = d->MipSlice;
	v->first_array = d->FirstArraySlice;
	v->array_size = d->ArraySize ? d->ArraySize : 1;
	return S_OK;
}

static void APIENTRY vp_destroy_iv(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSORINPUTVIEW hiv)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hiv);
}

static SIZE_T APIENTRY vp_calc_ov_size(D3D10DDI_HDEVICE h, const D3D11_1DDIARG_CREATEVIDEOPROCESSOROUTPUTVIEW *d)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(d);
	return sizeof(struct umd_video_view);
}

static HRESULT APIENTRY vp_create_ov(D3D10DDI_HDEVICE h, const D3D11_1DDIARG_CREATEVIDEOPROCESSOROUTPUTVIEW *d,
				     D3D11_1DDI_HVIDEOPROCESSOROUTPUTVIEW hov, D3D11_1DDI_HRTVIDEOPROCESSOROUTPUTVIEW hrt)
{
	struct umd_video_view *v = hov.pDrvPrivate;
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hrt);
	if (!d || !v) return E_INVALIDARG;
	v->res = d->hDrvResource.pDrvPrivate;
	if (!v->res || !v->res->inner || !vp_output_format_ok((DXGI_FORMAT)v->res->format)) return E_INVALIDARG;
	v->codec = 0;
	v->mip_slice = d->MipSlice;
	v->first_array = d->FirstArraySlice;
	v->array_size = d->ArraySize ? d->ArraySize : 1;
	return S_OK;
}

static void APIENTRY vp_destroy_ov(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOROUTPUTVIEW hov)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hov);
}

static HRESULT vp_ensure_pipeline(UMD_DEVICE *dev)
{
	struct umd_video_state *vs = dev->video;
	D3D11_SAMPLER_DESC sd;
	D3D11_RASTERIZER_DESC rd;
	D3D11_DEPTH_STENCIL_DESC dsd;
	D3D11_BLEND_DESC bsd;
	D3D11_BUFFER_DESC bd;
	HRESULT hr;

	if (!vs) {
		vs = umd_alloc(sizeof(*vs));
		if (!vs) return E_OUTOFMEMORY;
		umd_zero(vs, sizeof(*vs));
		dev->video = vs;
	}
	if (vs->broken) return E_FAIL;
	if (vs->ps) return S_OK;
	hr = ID3D11Device1_CreateVertexShader(dev->inner, g_video_vs_dxbc, sizeof(g_video_vs_dxbc), NULL, &vs->vs);
	if (SUCCEEDED(hr))
		hr = ID3D11Device1_CreatePixelShader(dev->inner, g_video_ps_dxbc, sizeof(g_video_ps_dxbc), NULL, &vs->ps);
	umd_zero(&sd, sizeof(sd));
	sd.Filter = D3D11_FILTER_MIN_MAG_MIP_LINEAR;
	sd.AddressU = sd.AddressV = sd.AddressW = D3D11_TEXTURE_ADDRESS_CLAMP;
	sd.MaxLOD = D3D11_FLOAT32_MAX;
	if (SUCCEEDED(hr)) hr = ID3D11Device1_CreateSamplerState(dev->inner, &sd, &vs->sampler);
	umd_zero(&rd, sizeof(rd));
	rd.FillMode = D3D11_FILL_SOLID;
	rd.CullMode = D3D11_CULL_NONE;
	rd.DepthClipEnable = TRUE;
	if (SUCCEEDED(hr)) hr = ID3D11Device1_CreateRasterizerState(dev->inner, &rd, &vs->rs);
	umd_zero(&dsd, sizeof(dsd));
	dsd.DepthEnable = FALSE;
	dsd.DepthWriteMask = D3D11_DEPTH_WRITE_MASK_ZERO;
	if (SUCCEEDED(hr)) hr = ID3D11Device1_CreateDepthStencilState(dev->inner, &dsd, &vs->dss);
	umd_zero(&bsd, sizeof(bsd));
	bsd.RenderTarget[0].RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL;
	if (SUCCEEDED(hr)) hr = ID3D11Device1_CreateBlendState(dev->inner, &bsd, &vs->bs);
	umd_zero(&bd, sizeof(bd));
	bd.Usage = D3D11_USAGE_DEFAULT;
	bd.BindFlags = D3D11_BIND_CONSTANT_BUFFER;
	bd.ByteWidth = sizeof(struct vp_vs_cb);
	if (SUCCEEDED(hr)) hr = ID3D11Device1_CreateBuffer(dev->inner, &bd, NULL, &vs->vs_cb);
	bd.ByteWidth = sizeof(struct vp_ps_cb);
	if (SUCCEEDED(hr)) hr = ID3D11Device1_CreateBuffer(dev->inner, &bd, NULL, &vs->ps_cb);
	if (FAILED(hr)) { vs->broken = TRUE; umd_log("video: failed to make pipeline", (ULONG)hr); }
	return hr;
}

static void fill_ycbcr_matrix(const struct umd_vp_stream_state *st, BOOL p010, struct vp_ps_cb *cb)
{
	enum vp_matrix mat = st->has_color_space ? st->matrix : VP_MATRIX_BT601;
	BOOL full = st->has_color_space && st->full_range;

	vp_ycbcr_matrix(mat, full, p010, cb->r_row, cb->g_row, cb->b_row);
}

static HRESULT create_srv_2d(UMD_DEVICE *dev, ID3D11Resource *res, DXGI_FORMAT fmt, UINT mip, UINT arr,
			     UINT total_arr, ID3D11ShaderResourceView **out)
{
	D3D11_SHADER_RESOURCE_VIEW_DESC d;
	umd_zero(&d, sizeof(d));
	d.Format = fmt;
	if (total_arr > 1) {
		d.ViewDimension = D3D11_SRV_DIMENSION_TEXTURE2DARRAY;
		d.Texture2DArray.MostDetailedMip = mip; d.Texture2DArray.MipLevels = 1;
		d.Texture2DArray.FirstArraySlice = arr; d.Texture2DArray.ArraySize = 1;
	} else {
		d.ViewDimension = D3D11_SRV_DIMENSION_TEXTURE2D;
		d.Texture2D.MostDetailedMip = mip; d.Texture2D.MipLevels = 1;
	}
	return ID3D11Device1_CreateShaderResourceView(dev->inner, res, &d, out);
}

static HRESULT APIENTRY vp_blt(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
			       D3D11_1DDI_HVIDEOPROCESSOROUTPUTVIEW hov, UINT out_frame, UINT num_streams,
			       const D3D11_1DDI_VIDEO_PROCESSOR_STREAM *streams)
{
	UMD_DEVICE *dev = umd_device(h);
	struct umd_vp *vp = hvp.pDrvPrivate;
	struct umd_video_view *ov = hov.pDrvPrivate;
	struct umd_video_state *v;
	ID3D11RenderTargetView *rtv = NULL;
	D3D11_RENDER_TARGET_VIEW_DESC rtd;
	D3D11_VIEWPORT vp_view;
	RECT target;
	UINT i, rt_w, rt_h;
	HRESULT hr = S_OK;

	ID3D11VertexShader *s_vs = NULL; ID3D11PixelShader *s_ps = NULL;
	ID3D11GeometryShader *s_gs = NULL; ID3D11HullShader *s_hs = NULL; ID3D11DomainShader *s_ds = NULL;
	ID3D11InputLayout *s_il = NULL; D3D11_PRIMITIVE_TOPOLOGY s_topo = D3D11_PRIMITIVE_TOPOLOGY_UNDEFINED;
	ID3D11RenderTargetView *s_rtvs[8] = { 0 }; ID3D11DepthStencilView *s_dsv = NULL;
	ID3D11ShaderResourceView *s_srvs[3] = { 0 }; ID3D11SamplerState *s_samp = NULL;
	ID3D11Buffer *s_vs_cb = NULL, *s_ps_cb = NULL;
	ID3D11RasterizerState *s_rs = NULL; ID3D11DepthStencilState *s_dss = NULL; ID3D11BlendState *s_bs = NULL;
	UINT s_sten = 0, s_mask = 0; FLOAT s_bf[4] = { 0 };
	UINT s_nvp = D3D11_VIEWPORT_AND_SCISSORRECT_OBJECT_COUNT_PER_PIPELINE;
	D3D11_VIEWPORT s_vps[D3D11_VIEWPORT_AND_SCISSORRECT_OBJECT_COUNT_PER_PIPELINE];
	UINT s_nsc = D3D11_VIEWPORT_AND_SCISSORRECT_OBJECT_COUNT_PER_PIPELINE;
	D3D11_RECT s_scs[D3D11_VIEWPORT_AND_SCISSORRECT_OBJECT_COUNT_PER_PIPELINE];

	UNREFERENCED_PARAMETER(out_frame);
	if (!dev || !dev->inner || !dev->context_inner || !vp || !ov || !ov->res || !ov->res->inner)
		return E_INVALIDARG;
	rt_w = ov->res->width >> ov->mip_slice; if (!rt_w) rt_w = 1;
	rt_h = ov->res->height >> ov->mip_slice; if (!rt_h) rt_h = 1;

	umd_lock(dev);
	hr = vp_ensure_pipeline(dev);
	if (FAILED(hr)) { umd_unlock(dev); return hr; }
	v = dev->video;
	umd_zero(&rtd, sizeof(rtd));
	rtd.Format = concrete_tex_format(ov->res->format);
	if (ov->res->array_size > 1) {
		rtd.ViewDimension = D3D11_RTV_DIMENSION_TEXTURE2DARRAY;
		rtd.Texture2DArray.MipSlice = ov->mip_slice; rtd.Texture2DArray.FirstArraySlice = ov->first_array; rtd.Texture2DArray.ArraySize = 1;
	} else {
		rtd.ViewDimension = D3D11_RTV_DIMENSION_TEXTURE2D;
		rtd.Texture2D.MipSlice = ov->mip_slice;
	}
	hr = ID3D11Device1_CreateRenderTargetView(dev->inner, ov->res->inner, &rtd, &rtv);
	if (FAILED(hr)) { umd_unlock(dev); return hr; }

	ID3D11DeviceContext1_VSGetShader(dev->context_inner, &s_vs, NULL, NULL);
	ID3D11DeviceContext1_PSGetShader(dev->context_inner, &s_ps, NULL, NULL);
	ID3D11DeviceContext1_GSGetShader(dev->context_inner, &s_gs, NULL, NULL);
	ID3D11DeviceContext1_HSGetShader(dev->context_inner, &s_hs, NULL, NULL);
	ID3D11DeviceContext1_DSGetShader(dev->context_inner, &s_ds, NULL, NULL);
	ID3D11DeviceContext1_IAGetInputLayout(dev->context_inner, &s_il);
	ID3D11DeviceContext1_IAGetPrimitiveTopology(dev->context_inner, &s_topo);
	ID3D11DeviceContext1_OMGetRenderTargets(dev->context_inner, 8, s_rtvs, &s_dsv);
	ID3D11DeviceContext1_PSGetShaderResources(dev->context_inner, 0, 3, s_srvs);
	ID3D11DeviceContext1_PSGetSamplers(dev->context_inner, 0, 1, &s_samp);
	ID3D11DeviceContext1_VSGetConstantBuffers(dev->context_inner, 0, 1, &s_vs_cb);
	ID3D11DeviceContext1_PSGetConstantBuffers(dev->context_inner, 0, 1, &s_ps_cb);
	ID3D11DeviceContext1_RSGetState(dev->context_inner, &s_rs);
	ID3D11DeviceContext1_RSGetViewports(dev->context_inner, &s_nvp, s_vps);
	ID3D11DeviceContext1_RSGetScissorRects(dev->context_inner, &s_nsc, s_scs);
	ID3D11DeviceContext1_OMGetDepthStencilState(dev->context_inner, &s_dss, &s_sten);
	ID3D11DeviceContext1_OMGetBlendState(dev->context_inner, &s_bs, s_bf, &s_mask);

	if (vp->has_bg_color) {
		const FLOAT bg[4] = { vp->bg_color.RGBA.R, vp->bg_color.RGBA.G, vp->bg_color.RGBA.B, vp->bg_color.RGBA.A };
		ID3D11DeviceContext1_ClearRenderTargetView(dev->context_inner, rtv, bg);
	}
	target.left = 0; target.top = 0; target.right = (LONG)rt_w; target.bottom = (LONG)rt_h;
	if (vp->has_target_rect) target = vp->target_rect;

	vp_view.TopLeftX = 0.0f; vp_view.TopLeftY = 0.0f;
	vp_view.Width = (FLOAT)rt_w; vp_view.Height = (FLOAT)rt_h;
	vp_view.MinDepth = 0.0f; vp_view.MaxDepth = 1.0f;

	ID3D11DeviceContext1_VSSetShader(dev->context_inner, v->vs, NULL, 0);
	ID3D11DeviceContext1_PSSetShader(dev->context_inner, v->ps, NULL, 0);
	ID3D11DeviceContext1_GSSetShader(dev->context_inner, NULL, NULL, 0);
	ID3D11DeviceContext1_HSSetShader(dev->context_inner, NULL, NULL, 0);
	ID3D11DeviceContext1_DSSetShader(dev->context_inner, NULL, NULL, 0);
	ID3D11DeviceContext1_IASetInputLayout(dev->context_inner, NULL);
	ID3D11DeviceContext1_IASetPrimitiveTopology(dev->context_inner, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
	ID3D11DeviceContext1_OMSetRenderTargets(dev->context_inner, 1, &rtv, NULL);
	ID3D11DeviceContext1_PSSetSamplers(dev->context_inner, 0, 1, &v->sampler);
	ID3D11DeviceContext1_VSSetConstantBuffers(dev->context_inner, 0, 1, &v->vs_cb);
	ID3D11DeviceContext1_PSSetConstantBuffers(dev->context_inner, 0, 1, &v->ps_cb);
	ID3D11DeviceContext1_RSSetState(dev->context_inner, v->rs);
	ID3D11DeviceContext1_RSSetViewports(dev->context_inner, 1, &vp_view);
	ID3D11DeviceContext1_RSSetScissorRects(dev->context_inner, 0, NULL);
	ID3D11DeviceContext1_OMSetDepthStencilState(dev->context_inner, v->dss, 0);
	ID3D11DeviceContext1_OMSetBlendState(dev->context_inner, v->bs, NULL, 0xffffffffu);

	for (i = 0; i < num_streams && i < VP_MAX_STREAMS; i++) {
		struct umd_video_view *iv;
		const struct umd_vp_stream_state *st = &vp->streams[i];
		ID3D11ShaderResourceView *srvs[3] = { NULL, NULL, NULL };
		struct vp_vs_cb vcb; struct vp_ps_cb pcb;
		RECT sr, dr; FLOAT sw, sh;

		if (!streams[i].Enable) continue;
		iv = streams[i].hInputSurface.pDrvPrivate;
		if (!iv || !iv->res || !iv->res->inner) continue;
		umd_decoder_ready(dev, iv->res, iv->first_array);
		sw = (FLOAT)(iv->res->width >> iv->mip_slice); if (sw < 1.0f) sw = 1.0f;
		sh = (FLOAT)(iv->res->height >> iv->mip_slice); if (sh < 1.0f) sh = 1.0f;
		sr.left = 0; sr.top = 0; sr.right = (LONG)sw; sr.bottom = (LONG)sh;
		if (st->has_src_rect) sr = st->src_rect;
		dr = st->has_dst_rect ? st->dst_rect : target;

		vcb.src_rect[0] = (FLOAT)sr.left / sw;
		vcb.src_rect[1] = (FLOAT)sr.top / sh;
		vcb.src_rect[2] = (FLOAT)(sr.right - sr.left) / sw;
		vcb.src_rect[3] = (FLOAT)(sr.bottom - sr.top) / sh;
		vcb.dst_rect[0] = 2.0f * (FLOAT)dr.left / (FLOAT)rt_w - 1.0f;
		vcb.dst_rect[1] = 1.0f - 2.0f * (FLOAT)dr.top / (FLOAT)rt_h;
		vcb.dst_rect[2] = 2.0f * (FLOAT)(dr.right - dr.left) / (FLOAT)rt_w;
		vcb.dst_rect[3] = -2.0f * (FLOAT)(dr.bottom - dr.top) / (FLOAT)rt_h;

		umd_zero(&pcb, sizeof(pcb));
		if (umd_is_yuv420(iv->res->format)) {
			fill_ycbcr_matrix(st, iv->res->format == DXGI_FORMAT_P010, &pcb);
			pcb.params[0] = 0.0f;
			pcb.params[1] = (vp->alpha_fill == D3D11_1DDI_VIDEO_PROCESSOR_ALPHA_FILL_MODE_OPAQUE) ? 1.0f :
					(st->has_alpha ? st->alpha : 1.0f);
			hr = create_srv_2d(dev, iv->res->inner, umd_yuv_plane_format(iv->res->format, FALSE),
					   iv->mip_slice, iv->first_array, iv->res->array_size, &srvs[0]);
			if (SUCCEEDED(hr))
				hr = create_srv_2d(dev, iv->res->inner_uv, umd_yuv_plane_format(iv->res->format, TRUE),
						   iv->mip_slice, iv->first_array, iv->res->array_size, &srvs[1]);
		} else {
			pcb.params[0] = 1.0f;
			pcb.params[1] = (vp->alpha_fill == D3D11_1DDI_VIDEO_PROCESSOR_ALPHA_FILL_MODE_OPAQUE) ? 1.0f : -1.0f;
			hr = create_srv_2d(dev, iv->res->inner, concrete_tex_format(iv->res->format),
					   iv->mip_slice, iv->first_array, iv->res->array_size, &srvs[2]);
		}
		if (SUCCEEDED(hr)) {
			ID3D11DeviceContext1_UpdateSubresource(dev->context_inner, (ID3D11Resource *)v->vs_cb, 0, NULL, &vcb, 0, 0);
			ID3D11DeviceContext1_UpdateSubresource(dev->context_inner, (ID3D11Resource *)v->ps_cb, 0, NULL, &pcb, 0, 0);
			ID3D11DeviceContext1_PSSetShaderResources(dev->context_inner, 0, 3, srvs);
			ID3D11DeviceContext1_Draw(dev->context_inner, 4, 0);
		}
		for (UINT s = 0; s < 3; s++)
			if (srvs[s]) ID3D11ShaderResourceView_Release(srvs[s]);
	}

	ID3D11DeviceContext1_VSSetShader(dev->context_inner, s_vs, NULL, 0);
	ID3D11DeviceContext1_PSSetShader(dev->context_inner, s_ps, NULL, 0);
	ID3D11DeviceContext1_GSSetShader(dev->context_inner, s_gs, NULL, 0);
	ID3D11DeviceContext1_HSSetShader(dev->context_inner, s_hs, NULL, 0);
	ID3D11DeviceContext1_DSSetShader(dev->context_inner, s_ds, NULL, 0);
	ID3D11DeviceContext1_IASetInputLayout(dev->context_inner, s_il);
	ID3D11DeviceContext1_IASetPrimitiveTopology(dev->context_inner, s_topo);
	ID3D11DeviceContext1_OMSetRenderTargets(dev->context_inner, 8, s_rtvs, s_dsv);
	ID3D11DeviceContext1_PSSetShaderResources(dev->context_inner, 0, 3, s_srvs);
	ID3D11DeviceContext1_PSSetSamplers(dev->context_inner, 0, 1, &s_samp);
	ID3D11DeviceContext1_VSSetConstantBuffers(dev->context_inner, 0, 1, &s_vs_cb);
	ID3D11DeviceContext1_PSSetConstantBuffers(dev->context_inner, 0, 1, &s_ps_cb);
	ID3D11DeviceContext1_RSSetState(dev->context_inner, s_rs);
	ID3D11DeviceContext1_RSSetViewports(dev->context_inner, s_nvp, s_vps);
	ID3D11DeviceContext1_RSSetScissorRects(dev->context_inner, s_nsc, s_scs);
	ID3D11DeviceContext1_OMSetDepthStencilState(dev->context_inner, s_dss, s_sten);
	ID3D11DeviceContext1_OMSetBlendState(dev->context_inner, s_bs, s_bf, s_mask);

	if (s_vs) ID3D11VertexShader_Release(s_vs);
	if (s_ps) ID3D11PixelShader_Release(s_ps);
	if (s_gs) ID3D11GeometryShader_Release(s_gs);
	if (s_hs) ID3D11HullShader_Release(s_hs);
	if (s_ds) ID3D11DomainShader_Release(s_ds);
	if (s_il) ID3D11InputLayout_Release(s_il);
	for (i = 0; i < 8; i++) if (s_rtvs[i]) ID3D11RenderTargetView_Release(s_rtvs[i]);
	if (s_dsv) ID3D11DepthStencilView_Release(s_dsv);
	for (i = 0; i < 3; i++) if (s_srvs[i]) ID3D11ShaderResourceView_Release(s_srvs[i]);
	if (s_samp) ID3D11SamplerState_Release(s_samp);
	if (s_vs_cb) ID3D11Buffer_Release(s_vs_cb);
	if (s_ps_cb) ID3D11Buffer_Release(s_ps_cb);
	if (s_rs) ID3D11RasterizerState_Release(s_rs);
	if (s_dss) ID3D11DepthStencilState_Release(s_dss);
	if (s_bs) ID3D11BlendState_Release(s_bs);
	ID3D11RenderTargetView_Release(rtv);
	umd_unlock(dev);
	return hr;
}

static void APIENTRY vp_check_conversion(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSORENUM henum,
					   D3DWDDM2_0DDI_CHECK_VIDEO_PROCESSOR_FORMAT_CONVERSION *conv)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(henum);
	if (conv)
		conv->Supported = vp_conversion_supported(conv->InputFormat, conv->InputColorSpace,
							  conv->OutputFormat, conv->OutputColorSpace);
}

static void APIENTRY vp_set_out_cs1(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp, D3DDDI_COLOR_SPACE_TYPE cs)
{
	struct umd_vp *vp = hvp.pDrvPrivate;

	UNREFERENCED_PARAMETER(h);
	if (vp) {
		vp->has_out_cs1 = TRUE;
		vp->out_cs1 = cs;
	}
}

static void APIENTRY vp_set_stream_cs1(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
				       UINT idx, D3DDDI_COLOR_SPACE_TYPE cs)
{
	struct umd_vp *vp = hvp.pDrvPrivate;
	enum vp_matrix mat = VP_MATRIX_BT709;
	BOOL full = FALSE;

	UNREFERENCED_PARAMETER(h);
	if (!vp || idx >= VP_MAX_STREAMS) return;
	vp->streams[idx].has_color_space = TRUE;
	umd_zero(&vp->streams[idx].color_space, sizeof(vp->streams[idx].color_space));
	vp_stream_color_space1(cs, &mat, &full);
	vp->streams[idx].matrix = mat;
	vp->streams[idx].full_range = full;
	vp->streams[idx].color_space.YCbCr_Matrix = mat != VP_MATRIX_BT601 ? 1 : 0;
	vp->streams[idx].color_space.Nominal_Range = full
		? D3D11_1DDI_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255
		: D3D11_1DDI_VIDEO_PROCESSOR_NOMINAL_RANGE_16_235;
}

static void fill_vp_common(D3D11_1DDI_VIDEODEVICEFUNCS *f)
{
	f->pfnCalcPrivateVideoProcessorEnumSize = vp_calc_enum_size;
	f->pfnCreateVideoProcessorEnum = vp_create_enum;
	f->pfnDestroyVideoProcessorEnum = vp_destroy_enum;
	f->pfnCheckVideoProcessorFormat = vp_check_format;
	f->pfnGetVideoProcessorCaps = vp_get_caps;
	f->pfnGetVideoProcessorRateConversionCaps = vp_get_rate_caps;
	f->pfnGetVideoProcessorCustomRate = vp_get_custom_rate;
	f->pfnGetVideoProcessorFilterRange = vp_get_filter_range;
	f->pfnCalcPrivateVideoProcessorSize = vp_calc_size;
	f->pfnCreateVideoProcessor = vp_create;
	f->pfnDestroyVideoProcessor = vp_destroy;
	f->pfnVideoProcessorSetOutputTargetRect = vp_set_target_rect;
	f->pfnVideoProcessorSetOutputBackgroundColor = vp_set_bg_color;
	f->pfnVideoProcessorSetOutputColorSpace = vp_set_out_cs;
	f->pfnVideoProcessorSetOutputAlphaFillMode = vp_set_out_alpha;
	f->pfnVideoProcessorSetStreamColorSpace = vp_set_stream_cs;
	f->pfnVideoProcessorSetStreamSourceRect = vp_set_stream_src_rect;
	f->pfnVideoProcessorSetStreamDestRect = vp_set_stream_dst_rect;
	f->pfnVideoProcessorSetStreamAlpha = vp_set_stream_alpha;
	f->pfnVideoProcessorSetStreamRotation = vp_set_stream_rotation;
	f->pfnVideoProcessorBlt = vp_blt;
	f->pfnCalcPrivateVideoProcessorInputViewSize = vp_calc_iv_size;
	f->pfnCreateVideoProcessorInputView = vp_create_iv;
	f->pfnDestroyVideoProcessorInputView = vp_destroy_iv;
	f->pfnCalcPrivateVideoProcessorOutputViewSize = vp_calc_ov_size;
	f->pfnCreateVideoProcessorOutputView = vp_create_ov;
	f->pfnDestroyVideoProcessorOutputView = vp_destroy_ov;
}

static HRESULT APIENTRY retrieve_sub_object(D3D10DDI_HDEVICE device, UINT32 id, SIZE_T in_bytes, void *in,
					    SIZE_T out_bytes, void *out)
{
	UMD_DEVICE *dev = umd_device(device);

	UNREFERENCED_PARAMETER(out_bytes); UNREFERENCED_PARAMETER(out);
	umd_log("video: retrieve_sub_object", id);
	if (!dev || !dev->inner || !dev->context_inner)
		return E_NOTIMPL;
	if (id == D3D11_1DDI_VIDEO_FUNCTIONS) {
		D3D11_1DDI_VIDEO_INPUT *vin = in;
		if (!vin || in_bytes < sizeof(*vin) || !vin->p11VideoDeviceFuncs)
			return E_INVALIDARG;
		umd_video_fill_stubs(vin->p11VideoDeviceFuncs);
		umd_decoder_fill(vin->p11VideoDeviceFuncs, NULL);
		fill_vp_common(vin->p11VideoDeviceFuncs);
		return S_OK;
	}
	if (id == D3DWDDM2_0DDI_VIDEO_FUNCTIONS) {
		D3DWDDM2_0DDI_VIDEO_INPUT *vin = in;
		D3DWDDM2_0DDI_VIDEODEVICEFUNCS *f20;
		if (!vin || in_bytes < sizeof(*vin) || !vin->pWDDM2_0VideoDeviceFuncs)
			return E_INVALIDARG;
		f20 = vin->pWDDM2_0VideoDeviceFuncs;
		umd_video_fill_wddm2_0_stubs(f20);
		umd_decoder_fill((D3D11_1DDI_VIDEODEVICEFUNCS *)f20, f20);
		fill_vp_common((D3D11_1DDI_VIDEODEVICEFUNCS *)f20);
		f20->pfnCheckVideoProcessorFormatConversion = vp_check_conversion;
		f20->pfnVideoProcessorSetOutputColorSpace1 = vp_set_out_cs1;
		f20->pfnVideoProcessorSetStreamColorSpace1 = vp_set_stream_cs1;
		return S_OK;
	}
	return E_NOTIMPL;
}

void umd_video_destroy(UMD_DEVICE *dev)
{
	struct umd_video_state *vs = dev ? dev->video : NULL;
	if (!vs) return;
	if (vs->vs) ID3D11VertexShader_Release(vs->vs);
	if (vs->ps) ID3D11PixelShader_Release(vs->ps);
	if (vs->sampler) ID3D11SamplerState_Release(vs->sampler);
	if (vs->rs) ID3D11RasterizerState_Release(vs->rs);
	if (vs->dss) ID3D11DepthStencilState_Release(vs->dss);
	if (vs->bs) ID3D11BlendState_Release(vs->bs);
	if (vs->vs_cb) ID3D11Buffer_Release(vs->vs_cb);
	if (vs->ps_cb) ID3D11Buffer_Release(vs->ps_cb);
	umd_free(vs);
	dev->video = NULL;
}

void umd_video_init(D3D10DDIARG_CREATEDEVICE *args)
{
	if (args->ppfnRetrieveSubObject)
		*args->ppfnRetrieveSubObject = retrieve_sub_object;
}
