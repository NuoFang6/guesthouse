// SPDX-License-Identifier: MIT
//
// Stubs and unused setters for D3D11_1DDI_VIDEODEVICEFUNCS (crypto,
// authenticated channel, and optional VideoProcessor metadata setters).

#include "umd_inner.h"

static HRESULT APIENTRY vp_decoder_extension(D3D10DDI_HDEVICE h, D3D11_1DDI_HDECODE hd,
					     const D3D11_1DDIARG_VIDEODECODEREXTENSION *ext)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hd); UNREFERENCED_PARAMETER(ext);
	return E_NOTIMPL;
}

static HRESULT APIENTRY vp_decoder_get_handle(D3D10DDI_HDEVICE h, D3D11_1DDI_HDECODE hd, HANDLE *out)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hd);
	umd_log("DXVA get handle", 0);
	if (out) *out = NULL;
	return E_NOTIMPL;
}

static void APIENTRY vp_set_out_constriction(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp, BOOL e, SIZE sz)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hvp); UNREFERENCED_PARAMETER(e); UNREFERENCED_PARAMETER(sz);
}

static void APIENTRY vp_set_out_stereo(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp, BOOL e)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hvp); UNREFERENCED_PARAMETER(e);
}

static HRESULT APIENTRY vp_set_out_ext(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
				       const GUID *g, UINT sz, void *d)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hvp); UNREFERENCED_PARAMETER(g); UNREFERENCED_PARAMETER(sz); UNREFERENCED_PARAMETER(d);
	return S_OK;
}

static HRESULT APIENTRY vp_get_out_ext(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
				       const GUID *g, UINT sz, void *d)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hvp); UNREFERENCED_PARAMETER(g); UNREFERENCED_PARAMETER(sz); UNREFERENCED_PARAMETER(d);
	return E_NOTIMPL;
}

static void APIENTRY vp_set_stream_frame_fmt(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
					     UINT idx, D3D11_1DDI_VIDEO_FRAME_FORMAT fmt)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hvp); UNREFERENCED_PARAMETER(idx); UNREFERENCED_PARAMETER(fmt);
}

static void APIENTRY vp_set_stream_rate(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
					UINT idx, D3D11_1DDI_VIDEO_PROCESSOR_OUTPUT_RATE rate,
					BOOL repeat, const DXGI_RATIONAL *custom)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hvp); UNREFERENCED_PARAMETER(idx);
	UNREFERENCED_PARAMETER(rate); UNREFERENCED_PARAMETER(repeat); UNREFERENCED_PARAMETER(custom);
}

static void APIENTRY vp_set_stream_palette(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
					   UINT idx, UINT count, const UINT *entries)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hvp); UNREFERENCED_PARAMETER(idx); UNREFERENCED_PARAMETER(count); UNREFERENCED_PARAMETER(entries);
}

static void APIENTRY vp_set_stream_par(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
				       UINT idx, BOOL e, const DXGI_RATIONAL *sr, const DXGI_RATIONAL *dr)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hvp); UNREFERENCED_PARAMETER(idx); UNREFERENCED_PARAMETER(e); UNREFERENCED_PARAMETER(sr); UNREFERENCED_PARAMETER(dr);
}

static void APIENTRY vp_set_stream_luma(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
					UINT idx, BOOL e, FLOAT lo, FLOAT hi)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hvp); UNREFERENCED_PARAMETER(idx); UNREFERENCED_PARAMETER(e); UNREFERENCED_PARAMETER(lo); UNREFERENCED_PARAMETER(hi);
}

static void APIENTRY vp_set_stream_stereo(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
					  UINT idx, BOOL e, D3D11_1DDI_VIDEO_PROCESSOR_STEREO_FORMAT fmt,
					  BOOL lw, BOOL bw, D3D11_1DDI_VIDEO_PROCESSOR_STEREO_FLIP_MODE flip, int mono)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hvp); UNREFERENCED_PARAMETER(idx); UNREFERENCED_PARAMETER(e);
	UNREFERENCED_PARAMETER(fmt); UNREFERENCED_PARAMETER(lw); UNREFERENCED_PARAMETER(bw); UNREFERENCED_PARAMETER(flip); UNREFERENCED_PARAMETER(mono);
}

