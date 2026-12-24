// SPDX-License-Identifier: MIT
// D3D11.1 and WDDM 2.0 decode in submission order.
#include "umd_inner.h"
#include <initguid.h>
#include <dxva.h>
#include "dxva_vp9.h"
#include "video_queue.h"

static void *resize_bytes(void *buf, size_t size)
{
	return buf ? HeapReAlloc(GetProcessHeap(), 0, buf, size) : umd_alloc(size);
}

#define BS_REALLOC resize_bytes
#define BS_FREE umd_free
#include "dxva_av1.h"
#include "dxva_hevc.h"

#define PROFILE_8BIT 1u
#define PROFILE_10BIT 2u
#define VIDEO_STATUS_DEVICE_BUSY 0x80000011u

struct decoder_profile {
	const GUID *guid;
	UINT codec, depths, picture_bytes, slice_bytes, matrix_bytes;
};

static const struct decoder_profile profiles[] = {
	{ &DXVA_ModeAV1_VLD_Profile0, VDEC_CODEC_AV1, PROFILE_8BIT | PROFILE_10BIT,
	  sizeof(DXVA_PicParams_AV1), DXVA_AV1_TILES * sizeof(DXVA_Tile_AV1), 0 },
	{ &DXVA_ModeVP9_VLD_Profile0, VDEC_CODEC_VP9, PROFILE_8BIT,
	  sizeof(DXVA_PicParams_VP9), sizeof(DXVA_Slice_VPx_Short), 0 },
	{ &DXVA_ModeVP9_VLD_10bit_Profile2, VDEC_CODEC_VP9, PROFILE_10BIT,
	  sizeof(DXVA_PicParams_VP9), sizeof(DXVA_Slice_VPx_Short), 0 },
	{ &DXVA_ModeH264_E, VDEC_CODEC_H264, PROFILE_8BIT,
	  sizeof(DXVA_PicParams_H264), DXVA_MAX_SLICES * sizeof(DXVA_Slice_H264_Short), sizeof(DXVA_Qmatrix_H264) },
	{ &DXVA_ModeHEVC_VLD_Main, VDEC_CODEC_HEVC, PROFILE_8BIT,
	  sizeof(DXVA_PicParams_HEVC), DXVA_MAX_SLICES * sizeof(DXVA_Slice_HEVC_Short), sizeof(DXVA_Qmatrix_HEVC) },
	{ &DXVA_ModeHEVC_VLD_Main10, VDEC_CODEC_HEVC, PROFILE_10BIT,
	  sizeof(DXVA_PicParams_HEVC), DXVA_MAX_SLICES * sizeof(DXVA_Slice_HEVC_Short), sizeof(DXVA_Qmatrix_HEVC) },
};

static UINT profile_mask(const struct decoder_profile *p)
{
	UINT bits = 0;
	if (p->depths & PROFILE_8BIT) bits |= VIDEO_BIT(p->codec);
	if (p->depths & PROFILE_10BIT) bits |= VIDEO_BIT_10(p->codec);
	return bits;
}

static UINT profile_depth_bit(const struct decoder_profile *p, DXGI_FORMAT fmt)
{
	if (fmt == DXGI_FORMAT_NV12 && (p->depths & PROFILE_8BIT)) return VIDEO_BIT(p->codec);
	if (fmt == DXGI_FORMAT_P010 && (p->depths & PROFILE_10BIT)) return VIDEO_BIT_10(p->codec);
	return 0;
}

static DXGI_FORMAT decoder_plane_format(DXGI_FORMAT format, UINT plane)
{
	return umd_yuv_plane_format(format, plane != 0);
}

static D3D11_BOX decoder_plane_box(UINT w, UINT h, UINT target_w, UINT target_h, UINT plane)
{
	UINT cw = min(w, target_w), ch = min(h, target_h);
	return (D3D11_BOX){ 0, 0, 0, (cw + plane) >> plane, (ch + plane) >> plane, 1 };
}

static UINT decoder_frame_bytes(DXGI_FORMAT format, UINT w, UINT h)
{
	return video_bytes(w, h, format == DXGI_FORMAT_P010);
}

static const D3D11_1DDI_VIDEO_DECODER_BUFFER_TYPE types[] = {
	D3D11_1DDI_VIDEO_DECODER_BUFFER_PICTURE_PARAMETERS,
	D3D11_1DDI_VIDEO_DECODER_BUFFER_SLICE_CONTROL,
	D3D11_1DDI_VIDEO_DECODER_BUFFER_BITSTREAM,
	D3D11_1DDI_VIDEO_DECODER_BUFFER_INVERSE_QUANTIZATION_MATRIX,
};

static UINT buffer_count(const struct decoder_profile *p)
{
	return p ? (p->matrix_bytes ? 4 : 3) : 0;
}

struct message {
	struct ruxnwddm_escape_header header;
	struct video_request q;
};

struct decoder_buffer {
	BYTE *data;
	UINT size;
};

struct video_staging {
	ID3D11Resource *planes[2];
	struct video_staging *next;
	BOOL queued;	// mapped for a job
};

// A burst of AV1 has five pictures. Leave room for the copies before it.
#define DECODER_JOBS 8

struct decode_job {
	struct video_job base;
	UMD_RESOURCE target;		// holds both inner textures
	UINT slice;
	struct video_staging *pair;
	struct video_target map;
	BOOL targeted;			// the miniport may write to the pair
	UINT w, h, bytes;		// bytes 0: the picture is in the pair
	BYTE *frame;
	UINT len;
	BYTE au[];
};