static void APIENTRY vp_set_stream_auto(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp, UINT idx, BOOL e)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hvp); UNREFERENCED_PARAMETER(idx); UNREFERENCED_PARAMETER(e);
}

static void APIENTRY vp_set_stream_filter(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
					  UINT idx, D3D11_1DDI_VIDEO_PROCESSOR_FILTER f, BOOL e, int level)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hvp); UNREFERENCED_PARAMETER(idx); UNREFERENCED_PARAMETER(f); UNREFERENCED_PARAMETER(e); UNREFERENCED_PARAMETER(level);
}

static HRESULT APIENTRY vp_set_stream_ext(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
					  UINT idx, const GUID *g, UINT sz, void *d)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hvp); UNREFERENCED_PARAMETER(idx); UNREFERENCED_PARAMETER(g); UNREFERENCED_PARAMETER(sz); UNREFERENCED_PARAMETER(d);
	return S_OK;
}

static HRESULT APIENTRY vp_get_stream_ext(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
					  UINT idx, const GUID *g, UINT sz, void *d)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hvp); UNREFERENCED_PARAMETER(idx); UNREFERENCED_PARAMETER(g); UNREFERENCED_PARAMETER(sz); UNREFERENCED_PARAMETER(d);
	return E_NOTIMPL;
}

static void APIENTRY vp_iv_hazard(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSORINPUTVIEW hiv, D3D10DDI_HRESOURCE r)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hiv); UNREFERENCED_PARAMETER(r);
}

static HRESULT APIENTRY vp_get_cp_caps(D3D10DDI_HDEVICE h, const GUID *c, const GUID *p,
				       D3D11_1DDI_VIDEO_CONTENT_PROTECTION_CAPS *out)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(c); UNREFERENCED_PARAMETER(p);
	if (out) umd_zero(out, sizeof(*out));
	return E_NOTIMPL;
}

static HRESULT APIENTRY vp_get_key_exch(D3D10DDI_HDEVICE h, const GUID *c, const GUID *p, UINT i, GUID *out)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(c); UNREFERENCED_PARAMETER(p); UNREFERENCED_PARAMETER(i);
	if (out) umd_zero(out, sizeof(*out));
	return E_NOTIMPL;
}

static SIZE_T APIENTRY vp_calc_crypto_size(D3D10DDI_HDEVICE h, const D3D11_1DDIARG_CREATECRYPTOSESSION *d)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(d);
	return 64;
}

static HRESULT APIENTRY vp_create_crypto(D3D10DDI_HDEVICE h, const D3D11_1DDIARG_CREATECRYPTOSESSION *d,
					 D3D11_1DDI_HCRYPTOSESSION hs, D3D11_1DDI_HRTCRYPTOSESSION hrt)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(d); UNREFERENCED_PARAMETER(hs); UNREFERENCED_PARAMETER(hrt);
	return E_NOTIMPL;
}

static void APIENTRY vp_destroy_crypto(D3D10DDI_HDEVICE h, D3D11_1DDI_HCRYPTOSESSION hs)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hs);
}

static void APIENTRY vp_get_cert_size(D3D10DDI_HDEVICE h, const D3D11_1DDI_CERTIFICATE_INFO *info, UINT *sz)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(info);
	if (sz) *sz = 0;
}

static void APIENTRY vp_get_cert(D3D10DDI_HDEVICE h, const D3D11_1DDI_CERTIFICATE_INFO *info, UINT sz, BYTE *buf)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(info); UNREFERENCED_PARAMETER(sz); UNREFERENCED_PARAMETER(buf);
}

static HRESULT APIENTRY vp_neg_crypto(D3D10DDI_HDEVICE h, D3D11_1DDI_HCRYPTOSESSION hs, UINT sz, BYTE *d)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hs); UNREFERENCED_PARAMETER(sz); UNREFERENCED_PARAMETER(d);
	return E_NOTIMPL;
}

static void APIENTRY vp_enc_blt(D3D10DDI_HDEVICE h, D3D11_1DDI_HCRYPTOSESSION hs, D3D10DDI_HRESOURCE s,
				D3D10DDI_HRESOURCE d, UINT ivs, const void *iv)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hs); UNREFERENCED_PARAMETER(s); UNREFERENCED_PARAMETER(d); UNREFERENCED_PARAMETER(ivs); UNREFERENCED_PARAMETER(iv);
}

static void APIENTRY vp_dec_blt(D3D10DDI_HDEVICE h, D3D11_1DDI_HCRYPTOSESSION hs, D3D10DDI_HRESOURCE s,
				D3D10DDI_HRESOURCE d, const D3D11_1DDI_ENCRYPTED_BLOCK_INFO *ebi,
				UINT cks, const void *ck, UINT ivs, const void *iv)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hs); UNREFERENCED_PARAMETER(s); UNREFERENCED_PARAMETER(d);
	UNREFERENCED_PARAMETER(ebi); UNREFERENCED_PARAMETER(cks); UNREFERENCED_PARAMETER(ck); UNREFERENCED_PARAMETER(ivs); UNREFERENCED_PARAMETER(iv);
}

static void APIENTRY vp_start_refresh(D3D10DDI_HDEVICE h, D3D11_1DDI_HCRYPTOSESSION hs, UINT sz, void *rnd)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hs); UNREFERENCED_PARAMETER(sz); UNREFERENCED_PARAMETER(rnd);
}

static void APIENTRY vp_finish_refresh(D3D10DDI_HDEVICE h, D3D11_1DDI_HCRYPTOSESSION hs)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hs);
}

static void APIENTRY vp_get_enc_key(D3D10DDI_HDEVICE h, D3D11_1DDI_HCRYPTOSESSION hs, UINT sz, void *k)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hs); UNREFERENCED_PARAMETER(sz); UNREFERENCED_PARAMETER(k);
}

static SIZE_T APIENTRY vp_calc_auth_size(D3D10DDI_HDEVICE h, const D3D11_1DDIARG_CREATEAUTHENTICATEDCHANNEL *d)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(d);
	return 64;
}

static HRESULT APIENTRY vp_create_auth(D3D10DDI_HDEVICE h, D3D11_1DDIARG_CREATEAUTHENTICATEDCHANNEL *d,
				       D3D11_1DDI_HAUTHCHANNEL ha, D3D11_1DDI_HRTAUTHCHANNEL hrt)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(d); UNREFERENCED_PARAMETER(ha); UNREFERENCED_PARAMETER(hrt);
	return E_NOTIMPL;
}

static void APIENTRY vp_destroy_auth(D3D10DDI_HDEVICE h, D3D11_1DDI_HAUTHCHANNEL ha)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(ha);
}

static HRESULT APIENTRY vp_neg_auth(D3D10DDI_HDEVICE h, D3D11_1DDI_HAUTHCHANNEL ha, UINT sz, void *d)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(ha); UNREFERENCED_PARAMETER(sz); UNREFERENCED_PARAMETER(d);
	return E_NOTIMPL;
}

static HRESULT APIENTRY vp_query_auth(D3D10DDI_HDEVICE h, D3D11_1DDI_HAUTHCHANNEL ha, UINT isz, const void *in,
				      UINT osz, void *out)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(ha); UNREFERENCED_PARAMETER(isz); UNREFERENCED_PARAMETER(in); UNREFERENCED_PARAMETER(osz); UNREFERENCED_PARAMETER(out);
	return E_NOTIMPL;
}

static HRESULT APIENTRY vp_cfg_auth(D3D10DDI_HDEVICE h, D3D11_1DDI_HAUTHCHANNEL ha, UINT isz, const void *in,
				    D3D11_1DDI_AUTHENTICATED_CONFIGURE_OUTPUT *out)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(ha); UNREFERENCED_PARAMETER(isz); UNREFERENCED_PARAMETER(in);
	if (out) umd_zero(out, sizeof(*out));
	return E_NOTIMPL;
}