struct decoder {
	UMD_DEVICE *dev;
	const struct decoder_profile *profile;
	DXGI_FORMAT format;
	BOOL ten_bit;
	UINT w, h, coded_w, coded_h, token;
	struct message *msg;
	struct decoder_buffer buffers[ARRAYSIZE(types)];
	UMD_RESOURCE target;
	UINT slice;
	BOOL submitted, failed;
	void *volatile frame;		// a buffer for packed pictures, when no job has it
	BOOL gpu;
	UINT next, gpu_frames, byte_frames;
	struct video_staging *staging[DECODER_JOBS];
	struct dxva_av1 *av1;
	struct video_queue queue;	// its thread uses msg while a job is out
	struct decoder *sibling;
};

static BOOL run_job(void *owner, struct video_job *base);
static void settle(struct decoder *d);

static BOOL same(const GUID *a, const GUID *b)
{
	return a && b && !__builtin_memcmp(a, b, sizeof(*a));
}

static BOOL send_request(UMD_DEVICE *dev, struct message *msg, UINT bytes)
{
	D3DDDICB_ESCAPE esc = {0};
	if (!dev->kt || !dev->kt->pfnEscapeCb) return FALSE;
	msg->header = (struct ruxnwddm_escape_header){
		RUXNWDDM_ESCAPE_MAGIC, RUXNWDDM_ESCAPE_VERSION, RUXNWDDM_ESCAPE_VIDEO, ~0u
	};
	esc.hDevice = dev->runtime.handle;
	esc.pPrivateDriverData = msg;
	esc.PrivateDriverDataSize = sizeof(*msg) + bytes;
	HRESULT hr = dev->kt->pfnEscapeCb(dev->adapter->runtime.handle, &esc);
	if (SUCCEEDED(hr) && msg->header.status == VIDEO_STATUS_DEVICE_BUSY)
		return FALSE;
	if (FAILED(hr) || msg->header.status) {
		InterlockedExchange64(&dev->decoder_profiles, 0);
		umd_log("video escape failed", ((ULONG64)(ULONG)hr << 32) | msg->header.status);
		return FALSE;
	}
	return TRUE;
}

UINT umd_decoder_profiles(UMD_DEVICE *dev, BOOL refresh)
{
	if (!dev || !dev->inner) return 0;
	// Share one probe across a burst of format checks, including misses.
	// A new enumeration always refreshes, even on an existing device.
	ULONG64 cached = InterlockedCompareExchange64(&dev->decoder_profiles, 0, 0);
	if (!refresh && GetTickCount64() < (cached >> 16)) return (UINT)(cached & 0xffffu);
	struct message msg = { .q.op = VIDEO_PROBE };
	BOOL ok = send_request(dev, &msg, 0);
	if (!ok && msg.header.status == VIDEO_STATUS_DEVICE_BUSY)
		return (UINT)(cached & 0xffffu);
	UINT mask = ok ? msg.q.codec : 0;
	UINT supported = 0;
	for (UINT i = 0; i < ARRAYSIZE(profiles); i++) supported |= profile_mask(&profiles[i]);
	mask &= supported;
	// AV1 alone can be left out, for a comparison with software decoding.
	char av1[2];
	if (GetEnvironmentVariableA("RUXNUMD_DXVA_AV1", av1, sizeof(av1)) == 1 && av1[0] == '0')
		mask &= ~(VIDEO_BIT(VDEC_CODEC_AV1) | VIDEO_BIT_10(VDEC_CODEC_AV1));
	InterlockedExchange64(&dev->decoder_profiles, ((GetTickCount64() + 1000) << 16) | (mask & 0xffffu));
	return mask;
}

static const struct decoder_profile *lookup_profile(UMD_DEVICE *dev, const GUID *guid)
{
	UINT mask = umd_decoder_profiles(dev, FALSE);
	for (UINT i = 0; i < ARRAYSIZE(profiles); i++)
		if ((mask & profile_mask(&profiles[i])) && same(guid, profiles[i].guid)) return &profiles[i];
	return NULL;
}

static const struct decoder_profile *lookup_format(UMD_DEVICE *dev, const GUID *guid, DXGI_FORMAT fmt)
{
	UINT mask = umd_decoder_profiles(dev, FALSE);
	for (UINT i = 0; i < ARRAYSIZE(profiles); i++)
		if ((mask & profile_depth_bit(&profiles[i], fmt)) && same(guid, profiles[i].guid)) return &profiles[i];
	return NULL;
}

static UINT coded_size(const struct decoder_profile *p, UINT dimension)
{
	if (p->codec == VDEC_CODEC_H264) return (dimension + 15u) & ~15u;
	if (p->codec == VDEC_CODEC_HEVC) return (dimension + 63u) & ~63u;
	return dimension;
}

static BOOL supports_size(const struct decoder_profile *p, UINT w, UINT h)
{
	return p && video_size(w, h) && video_size(coded_size(p, w), coded_size(p, h));
}

static const struct decoder_profile *configuration(UMD_DEVICE *dev, const D3D11_1DDI_VIDEO_DECODER_DESC *d)
{
	if (!d) return NULL;
	const struct decoder_profile *p = lookup_format(dev, &d->Guid, d->OutputFormat);
	return supports_size(p, d->SampleWidth, d->SampleHeight) ? p : NULL;
}