static HRESULT APIENTRY vp_crypto_get_handle(D3D10DDI_HDEVICE h, D3D11_1DDI_HCRYPTOSESSION hs, HANDLE *out)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hs);
	if (out) *out = NULL;
	return E_NOTIMPL;
}

static void APIENTRY vp_get_capture_handle(D3D10DDI_HDEVICE h, D3D11_1DDI_GETCAPTUREHANDLEDATA *d)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(d);
}

void umd_video_fill_stubs(D3D11_1DDI_VIDEODEVICEFUNCS *f);
void umd_video_fill_wddm2_0_stubs(D3DWDDM2_0DDI_VIDEODEVICEFUNCS *f);

static HRESULT APIENTRY vp_get_hw_key(D3D10DDI_HDEVICE h, D3D11_1DDI_HCRYPTOSESSION cs,
				      UINT sz, const void *in, UINT64 *out)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(cs); UNREFERENCED_PARAMETER(sz); UNREFERENCED_PARAMETER(in);
	if (out) *out = 0;
	return E_NOTIMPL;
}

static void APIENTRY vp_check_cs_status(D3D10DDI_HDEVICE h, D3D11_1DDI_HCRYPTOSESSION cs,
					D3DWDDM2_0DDI_CRYPTO_SESSION_STATUS *st)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(cs);
	if (st) *st = D3DWDDM2_0DDI_CRYPTO_SESSION_STATUS_OK;
}

static HRESULT APIENTRY vp_enable_downsample(D3D10DDI_HDEVICE h, D3D11_1DDI_HDECODE hd,
					     D3DDDI_COLOR_SPACE_TYPE ics, const D3D11_1DDI_VIDEO_DECODER_DESC *od,
					     D3DDDI_COLOR_SPACE_TYPE ocs, UINT refs)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hd); UNREFERENCED_PARAMETER(ics);
	UNREFERENCED_PARAMETER(od); UNREFERENCED_PARAMETER(ocs); UNREFERENCED_PARAMETER(refs);
	return E_NOTIMPL;
}

static HRESULT APIENTRY vp_update_downsample(D3D10DDI_HDEVICE h, D3D11_1DDI_HDECODE hd,
					     const D3D11_1DDI_VIDEO_DECODER_DESC *od, D3DDDI_COLOR_SPACE_TYPE ocs)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hd); UNREFERENCED_PARAMETER(od); UNREFERENCED_PARAMETER(ocs);
	return E_NOTIMPL;
}

static void APIENTRY vp_set_stream_mirror(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
					  UINT idx, BOOL e, BOOL fh, BOOL fv)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hvp); UNREFERENCED_PARAMETER(idx);
	UNREFERENCED_PARAMETER(e); UNREFERENCED_PARAMETER(fh); UNREFERENCED_PARAMETER(fv);
}

static void APIENTRY vp_set_out_shader_usage(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp, BOOL u)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hvp); UNREFERENCED_PARAMETER(u);
}

static HRESULT APIENTRY vp_get_behavior_hints(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEOPROCESSOR hvp,
					      UINT w, UINT hgt, DXGI_FORMAT fmt, UINT sc,
					      const D3DWDDM2_0DDI_VIDEO_PROCESSOR_STREAM_BEHAVIOR_HINT *st,
					      UINT *hints)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(hvp); UNREFERENCED_PARAMETER(w);
	UNREFERENCED_PARAMETER(hgt); UNREFERENCED_PARAMETER(fmt); UNREFERENCED_PARAMETER(sc); UNREFERENCED_PARAMETER(st);
	if (hints) *hints = 0;
	return S_OK;
}

static void APIENTRY vp_get_cs_priv_size(D3D10DDI_HDEVICE h, const GUID *ct, const GUID *dp, const GUID *ke,
					 UINT *in_sz, UINT *out_sz)
{
	UNREFERENCED_PARAMETER(h); UNREFERENCED_PARAMETER(ct); UNREFERENCED_PARAMETER(dp); UNREFERENCED_PARAMETER(ke);
	if (in_sz) *in_sz = 0;
	if (out_sz) *out_sz = 0;
}

void umd_video_fill_wddm2_0_stubs(D3DWDDM2_0DDI_VIDEODEVICEFUNCS *f)
{
	umd_video_fill_stubs((D3D11_1DDI_VIDEODEVICEFUNCS *)f);
	f->pfnGetDataForNewHardwareKey = vp_get_hw_key;
	f->pfnCheckCryptoSessionStatus = vp_check_cs_status;
	f->pfnVideoDecoderEnableDownsampling = vp_enable_downsample;
	f->pfnVideoDecoderUpdateDownsampling = vp_update_downsample;
	f->pfnVideoProcessorSetStreamMirror = vp_set_stream_mirror;
	f->pfnVideoProcessorSetOutputShaderUsage = vp_set_out_shader_usage;
	f->pfnVideoProcessorGetBehaviorHints = vp_get_behavior_hints;
	f->pfnGetCryptoSessionPrivateDataSize = vp_get_cs_priv_size;
}

void umd_video_fill_stubs(D3D11_1DDI_VIDEODEVICEFUNCS *f)
{
	f->pfnVideoDecoderExtension = vp_decoder_extension;
	f->pfnVideoProcessorSetOutputConstriction = vp_set_out_constriction;
	f->pfnVideoProcessorSetOutputStereoMode = vp_set_out_stereo;
	f->pfnVideoProcessorSetOutputExtension = vp_set_out_ext;
	f->pfnVideoProcessorGetOutputExtension = vp_get_out_ext;
	f->pfnVideoProcessorSetStreamFrameFormat = vp_set_stream_frame_fmt;
	f->pfnVideoProcessorSetStreamOutputRate = vp_set_stream_rate;
	f->pfnVideoProcessorSetStreamPalette = vp_set_stream_palette;
	f->pfnVideoProcessorSetStreamPixelAspectRatio = vp_set_stream_par;
	f->pfnVideoProcessorSetStreamLumaKey = vp_set_stream_luma;
	f->pfnVideoProcessorSetStreamStereoFormat = vp_set_stream_stereo;
	f->pfnVideoProcessorSetStreamAutoProcessingMode = vp_set_stream_auto;
	f->pfnVideoProcessorSetStreamFilter = vp_set_stream_filter;
	f->pfnVideoProcessorSetStreamExtension = vp_set_stream_ext;
	f->pfnVideoProcessorGetStreamExtension = vp_get_stream_ext;
	f->pfnVideoProcessorInputViewReadAfterWriteHazard = vp_iv_hazard;
	f->pfnGetContentProtectionCaps = vp_get_cp_caps;
	f->pfnGetCryptoKeyExchangeType = vp_get_key_exch;
	f->pfnCalcPrivateCryptoSessionSize = vp_calc_crypto_size;
	f->pfnCreateCryptoSession = vp_create_crypto;
	f->pfnDestroyCryptoSession = vp_destroy_crypto;
	f->pfnGetCertificateSize = vp_get_cert_size;
	f->pfnGetCertificate = vp_get_cert;
	f->pfnNegotiateCryptoSessionKeyExchange = vp_neg_crypto;
	f->pfnEncryptionBlt = vp_enc_blt;
	f->pfnDecryptionBlt = vp_dec_blt;
	f->pfnStartSessionKeyRefresh = vp_start_refresh;
	f->pfnFinishSessionKeyRefresh = vp_finish_refresh;
	f->pfnGetEncryptionBltKey = vp_get_enc_key;
	f->pfnCalcPrivateAuthenticatedChannelSize = vp_calc_auth_size;
	f->pfnCreateAuthenticatedChannel = vp_create_auth;
	f->pfnDestroyAuthenticatedChannel = vp_destroy_auth;
	f->pfnNegotiateAuthenticatedChannelKeyExchange = vp_neg_auth;
	f->pfnQueryAuthenticatedChannel = vp_query_auth;
	f->pfnConfigureAuthenticatedChannel = vp_cfg_auth;
	f->pfnVideoDecoderGetHandle = vp_decoder_get_handle;
	f->pfnCryptoSessionGetHandle = vp_crypto_get_handle;
	f->pfnGetCaptureHandle = vp_get_capture_handle;
}