static void APIENTRY profile_count(D3D10DDI_HDEVICE h, UINT *count)
{
	UINT mask = umd_decoder_profiles(umd_device(h), TRUE), n = 0;
	for (UINT i = 0; i < ARRAYSIZE(profiles); i++) n += !!(mask & profile_mask(&profiles[i]));
	if (count) *count = n;
	umd_log("DXVA profile count", n);
}

static void APIENTRY profile_at(D3D10DDI_HDEVICE h, UINT idx, GUID *guid)
{
	UINT mask = umd_decoder_profiles(umd_device(h), FALSE);
	if (!guid) return;
	for (UINT i = 0; i < ARRAYSIZE(profiles); i++) {
		if ((mask & profile_mask(&profiles[i])) && !idx--) {
			*guid = *profiles[i].guid;
			umd_log("DXVA profile", guid->Data1);
			return;
		}
	}
	umd_zero(guid, sizeof(*guid));
}

static void APIENTRY check_format(D3D10DDI_HDEVICE h, const GUID *guid, DXGI_FORMAT fmt, BOOL *supported)
{
	if (supported) *supported = lookup_format(umd_device(h), guid, fmt) != NULL;
}

static void APIENTRY config_count(D3D10DDI_HDEVICE h, const D3D11_1DDI_VIDEO_DECODER_DESC *d, UINT *count)
{
	if (count) *count = configuration(umd_device(h), d) != NULL;
	if (d && count) umd_logf("DXVA configs %x %ux%u format %u count %u", d->Guid.Data1, d->SampleWidth,
				  d->SampleHeight, d->OutputFormat, *count);
}

static void APIENTRY get_config(D3D10DDI_HDEVICE h, const D3D11_1DDI_VIDEO_DECODER_DESC *d, UINT idx,
				D3D11_1DDI_VIDEO_DECODER_CONFIG *cfg)
{
	if (!cfg) return;
	umd_zero(cfg, sizeof(*cfg));
	if (idx || !configuration(umd_device(h), d)) return;
	cfg->guidConfigBitstreamEncryption = DXVA_NoEncrypt;
	cfg->guidConfigMBcontrolEncryption = DXVA_NoEncrypt;
	cfg->guidConfigResidDiffEncryption = DXVA_NoEncrypt;
	cfg->ConfigBitstreamRaw = same(&d->Guid, &DXVA_ModeH264_E) ? 2 : 1;
	cfg->ConfigMinRenderTargetBuffCount = 16;
	umd_logf("DXVA config %u raw %u", idx, cfg->ConfigBitstreamRaw);
}

static void APIENTRY query_caps(D3D10DDI_HDEVICE h, D3DWDDM2_0DDI_VIDEO_CAPABILITY_QUERY query,
				UINT size, void *data)
{
	umd_logf("DXVA caps query %u bytes %u", query, size);
	if (!data) return;
	if (query == D3DWDDM2_0DDI_VIDEO_CAPABILITY_QUERY_DECODER_CAPS) {
		D3DWDDM2_0DDI_VIDEO_CAPABILITY_DECODER_CAPS *c = data;
		if (size < sizeof(*c)) return;
		c->Caps = supports_size(lookup_profile(umd_device(h), &c->DecodeProfile), c->SampleWidth, c->SampleHeight) &&
			  (!c->pCryptoType || same(c->pCryptoType, &DXVA_NoEncrypt))
			? 0 : D3DWDDM2_0DDI_VIDEO_DECODER_CAP_UNSUPPORTED;
	} else if (query == D3DWDDM2_0DDI_VIDEO_CAPABILITY_QUERY_DECODER_DOWNSAMPLING &&
		   size >= sizeof(D3DWDDM2_0DDI_VIDEO_CAPABILITY_DECODER_DOWNSAMPLING)) {
		D3DWDDM2_0DDI_VIDEO_CAPABILITY_DECODER_DOWNSAMPLING *c = data;
		c->Supported = c->RealTime = FALSE;
	}
}

static void APIENTRY type_count(D3D10DDI_HDEVICE h, const D3D11_1DDI_VIDEO_DECODER_DESC *d, UINT *count)
{
	if (count) *count = buffer_count(configuration(umd_device(h), d));
	if (count) umd_log("DXVA buffer count", *count);
}

static UINT buffer_size(const struct decoder_profile *p, UINT idx)
{
	return idx == 0 ? p->picture_bytes : idx == 1 ? p->slice_bytes : idx == 2 ? VDEC_MAX_AU : p->matrix_bytes;
}

static void APIENTRY buffer_info(D3D10DDI_HDEVICE h, const D3D11_1DDI_VIDEO_DECODER_DESC *d, UINT idx,
				  D3D11_1DDI_VIDEO_DECODER_BUFFER_INFO *info)
{
	const struct decoder_profile *p = configuration(umd_device(h), d);
	if (!info) return;
	umd_zero(info, sizeof(*info));
	if (idx >= buffer_count(p)) return;
	info->Type = types[idx];
	info->Size = buffer_size(p, idx);
	// Windows maps each buffer with WRITE_DISCARD. PLAYBACK_NORMAL
	// fails with E_UNEXPECTED before the first resource is created.
	info->Usage = D3D10_DDI_USAGE_DYNAMIC;
	umd_logf("DXVA info %u type %u bytes %u usage %u", idx, info->Type, info->Size, info->Usage);
}

static SIZE_T APIENTRY view_size(D3D10DDI_HDEVICE h, const D3D11_1DDIARG_CREATEVIDEODECODEROUTPUTVIEW *d)
{
	(void)h; (void)d;
	umd_log("DXVA output view size", sizeof(struct umd_video_view));
	return sizeof(struct umd_video_view);
}

static HRESULT APIENTRY create_view(D3D10DDI_HDEVICE h, const D3D11_1DDIARG_CREATEVIDEODECODEROUTPUTVIEW *d,
				    D3D11_1DDI_HVIDEODECODEROUTPUTVIEW hv, D3D11_1DDI_HRTVIDEODECODEROUTPUTVIEW rt)
{
	(void)rt;
	struct umd_video_view *v = hv.pDrvPrivate;
	UMD_RESOURCE *r = d ? d->hDrvResource.pDrvPrivate : NULL;
	if (d && r) umd_logf("DXVA view first %u count %u bind %x", d->FirstArraySlice, d->ArraySize, r->bind);
	if (!v || !r || !r->inner || !r->inner_uv || !(r->bind & D3D11_DDI_BIND_DECODER) ||
	    !umd_is_yuv420(r->format) || d->FirstArraySlice >= r->array_size || d->ArraySize != 1 ||
	    d->MipSlice || r->mip_levels != 1 || r->samples != 1) return E_INVALIDARG;
	const struct decoder_profile *p = lookup_format(umd_device(h), &d->DecodeProfile, (DXGI_FORMAT)r->format);
	if (!p) return E_INVALIDARG;
	*v = (struct umd_video_view){ r, 0, d->FirstArraySlice, 1, p->codec };
	return S_OK;
}

static void APIENTRY destroy_view(D3D10DDI_HDEVICE h, D3D11_1DDI_HVIDEODECODEROUTPUTVIEW hv)
{
	(void)h; (void)hv;
}

static BOOL start(struct decoder *d)
{
	char bytes[4];
	d->msg->q = (struct video_request){
		.op = VIDEO_OPEN,
		.codec = d->profile->codec | (d->ten_bit ? VIDEO_CODEC_10BIT : 0u),
		.width = d->coded_w,
		.height = d->coded_h,
	};
	if (!GetEnvironmentVariableA("RUXNUMD_DXVA_BYTES", bytes, sizeof(bytes))) d->msg->q.offset = VIDEO_GPU;
	if (!send_request(d->dev, d->msg, 0)) return FALSE;
	d->token = d->msg->q.token;
	d->gpu = d->msg->q.total == VIDEO_GPU;
	umd_log("DXVA negotiated IOSurface", d->gpu);
	return d->token != 0;
}

static void stop(struct decoder *d)
{
	settle(d);
	d->failed = FALSE;
	if (d->av1) av1_forget(&d->av1->state);
	if (!d->token) return;
	d->msg->q = (struct video_request){ .op = VIDEO_CLOSE, .token = d->token };
	send_request(d->dev, d->msg, 0);
	d->token = 0;
}

static SIZE_T APIENTRY decoder_size(D3D10DDI_HDEVICE h, const D3D11_1DDIARG_CREATEVIDEODECODER *args)
{
	(void)h; (void)args;
	umd_log("DXVA private size", sizeof(struct decoder));
	return sizeof(struct decoder);
}

static HRESULT APIENTRY create_decoder(D3D10DDI_HDEVICE h, const D3D11_1DDIARG_CREATEVIDEODECODER *args,
				       D3D11_1DDI_HDECODE hd, D3D11_1DDI_HRTDECODE rt)
{
	(void)rt;
	struct decoder *d = hd.pDrvPrivate;
	D3D11_1DDI_VIDEO_DECODER_CONFIG cfg;
	umd_log("DXVA create", args ? args->Desc.Guid.Data1 : 0);
	if (!d || !args) return E_INVALIDARG;
	umd_zero(d, sizeof(*d));
	d->dev = umd_device(h);
	d->profile = configuration(d->dev, &args->Desc);
	get_config(h, &args->Desc, 0, &cfg);
	if (!d->profile || __builtin_memcmp(&cfg, &args->Config, sizeof(cfg))) {
		umd_log("DXVA unexpected config", args->Config.ConfigBitstreamRaw);
		return E_INVALIDARG;
	}
	d->format = args->Desc.OutputFormat;
	d->ten_bit = d->format == DXGI_FORMAT_P010;
	d->w = args->Desc.SampleWidth;
	d->h = args->Desc.SampleHeight;
	d->coded_w = coded_size(d->profile, d->w);
	d->coded_h = coded_size(d->profile, d->h);
	d->msg = umd_alloc(sizeof(*d->msg) + VIDEO_CHUNK);
	if (!d->msg) return E_OUTOFMEMORY;
	if (start(d)) {
		char sync[4];
		umd_log("DXVA opened codec", d->profile->codec | (d->ten_bit ? VIDEO_CODEC_10BIT : 0u));
		video_queue_start(&d->queue, d, run_job,
				  !GetEnvironmentVariableA("RUXNUMD_DXVA_SYNC", sync, sizeof(sync)));
		umd_lock(d->dev);
		d->sibling = d->dev->decoders;
		d->dev->decoders = d;
		umd_unlock(d->dev);
		return S_OK;
	}
	umd_log("DXVA open failed", d->profile->codec);
	umd_free(d->msg);
	d->msg = NULL;
	return E_FAIL;
}

static void finish_frame(struct decoder *d)
{
	for (UINT i = 0; i < ARRAYSIZE(types); i++) {
		umd_free(d->buffers[i].data);
		d->buffers[i] = (struct decoder_buffer){0};
	}
	if (d->target.inner) {
		ID3D11Resource_Release(d->target.inner);
		ID3D11Resource_Release(d->target.inner_uv);
		d->target.inner = d->target.inner_uv = NULL;
	}
	d->submitted = FALSE;
}

static void release_staging(struct video_staging *pair)
{
	for (UINT i = 0; i < 2; ++i)
		if (pair->planes[i]) ID3D11Resource_Release(pair->planes[i]);
	umd_free(pair);
}

// Winemetal can recycle a shared slab range as soon as the resource
// dies, even across D3D devices. Keep failed PUT destinations alive
// until a kernel-ring probe after those PUTs confirms no writer remains.
static SRWLOCK retired_lock = SRWLOCK_INIT;
static struct video_staging *retired;
static BOOL checking_retired;

static void retire_staging(struct decoder *d, struct video_staging *pair)
{
	static volatile LONG dll_pinned;
	for (UINT i = 0; i < ARRAYSIZE(d->staging); ++i)
		if (d->staging[i] == pair) d->staging[i] = NULL;
	// The runtime unloads this DLL with its last device and would take the
	// list along. winemetal.dll stays loaded and has its own kernel device,
	// so a later decoder can still release the pair.
	if (!InterlockedCompareExchange(&dll_pinned, 0, 0)) {
		HMODULE self = NULL;
		if (GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
				       (LPCWSTR)(void *)release_staging, &self)) {
			InterlockedExchange(&dll_pinned, 1);
		} else {
			umd_log("DXVA pin DLL failed", GetLastError());
			d->gpu = FALSE;
		}
	}
	AcquireSRWLockExclusive(&retired_lock);
	pair->next = retired;
	retired = pair;
	ReleaseSRWLockExclusive(&retired_lock);
	umd_log("DXVA held staging after failed PUT", 1);
}

static BOOL collect_staging(UMD_DEVICE *dev)
{
	AcquireSRWLockExclusive(&retired_lock);
	struct video_staging *list = retired;
	if (!list || checking_retired) {
		ReleaseSRWLockExclusive(&retired_lock);
		return !list;
	}
	checking_retired = TRUE;
	ReleaseSRWLockExclusive(&retired_lock);

	struct message m = { .q.op = VIDEO_IDLE };
	BOOL idle = send_request(dev, &m, 0);
	AcquireSRWLockExclusive(&retired_lock);
	if (idle) {
		// New failures may have been prepended during the escape.
		struct video_staging **link = &retired;
		while (*link != list) link = &(*link)->next;
		*link = NULL;
	}
	checking_retired = FALSE;
	BOOL ready = !retired;
	ReleaseSRWLockExclusive(&retired_lock);
	while (idle && list) {
		struct video_staging *next = list->next;
		release_staging(list);
		umd_log("DXVA released staging after fence", 1);
		list = next;
	}
	return ready;
}

static void APIENTRY destroy_decoder(D3D10DDI_HDEVICE h, D3D11_1DDI_HDECODE hd)
{
	(void)h;
	struct decoder *d = hd.pDrvPrivate;
	if (!d) return;
	umd_log("DXVA destroy", 0);
	finish_frame(d);
	stop(d);
	video_queue_end(&d->queue);
	umd_lock(d->dev);
	for (struct decoder **link = (struct decoder **)&d->dev->decoders; *link; link = &(*link)->sibling)
		if (*link == d) {
			*link = d->sibling;
			break;
		}
	umd_unlock(d->dev);
	umd_logf("DXVA pictures GPU %u bytes %u", d->gpu_frames, d->byte_frames);
	collect_staging(d->dev);
	for (UINT i = 0; i < ARRAYSIZE(d->staging); ++i)
		if (d->staging[i]) release_staging(d->staging[i]);
	umd_free(d->av1);
	umd_free(d->frame);
	umd_free(d->msg);
}

static HRESULT APIENTRY begin_frame(D3D10DDI_HDEVICE h, D3D11_1DDI_HDECODE hd,
				    const D3D11_1DDIARG_VIDEODECODERBEGINFRAME *bf)
{
	struct decoder *d = hd.pDrvPrivate;
	umd_log("DXVA begin", 0);
	struct umd_video_view *v = bf ? bf->hOutputView.pDrvPrivate : NULL;
	if (!d || d->dev != umd_device(h) || d->target.inner || !v || !v->res ||
	    v->codec != d->profile->codec || v->res->format != (UINT)d->format ||
	    bf->ContentKeySize || bf->pContentKey ||
	    v->res->width < d->w || v->res->height < d->h) return E_INVALIDARG;
	if (!d->token && !start(d)) return E_FAIL;
	d->slice = v->first_array;
	d->target.format = v->res->format;
	d->target.width = v->res->width;
	d->target.height = v->res->height;
	d->target.inner = v->res->inner;
	d->target.inner_uv = v->res->inner_uv;
	ID3D11Resource_AddRef(d->target.inner);
	ID3D11Resource_AddRef(d->target.inner_uv);
	return S_OK;
}

static void APIENTRY end_frame(D3D10DDI_HDEVICE h, D3D11_1DDI_HDECODE hd)
{
	struct decoder *d = hd.pDrvPrivate;
	if (!d || d->dev != umd_device(h) || !d->target.inner) return;
	umd_log("DXVA end", d->submitted);
	if (!d->submitted) stop(d);
	finish_frame(d);
}

static HRESULT try_staging(struct decoder *d, struct video_staging *pair, struct video_target *target)
{
	UMD_DEVICE *dev = d->dev;
	HRESULT hr = S_OK;
	for (UINT i = 0; i < 2; ++i) {
		if (!pair->planes[i]) {
			D3D11_TEXTURE2D_DESC desc = {
				.Width = (d->coded_w + i) >> i, .Height = (d->coded_h + i) >> i,
				.MipLevels = 1, .ArraySize = 1, .Format = decoder_plane_format(d->format, i),
				.SampleDesc.Count = 1, .Usage = D3D11_USAGE_STAGING, .CPUAccessFlags = D3D11_CPU_ACCESS_WRITE,
			};
			umd_inner_clear_failures();
			hr = umd_inner_checked(ID3D11Device1_CreateTexture2D(dev->inner, &desc, NULL,
				(ID3D11Texture2D **)&pair->planes[i]), (void **)&pair->planes[i]);
		}
		D3D11_MAPPED_SUBRESOURCE map = {0};
		if (SUCCEEDED(hr))
			hr = ID3D11DeviceContext1_Map(dev->context_inner, pair->planes[i], 0,
				D3D11_MAP_WRITE, D3D11_MAP_FLAG_DO_NOT_WAIT, &map);
		if (FAILED(hr)) {
			if (i) ID3D11DeviceContext1_Unmap(dev->context_inner, pair->planes[0], 0);
			return hr;
		}
		target->address[i] = (ULONG_PTR)map.pData;
		target->pitch[i] = map.RowPitch;
	}
	return S_OK;
}

static void unmap_staging(UMD_DEVICE *dev, const struct decode_job *job, BOOL copy)
{
	for (UINT i = 0; i < 2; ++i) {
		ID3D11DeviceContext1_Unmap(dev->context_inner, job->pair->planes[i], 0);
		if (copy) {
			D3D11_BOX box = decoder_plane_box(job->w, job->h, job->target.width, job->target.height, i);
			ID3D11DeviceContext1_CopySubresourceRegion1(dev->context_inner,
				i ? job->target.inner_uv : job->target.inner, job->slice, 0, 0, 0,
				job->pair->planes[i], 0, &box, 0);
		}
	}
}

// Puts the oldest picture into its texture, in the order of submission and
// on the caller's thread, the only one to use the context. Under umd_lock.
static BOOL settle_one(struct decoder *d, BOOL wait)
{
	UMD_DEVICE *dev = d->dev;
	struct decode_job *job = (struct decode_job *)video_queue_take(&d->queue, wait);
	if (!job) return FALSE;
	BOOL ok = job->base.ok;
	dev->settling = TRUE;
	if (job->pair) {
		unmap_staging(dev, job, ok && !job->bytes);
		job->pair->queued = FALSE;
		if (!ok && job->targeted) retire_staging(d, job->pair);
	}
	if (ok && job->bytes) umd_nv12_decoded(dev, &job->target, job->slice, job->frame, job->w, job->h);
	dev->settling = FALSE;
	if (ok && job->bytes) d->byte_frames++;
	else if (ok) d->gpu_frames++;
	else d->failed = TRUE;
	if (job->frame && InterlockedCompareExchangePointer(&d->frame, job->frame, NULL)) umd_free(job->frame);
	ID3D11Resource_Release(job->target.inner);
	ID3D11Resource_Release(job->target.inner_uv);
	umd_free(job);
	return TRUE;
}

static void settle(struct decoder *d)
{
	umd_lock(d->dev);
	while (settle_one(d, TRUE)) { }
	umd_unlock(d->dev);
}

// The pictures up to the last one submitted for this slice.
static void settle_slice(struct decoder *d, const UMD_RESOURCE *r, UINT slice)
{
	UINT n = 0, upto = 0;
	for (struct video_job *j = d->queue.first; j; j = j->next) {
		const struct decode_job *job = (const struct decode_job *)j;
		++n;
		if (!r || (job->target.inner == r->inner && (slice == UMD_ALL_SLICES || slice == job->slice)))
			upto = n;
	}
	while (upto--) settle_one(d, TRUE);
}

// Before anything reads or writes a decoded texture. Under umd_lock.
void umd_decoder_ready(UMD_DEVICE *dev, const UMD_RESOURCE *r, UINT slice)
{
	if (dev->settling) return;
	for (struct decoder *d = dev->decoders; d; d = d->sibling) settle_slice(d, r, slice);
}

// Map only after DXMT has finished reading both planes. A burst can
// fill the ring before the next present submits the preceding copies.
static struct video_staging *map_staging(struct decoder *d, struct video_target *target)
{
	HRESULT hr = E_OUTOFMEMORY;
	for (UINT pass = 0; pass < 2; ++pass) {
		BOOL busy = FALSE;
		for (UINT j = 0; j < ARRAYSIZE(d->staging); ++j) {
			UINT i = d->next;
			d->next = (i + 1) % ARRAYSIZE(d->staging);
			struct video_staging **slot = &d->staging[i];
			if (!*slot) *slot = umd_alloc(sizeof(**slot));
			if (!*slot || (*slot)->queued) continue;
			hr = try_staging(d, *slot, target);
			if (SUCCEEDED(hr)) {
				(*slot)->queued = TRUE;
				return *slot;
			}
			if (hr == DXGI_ERROR_WAS_STILL_DRAWING) busy = TRUE;
		}
		if (!busy || pass) break;
		ID3D11DeviceContext1_Flush(d->dev->context_inner);
	}
	umd_log("DXVA staging unavailable", (UINT)hr);
	return NULL;
}

// On the decoder's thread. No use of the inner context in here.
static BOOL run_job(void *owner, struct video_job *base)
{
	struct decoder *d = owner;
	struct decode_job *job = (struct decode_job *)base;
	struct message *m = d->msg;
	if (job->pair) {
		m->q = (struct video_request){ .op = VIDEO_TARGET, .token = d->token };
		umd_copy(m + 1, &job->map, sizeof(job->map));
		if (!send_request(d->dev, m, sizeof(job->map))) return FALSE;
		job->targeted = TRUE;
	}
	for (UINT at = 0; at < job->len;) {
		UINT take = min(VIDEO_CHUNK, job->len - at);
		m->q = (struct video_request){ .op = VIDEO_PUT, .token = d->token, .total = job->len, .offset = at };
		umd_copy(m + 1, job->au + at, take);
		if (!send_request(d->dev, m, take)) return FALSE;
		at += take;
	}
	job->w = m->q.width;
	job->h = m->q.height;
	UINT bytes = m->q.total;
	if (!job->w || !job->h || job->w > d->coded_w || job->h > d->coded_h) return FALSE;
	umd_log("DXVA GPU copy", job->pair && !bytes);
	if (job->pair && !bytes) return TRUE;
	if (!bytes || bytes != decoder_frame_bytes(d->format, job->w, job->h)) return FALSE;
	job->bytes = bytes;
	job->frame = InterlockedExchangePointer(&d->frame, NULL);
	if (!job->frame) job->frame = umd_alloc(decoder_frame_bytes(d->format, d->coded_w, d->coded_h));
	if (!job->frame) return FALSE;
	for (UINT at = 0; at < bytes;) {
		UINT take = min(VIDEO_CHUNK, bytes - at);
		m->q = (struct video_request){ .op = VIDEO_GET, .token = d->token, .total = bytes, .offset = at };
		if (!send_request(d->dev, m, take)) return FALSE;
		umd_copy(job->frame + at, m + 1, take);
		at += take;
	}
	return TRUE;
}

// Hands the picture to the decoder's thread. Edge decodes and presents on
// one thread and submits up to five AV1 pictures at once, so waiting here
// delays the pictures it shows. A picture that comes as bytes is waited for,
// so that only one such buffer goes round. One that fails ends the next
// submit, and its slice keeps what was in it.
static BOOL decode(struct decoder *d, const BYTE *au, UINT len)
{
	UMD_DEVICE *dev = d->dev;
	if (!len || len > VDEC_MAX_AU) return FALSE;
	struct decode_job *job = umd_alloc(sizeof(*job) + len);
	if (!job) return FALSE;
	umd_zero(job, sizeof(*job));
	umd_copy(job->au, au, len);
	job->len = len;
	job->slice = d->slice;
	job->target.format = d->target.format;
	job->target.width = d->target.width;
	job->target.height = d->target.height;
	job->target.inner = d->target.inner;
	job->target.inner_uv = d->target.inner_uv;
	BOOL staging = d->gpu && collect_staging(dev);
	// Not umd_lock, which can wait for every picture.
	EnterCriticalSection(&dev->lock);
	while (settle_one(d, d->queue.count >= DECODER_JOBS)) { }
	// Another decoder's older picture for this slice goes in first.
	for (struct decoder *other = dev->decoders; other; other = other->sibling)
		if (other != d) settle_slice(other, &d->target, d->slice);
	BOOL ok = !d->failed;
	if (ok) {
		ID3D11Resource_AddRef(job->target.inner);
		ID3D11Resource_AddRef(job->target.inner_uv);
		if (staging) job->pair = map_staging(d, &job->map);
		video_queue_push(&d->queue, &job->base);
		if (!job->pair) while (settle_one(d, TRUE)) { }
		ok = !d->failed;
	} else {
		umd_free(job);
	}
	umd_unlock(dev);
	return ok;
}

static BOOL picture(struct decoder *d)
{
	const BYTE *unit;
	UINT len;
	struct decoder_buffer *b = d->buffers;
	if (d->profile->codec == VDEC_CODEC_VP9)
		return b[0].size == sizeof(DXVA_PicParams_VP9) && b[1].size == sizeof(DXVA_Slice_VPx_Short) &&
		       dxva_vp9((void *)b[0].data, (void *)b[1].data, b[2].data, b[2].size, d->w, d->h,
				d->ten_bit ? 1 : 0, &unit, &len) &&
		       decode(d, unit, len);
	if (b[0].size != d->profile->picture_bytes ||
	    (b[3].data && b[3].size != d->profile->matrix_bytes)) return FALSE;
	struct bs_writer au = {0};
	BOOL ok = FALSE;
	if (d->profile->codec == VDEC_CODEC_H264 && !d->ten_bit && b[3].data &&
	    !(b[1].size % sizeof(DXVA_Slice_H264_Short)))
		ok = dxva_h264_build(&au, (void *)b[0].data, (void *)b[3].data, (void *)b[1].data,
				     b[1].size / sizeof(DXVA_Slice_H264_Short), b[2].data, b[2].size,
				     d->coded_w, d->coded_h);
	if (d->profile->codec == VDEC_CODEC_HEVC && !(b[1].size % sizeof(DXVA_Slice_HEVC_Short)))
		ok = dxva_hevc_build(&au, (void *)b[0].data, (void *)b[3].data, (void *)b[1].data,
				     b[1].size / sizeof(DXVA_Slice_HEVC_Short), b[2].data, b[2].size,
				     d->coded_w, d->coded_h, d->ten_bit != 0);
	if (d->profile->codec == VDEC_CODEC_AV1 && !(b[1].size % sizeof(DXVA_Tile_AV1))) {
		if (!d->av1) d->av1 = umd_alloc(sizeof(*d->av1));
		if (!d->av1) return FALSE;
		ok = dxva_av1_build(d->av1, &au, (void *)b[0].data, (void *)b[1].data,
				    b[1].size / sizeof(DXVA_Tile_AV1), b[2].data, b[2].size,
				    d->w, d->h, d->ten_bit != 0);
	}
	ok = ok && decode(d, au.buf, (UINT)au.len);
	bs_free(&au);
	return ok;
}

// Submissions can be split. Snapshot each range before the runtime can
// reuse the mapped buffer. Submit returns an HRESULT, EndFrame is void.
static HRESULT submit(UMD_DEVICE *dev, struct decoder *d, UINT n,
		      const D3D11_1DDI_VIDEO_DECODER_BUFFER_DESC *old,
		      const D3DWDDM2_0DDI_VIDEO_DECODER_BUFFER_DESC1 *newer)
{
	if (!d || dev != d->dev || !d->target.inner || d->submitted || !n || n > buffer_count(d->profile) ||
	    (!old && !newer)) return E_INVALIDARG;
	for (UINT i = 0; i < n; i++) {
		UMD_RESOURCE *r = old ? old[i].hResource.pDrvPrivate : newer[i].hResource.pDrvPrivate;
		UINT offset = old ? old[i].DataOffset : newer[i].DataOffset;
		UINT size = old ? old[i].DataSize : newer[i].DataSize;
		UINT type = old ? old[i].BufferType : newer[i].BufferType;
		umd_logf("DXVA submit%u type %u offset %u bytes %u bind %x", !!newer, type, offset, size, r ? r->bind : 0);
		UINT idx = 0;
		while (idx < ARRAYSIZE(types) && (UINT)types[idx] != type) ++idx;
		if (idx >= buffer_count(d->profile) || !r || !r->cpu || r->inner || !(r->bind & D3D11_DDI_BIND_DECODER) ||
		    (r->decoder_type && r->decoder_type != type) || !size || size > r->bytes ||
		    offset > r->bytes - size || size > buffer_size(d->profile, idx) || d->buffers[idx].data ||
		    (old ? old[i].IVSize || old[i].PartialEncryption : newer[i].IVSize || newer[i].SubSampleMappingCount))
			return E_INVALIDARG;
		d->buffers[idx].data = umd_alloc(size);
		if (!d->buffers[idx].data) return E_OUTOFMEMORY;
		d->buffers[idx].size = size;
		umd_copy(d->buffers[idx].data, (BYTE *)r->cpu + offset, size);
	}
	for (UINT i = 0; i < 3; i++)
		if (!d->buffers[i].data) return S_OK;
	if (d->profile->matrix_bytes && !d->buffers[3].data) {
		// HEVC clients omit the matrix when scaling lists are off.
		if (d->profile->codec != VDEC_CODEC_HEVC || d->buffers[0].size != sizeof(DXVA_PicParams_HEVC) ||
		    ((const DXVA_PicParams_HEVC *)d->buffers[0].data)->scaling_list_enabled_flag) return S_OK;
	}
	if (!picture(d)) {
		stop(d);
		return E_FAIL;
	}
	d->submitted = TRUE;
	return S_OK;
}

static HRESULT APIENTRY submit0(D3D10DDI_HDEVICE h, D3D11_1DDI_HDECODE hd, UINT n,
				const D3D11_1DDI_VIDEO_DECODER_BUFFER_DESC *b)
{
	return submit(umd_device(h), hd.pDrvPrivate, n, b, NULL);
}

static HRESULT APIENTRY submit1(D3D10DDI_HDEVICE h, D3D11_1DDI_HDECODE hd, UINT n,
				const D3DWDDM2_0DDI_VIDEO_DECODER_BUFFER_DESC1 *b)
{
	return submit(umd_device(h), hd.pDrvPrivate, n, NULL, b);
}

void umd_decoder_fill(D3D11_1DDI_VIDEODEVICEFUNCS *f, D3DWDDM2_0DDI_VIDEODEVICEFUNCS *f20)
{
	f->pfnGetVideoDecoderProfileCount = profile_count;
	f->pfnGetVideoDecoderProfile = profile_at;
	f->pfnCheckVideoDecoderFormat = check_format;
	f->pfnGetVideoDecoderConfigCount = config_count;
	f->pfnGetVideoDecoderConfig = get_config;
	f->pfnGetVideoDecoderBufferTypeCount = type_count;
	f->pfnGetVideoDecoderBufferInfo = buffer_info;
	f->pfnCalcPrivateVideoDecoderSize = decoder_size;
	f->pfnCreateVideoDecoder = create_decoder;
	f->pfnDestroyVideoDecoder = destroy_decoder;
	f->pfnCalcPrivateVideoDecoderOutputViewSize = view_size;
	f->pfnCreateVideoDecoderOutputView = create_view;
	f->pfnDestroyVideoDecoderOutputView = destroy_view;
	f->pfnVideoDecoderBeginFrame = begin_frame;
	f->pfnVideoDecoderEndFrame = end_frame;
	f->pfnVideoDecoderSubmitBuffers = submit0;
	if (f20) {
		f20->pfnVideoDecoderSubmitBuffers1 = submit1;
		f20->pfnQueryVideoCapabilities = query_caps;
	}
}
