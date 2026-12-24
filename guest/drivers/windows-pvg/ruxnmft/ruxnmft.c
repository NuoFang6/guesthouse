// SPDX-License-Identifier: MIT
#define COBJMACROS
#define INITGUID
#include <windows.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mftransform.h>
#include <mferror.h>
#include <stdlib.h>
#include <string.h>
#include "bitstream.h"
#include "colour.h"
#include "nv12.h"

struct vdec_conn;
typedef BOOL (*vdec_frame_cb)(void *ctx, uint32_t w, uint32_t h, uint64_t pts,
			      BYTE *nv12, uint32_t nv12_bytes);
struct vdec_conn *vdec_open(uint32_t codec, uint32_t width, uint32_t height,
			    const void *extradata, uint32_t extra_len);
BOOL vdec_probe(struct vdec_conn *c, uint32_t codec);
BOOL vdec_decode(struct vdec_conn *c, const void *au, uint32_t len, uint64_t pts, uint64_t dur,
		 vdec_frame_cb on_frame, void *ctx);
BOOL vdec_drain(struct vdec_conn *c, vdec_frame_cb on_frame, void *ctx);
BOOL vdec_flush(struct vdec_conn *c);
BOOL vdec_rejected(struct vdec_conn *c);
void vdec_close(struct vdec_conn *c);

// {9D7A2F10-6B22-4C11-8810-5255584E5601}
DEFINE_GUID(CLSID_RuxnVdecMft, 0x9d7a2f10, 0x6b22, 0x4c11, 0x88, 0x10, 0x52, 0x55, 0x58, 0x4e, 0x56, 0x01);

static volatile LONG g_dll_refs = 0;

struct decoded_frame {
	BYTE *data;
	uint32_t bytes;
	uint32_t w;
	uint32_t h;
	uint64_t pts;
	LONGLONG duration;
	struct mf_colour colour;
	BOOL discontinuity;
};

/* Input is taken while fewer than MAX_OUT_QUEUE frames wait. One input, or a drain, can bring up
 * to 17 frames at once when the Mac side keeps display order (up to 16 held back for reordering,
 * see mac/vdec), so the queue holds more than that beyond the limit and never drops a frame. */
#define MAX_OUT_QUEUE 8
#define OUT_QUEUE_CAP 32
/* Durations of the inputs whose frames have not come out yet, by sample time. */
#define MAX_PENDING 64

struct pending_input {
	BOOL valid;
	LONGLONG time;
	LONGLONG duration;
};

struct ruxn_mft {
	IMFTransform iface;
	volatile LONG refs;
	CRITICAL_SECTION lock;
	IMFMediaType *in_type;
	BYTE *header;
	UINT32 header_len;
	IMFMediaType *out_type;
	UINT64 out_size; /* negotiated MF_MT_FRAME_SIZE, independent of queued changes */
	struct mf_colour input_colour, colour, out_colour;
	struct video_sequence sequence;
	BYTE *unit;
	size_t capacity;
	BOOL started, need_clean;
	uint32_t codec;
	uint32_t width;
	uint32_t height;
	struct vdec_conn *conn;
	struct decoded_frame queue[OUT_QUEUE_CAP];
	uint32_t q_head;
	uint32_t q_count;
	struct pending_input pending[MAX_PENDING];
	uint32_t p_next;
	/* After MFT_MESSAGE_COMMAND_DRAIN: no input until every frame went out. */
	BOOL draining;
	BOOL discontinuity; /* first output after losing decoder references */
};

static inline struct ruxn_mft *mft_of(IMFTransform *p) { return (struct ruxn_mft *)p; }

static void free_queue(struct ruxn_mft *m)
{
	while (m->q_count > 0) {
		free(m->queue[m->q_head].data);
		m->queue[m->q_head].data = NULL;
		m->q_head = (m->q_head + 1) % OUT_QUEUE_CAP;
		m->q_count--;
	}
	memset(m->pending, 0, sizeof(m->pending));
	m->p_next = 0;
	m->draining = FALSE;
}

static void pending_add(struct ruxn_mft *m, LONGLONG time, LONGLONG duration)
{
	m->pending[m->p_next] = (struct pending_input){ TRUE, time, duration };
	m->p_next = (m->p_next + 1) % MAX_PENDING;
}

/* The duration its input had, 0 if none was given. */
static LONGLONG pending_take(struct ruxn_mft *m, LONGLONG time)
{
	for (uint32_t j = 0; j < MAX_PENDING; j++) {
		uint32_t i = (m->p_next + j) % MAX_PENDING;
		if (m->pending[i].valid && m->pending[i].time == time) {
			LONGLONG d = m->pending[i].duration;
			m->pending[i].valid = FALSE;
			return d;
		}
	}
	return 0;
}

static BOOL on_vdec_frame(void *ctx, uint32_t w, uint32_t h, uint64_t pts,
			  BYTE *nv12, uint32_t nv12_bytes)
{
	struct ruxn_mft *m = (struct ruxn_mft *)ctx;
	if (m->q_count >= OUT_QUEUE_CAP)
		return FALSE;
	uint32_t tail = (m->q_head + m->q_count) % OUT_QUEUE_CAP;
	m->queue[tail].data = nv12;
	m->queue[tail].bytes = nv12_bytes;
	m->queue[tail].w = w;
	m->queue[tail].h = h;
	m->queue[tail].pts = pts;
	m->queue[tail].duration = pending_take(m, (LONGLONG)pts);
	m->queue[tail].colour = m->colour;
	m->queue[tail].discontinuity = m->discontinuity;
	m->discontinuity = FALSE;
	/* A single DECODE can return both sides of a resolution change.
	 * Advertise only the geometry at the head of the output queue. */
	if (!m->q_count) {
		m->width = w;
		m->height = h;
	}
	m->q_count++;
	return TRUE;
}

static HRESULT STDMETHODCALLTYPE mft_qi(IMFTransform *This, REFIID riid, void **ppv)
{
	if (!ppv) return E_POINTER;
	if (IsEqualIID(riid, &IID_IUnknown) || IsEqualIID(riid, &IID_IMFTransform)) {
		*ppv = This;
		IMFTransform_AddRef(This);
		return S_OK;
	}
	*ppv = NULL;
	return E_NOINTERFACE;
}

static ULONG STDMETHODCALLTYPE mft_addref(IMFTransform *This)
{
	return (ULONG)InterlockedIncrement(&mft_of(This)->refs);
}

static ULONG STDMETHODCALLTYPE mft_release(IMFTransform *This)
{
	struct ruxn_mft *m = mft_of(This);
	ULONG r = (ULONG)InterlockedDecrement(&m->refs);
	if (r == 0) {
		free_queue(m);
		if (m->conn) vdec_close(m->conn);
		free(m->header);
		free(m->unit);
		if (m->in_type) IMFMediaType_Release(m->in_type);
		if (m->out_type) IMFMediaType_Release(m->out_type);
		DeleteCriticalSection(&m->lock);
		free(m);
		InterlockedDecrement(&g_dll_refs);
	}
	return r;
}

static HRESULT STDMETHODCALLTYPE mft_get_stream_limits(IMFTransform *T, DWORD *imin, DWORD *imax, DWORD *omin, DWORD *omax)
{
	(void)T;
	if (!imin || !imax || !omin || !omax) return E_POINTER;
	*imin = *imax = *omin = *omax = 1;
	return S_OK;
}

static HRESULT STDMETHODCALLTYPE mft_get_stream_count(IMFTransform *T, DWORD *in, DWORD *out)
{
	(void)T;
	if (!in || !out) return E_POINTER;
	*in = *out = 1;
	return S_OK;
}

static HRESULT STDMETHODCALLTYPE mft_get_stream_ids(IMFTransform *T, DWORD isz, DWORD *in, DWORD osz, DWORD *out)
{
	(void)T; (void)isz; (void)in; (void)osz; (void)out;
	return E_NOTIMPL;
}

static HRESULT STDMETHODCALLTYPE mft_get_in_info(IMFTransform *T, DWORD id, MFT_INPUT_STREAM_INFO *info)
{
	(void)T;
	if (id != 0) return MF_E_INVALIDSTREAMNUMBER;
	if (!info) return E_POINTER;
	memset(info, 0, sizeof(*info));
	info->dwFlags = MFT_INPUT_STREAM_WHOLE_SAMPLES | MFT_INPUT_STREAM_SINGLE_SAMPLE_PER_BUFFER;
	return S_OK;
}

static HRESULT STDMETHODCALLTYPE mft_get_out_info(IMFTransform *T, DWORD id, MFT_OUTPUT_STREAM_INFO *info)
{
	struct ruxn_mft *m = mft_of(T);
	if (id != 0) return MF_E_INVALIDSTREAMNUMBER;
	if (!info) return E_POINTER;
	memset(info, 0, sizeof(*info));
	info->dwFlags = MFT_OUTPUT_STREAM_WHOLE_SAMPLES | MFT_OUTPUT_STREAM_SINGLE_SAMPLE_PER_BUFFER;
	EnterCriticalSection(&m->lock);
	uint32_t w = m->width ? m->width : 640;
	uint32_t h = m->height ? m->height : 360;
	LeaveCriticalSection(&m->lock);
	info->cbSize = nv12_sample_bytes(w, h);
	info->cbAlignment = 16;
	return S_OK;
}

static HRESULT STDMETHODCALLTYPE mft_get_attrs(IMFTransform *T, IMFAttributes **a) { (void)T; (void)a; return E_NOTIMPL; }
static HRESULT STDMETHODCALLTYPE mft_get_in_attrs(IMFTransform *T, DWORD id, IMFAttributes **a) { (void)T; (void)id; (void)a; return E_NOTIMPL; }
static HRESULT STDMETHODCALLTYPE mft_get_out_attrs(IMFTransform *T, DWORD id, IMFAttributes **a) { (void)T; (void)id; (void)a; return E_NOTIMPL; }
static HRESULT STDMETHODCALLTYPE mft_del_in(IMFTransform *T, DWORD id) { (void)T; (void)id; return E_NOTIMPL; }
static HRESULT STDMETHODCALLTYPE mft_add_in(IMFTransform *T, DWORD n, DWORD *ids) { (void)T; (void)n; (void)ids; return E_NOTIMPL; }

static BOOL temporal(uint32_t codec)
{
	return codec == VDEC_CODEC_VP9 || codec == VDEC_CODEC_AV1;
}

/* OPEN checks both the hardware and the version of the helper. The port has only one owner. */
static BOOL available(struct ruxn_mft *m, uint32_t codec)
{
	if (m->conn) return m->codec == codec || vdec_probe(m->conn, codec);
	struct vdec_conn *c = vdec_open(codec, 0, 0, NULL, 0);
	if (!c) return FALSE;
	vdec_close(c);
	return TRUE;
}

static HRESULT STDMETHODCALLTYPE mft_get_in_avail(IMFTransform *T, DWORD id, DWORD idx, IMFMediaType **type)
{
	struct ruxn_mft *m = mft_of(T);
	if (id != 0) return MF_E_INVALIDSTREAMNUMBER;
	if (!type) return E_POINTER;
	if (idx > 3) return MF_E_NO_MORE_TYPES;
	const GUID *sub = idx == 0 ? &MFVideoFormat_H264 : &MFVideoFormat_HEVC;
	if (idx >= 2) {
		EnterCriticalSection(&m->lock);
		BOOL vp9 = available(m, VDEC_CODEC_VP9);
		if (vp9 && idx == 2) sub = &MFVideoFormat_VP90;
		else if (idx == (vp9 ? 3u : 2u) && available(m, VDEC_CODEC_AV1)) sub = &MFVideoFormat_AV1;
		else sub = NULL;
		LeaveCriticalSection(&m->lock);
		if (!sub) return MF_E_NO_MORE_TYPES;
	}
	IMFMediaType *mt = NULL;
	HRESULT hr = MFCreateMediaType(&mt);
	if (FAILED(hr)) return hr;
	IMFMediaType_SetGUID(mt, &MF_MT_MAJOR_TYPE, &MFMediaType_Video);
	IMFMediaType_SetGUID(mt, &MF_MT_SUBTYPE, sub);
	*type = mt;
	return S_OK;
}

static struct mf_colour next_colour(const struct ruxn_mft *m)
{
	return m->q_count ? m->queue[m->q_head].colour : m->colour;
}

static HRESULT STDMETHODCALLTYPE mft_get_out_avail(IMFTransform *T, DWORD id, DWORD idx, IMFMediaType **type)
{
	struct ruxn_mft *m = mft_of(T);
	if (id != 0) return MF_E_INVALIDSTREAMNUMBER;
	if (!type) return E_POINTER;
	if (idx > 0) return MF_E_NO_MORE_TYPES;
	IMFMediaType *mt = NULL;
	HRESULT hr = MFCreateMediaType(&mt);
	if (FAILED(hr)) return hr;
	IMFMediaType_SetGUID(mt, &MF_MT_MAJOR_TYPE, &MFMediaType_Video);
	IMFMediaType_SetGUID(mt, &MF_MT_SUBTYPE, &MFVideoFormat_NV12);
	IMFMediaType_SetUINT32(mt, &MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive);
	EnterCriticalSection(&m->lock);
	if (!m->in_type) {
		LeaveCriticalSection(&m->lock);
		IMFMediaType_Release(mt);
		return MF_E_TRANSFORM_TYPE_NOT_SET;
	}
	set_colour(mt, next_colour(m));
	UINT32 w = m->width ? m->width : 640, h = m->height ? m->height : 360;
	LeaveCriticalSection(&m->lock);
	IMFMediaType_SetUINT64(mt, &MF_MT_FRAME_SIZE, ((UINT64)w << 32) | h);
	IMFMediaType_SetUINT32(mt, &MF_MT_DEFAULT_STRIDE, nv12_stride(w));
	*type = mt;
	return S_OK;
}

/* H.264 and HEVC use Annex B start codes in both the samples and the media type. */
static BOOL valid_header(const BYTE *p, UINT32 len, uint32_t codec)
{
	unsigned counts[3] = {0};
	UINT32 start = 0;
	for (UINT32 i = 2; i <= len; ++i) {
		if (i < len && (p[i-2] || p[i-1] || p[i] != 1)) continue;
		UINT32 end = i == len ? len : i - 2;
		if (i < len && end > start && !p[end-1]) --end;
		if (start) {
			if (end <= start + (codec == VDEC_CODEC_H264 ? 1u : 2u)) return FALSE;
			unsigned kind = codec == VDEC_CODEC_H264 ? (p[start] & 31u) - 7u
								: ((p[start] >> 1) & 63u) - 32u;
			if (kind < (codec == VDEC_CODEC_H264 ? 2u : 3u) &&
			    (end - start > VDEC_PS_BYTES || ++counts[kind] > VDEC_PS_COUNT)) return FALSE;
		} else {
			while (end) if (p[--end]) return FALSE;
		}
		start = i + 1;
	}
	return counts[0] || counts[1] || counts[2];
}

static HRESULT sequence_header(IMFMediaType *type, uint32_t codec, BYTE **header, UINT32 *len,
			       struct video_sequence *seq)
{
	UINT32 size = 0;
	HRESULT hr = IMFMediaType_GetBlobSize(type, &MF_MT_MPEG_SEQUENCE_HEADER, &size);
	if (hr == MF_E_ATTRIBUTENOTFOUND) return S_OK;
	if (FAILED(hr) || size > VDEC_MAX_HEADER) return MF_E_INVALIDMEDIATYPE;
	if (!size) return S_OK;
	BYTE *p = malloc(size);
	if (!p) return E_OUTOFMEMORY;
	hr = IMFMediaType_GetBlob(type, &MF_MT_MPEG_SEQUENCE_HEADER, p, size, len);
	if (temporal(codec)) {
		/* These codecs have no OPEN payload. The sequence travels with each AV1 unit. */
		BOOL valid = SUCCEEDED(hr) && *len == size &&
			(codec == VDEC_CODEC_VP9 ? vp9_config(seq, p, size) : av1_header(seq, p, size));
		free(p);
		*len = 0;
		return valid ? S_OK : MF_E_INVALIDMEDIATYPE;
	}
	if (FAILED(hr) || *len != size || !valid_header(p, size, codec)) {
		free(p);
		return MF_E_INVALIDMEDIATYPE;
	}
	*header = p;
	return S_OK;
}

static HRESULT STDMETHODCALLTYPE mft_set_in(IMFTransform *T, DWORD id, IMFMediaType *type, DWORD flags)
{
	struct ruxn_mft *m = mft_of(T);
	if (id != 0) return MF_E_INVALIDSTREAMNUMBER;
	if (!type) {
		if (flags & MFT_SET_TYPE_TEST_ONLY) return S_OK;
		EnterCriticalSection(&m->lock);
		free_queue(m);
		free(m->header);
		m->header = NULL;
		m->header_len = 0;
		if (m->in_type) { IMFMediaType_Release(m->in_type); m->in_type = NULL; }
		if (m->conn) { vdec_close(m->conn); m->conn = NULL; }
		LeaveCriticalSection(&m->lock);
		return S_OK;
	}
	GUID major = {0}, sub = {0};
	if (FAILED(IMFMediaType_GetMajorType(type, &major)) || !IsEqualGUID(&major, &MFMediaType_Video))
		return MF_E_INVALIDMEDIATYPE;
	if (FAILED(IMFMediaType_GetGUID(type, &MF_MT_SUBTYPE, &sub)))
		return MF_E_INVALIDMEDIATYPE;
	uint32_t codec = 0;
	if (IsEqualGUID(&sub, &MFVideoFormat_H264)) codec = VDEC_CODEC_H264;
	else if (IsEqualGUID(&sub, &MFVideoFormat_HEVC) || IsEqualGUID(&sub, &MFVideoFormat_HEVC_ES)) codec = VDEC_CODEC_HEVC;
	else if (IsEqualGUID(&sub, &MFVideoFormat_VP90)) codec = VDEC_CODEC_VP9;
	else if (IsEqualGUID(&sub, &MFVideoFormat_AV1)) codec = VDEC_CODEC_AV1;
	else return MF_E_INVALIDMEDIATYPE;
	UINT32 w = 0, h = 0;
	UINT64 wh = 0;
	if (SUCCEEDED(IMFMediaType_GetUINT64(type, &MF_MT_FRAME_SIZE, &wh))) {
		w = (UINT32)(wh >> 32);
		h = (UINT32)(wh & 0xffffffffu);
		if (!w || !h || w > VDEC_MAX_SIDE || h > VDEC_MAX_SIDE) return MF_E_INVALIDMEDIATYPE;
	}
	BYTE *header = NULL;
	UINT32 header_len = 0;
	struct video_sequence seq = {0};
	HRESULT hr = sequence_header(type, codec, &header, &header_len, &seq);
	if (FAILED(hr)) return hr;
	if (flags & MFT_SET_TYPE_TEST_ONLY) {
		free(header);
		EnterCriticalSection(&m->lock);
		BOOL supported = !temporal(codec) || available(m, codec);
		LeaveCriticalSection(&m->lock);
		return supported ? S_OK : MF_E_INVALIDMEDIATYPE;
	}
	EnterCriticalSection(&m->lock);
	/* Only one handle can own the port. Publish the new type only if
	 * we could actually open its session. */
	if (m->conn) vdec_close(m->conn);
	m->conn = vdec_open(codec, w, h, header, header_len);
	free_queue(m);
	if (!m->conn) {
		free(header);
		m->need_clean = m->discontinuity = TRUE;
		LeaveCriticalSection(&m->lock);
		return temporal(codec) ? MF_E_INVALIDMEDIATYPE : MF_E_HW_MFT_FAILED_START_STREAMING;
	}
	IMFMediaType_AddRef(type);
	if (m->in_type) IMFMediaType_Release(m->in_type);
	free(m->header);
	m->header = header;
	m->header_len = header_len;
	m->in_type = type;
	m->discontinuity = FALSE;
	m->started = FALSE;
	m->need_clean = FALSE;
	m->sequence = seq;
	m->input_colour = input_colour(type);
	m->colour = output_colour(m->input_colour, codec, seq.colour);
	if (codec == VDEC_CODEC_VP9) m->input_colour = m->colour; /* vpcC is container colour too */
	m->codec = codec;
	m->width = w ? w : seq.width;
	m->height = h ? h : seq.height;
	LeaveCriticalSection(&m->lock);
	return S_OK;
}

static HRESULT STDMETHODCALLTYPE mft_set_out(IMFTransform *T, DWORD id, IMFMediaType *type, DWORD flags)
{
	struct ruxn_mft *m = mft_of(T);
	if (id != 0) return MF_E_INVALIDSTREAMNUMBER;
	if (!type) {
		if (flags & MFT_SET_TYPE_TEST_ONLY) return S_OK;
		EnterCriticalSection(&m->lock);
		if (m->out_type) { IMFMediaType_Release(m->out_type); m->out_type = NULL; }
		LeaveCriticalSection(&m->lock);
		return S_OK;
	}
	GUID major = {0}, sub = {0};
	if (FAILED(IMFMediaType_GetMajorType(type, &major)) || !IsEqualGUID(&major, &MFMediaType_Video))
		return MF_E_INVALIDMEDIATYPE;
	if (FAILED(IMFMediaType_GetGUID(type, &MF_MT_SUBTYPE, &sub)) || !IsEqualGUID(&sub, &MFVideoFormat_NV12))
		return MF_E_INVALIDMEDIATYPE;
	UINT64 size = 0;
	IMFMediaType_GetUINT64(type, &MF_MT_FRAME_SIZE, &size);
	EnterCriticalSection(&m->lock);
	UINT64 next = ((UINT64)m->width << 32) | m->height;
	struct mf_colour colour = next_colour(m);
	UINT32 stride = 0;
	if (temporal(m->codec)) IMFMediaType_GetUINT32(type, &MF_MT_DEFAULT_STRIDE, &stride);
	if ((size && next && size != next) || (stride && m->width && stride != nv12_stride(m->width))) {
		LeaveCriticalSection(&m->lock);
		return MF_E_INVALIDMEDIATYPE;
	}
	if (flags & MFT_SET_TYPE_TEST_ONLY) {
		LeaveCriticalSection(&m->lock);
		return S_OK;
	}
	/* A client can supply just NV12 and the size. Report the actual colours even then,
	 * without changing the caller's media type. */
	if (temporal(m->codec)) {
		IMFMediaType *copy = NULL;
		HRESULT hr = MFCreateMediaType(&copy);
		if (SUCCEEDED(hr)) hr = IMFMediaType_CopyAllItems(type, (IMFAttributes *)copy);
		if (FAILED(hr)) {
			if (copy) IMFMediaType_Release(copy);
			LeaveCriticalSection(&m->lock);
			return hr;
		}
		set_colour(copy, colour);
		if (m->width) IMFMediaType_SetUINT32(copy, &MF_MT_DEFAULT_STRIDE, nv12_stride(m->width));
		type = copy;
	} else {
		IMFMediaType_AddRef(type);
	}
	if (m->out_type) IMFMediaType_Release(m->out_type);
	m->out_type = type;
	m->out_size = size ? size : next;
	m->out_colour = colour;
	LeaveCriticalSection(&m->lock);
	return S_OK;
}

static HRESULT STDMETHODCALLTYPE mft_get_in_cur(IMFTransform *T, DWORD id, IMFMediaType **t)
{
	struct ruxn_mft *m = mft_of(T);
	if (id != 0) return MF_E_INVALIDSTREAMNUMBER;
	if (!t) return E_POINTER;
	EnterCriticalSection(&m->lock);
	*t = m->in_type;
	if (*t) IMFMediaType_AddRef(*t);
	LeaveCriticalSection(&m->lock);
	return *t ? S_OK : MF_E_TRANSFORM_TYPE_NOT_SET;
}

static HRESULT STDMETHODCALLTYPE mft_get_out_cur(IMFTransform *T, DWORD id, IMFMediaType **t)
{
	struct ruxn_mft *m = mft_of(T);
	if (id != 0) return MF_E_INVALIDSTREAMNUMBER;
	if (!t) return E_POINTER;
	EnterCriticalSection(&m->lock);
	*t = m->out_type;
	if (*t) IMFMediaType_AddRef(*t);
	LeaveCriticalSection(&m->lock);
	return *t ? S_OK : MF_E_TRANSFORM_TYPE_NOT_SET;
}

static HRESULT STDMETHODCALLTYPE mft_get_in_status(IMFTransform *T, DWORD id, DWORD *flags)
{
	struct ruxn_mft *m = mft_of(T);
	if (id != 0) return MF_E_INVALIDSTREAMNUMBER;
	if (!flags) return E_POINTER;
	EnterCriticalSection(&m->lock);
	*flags = m->in_type && m->out_type && m->q_count < MAX_OUT_QUEUE &&
	         !(m->draining && m->q_count > 0) ? MFT_INPUT_STATUS_ACCEPT_DATA : 0;
	LeaveCriticalSection(&m->lock);
	return S_OK;
}

static HRESULT STDMETHODCALLTYPE mft_get_out_status(IMFTransform *T, DWORD *flags)
{
	struct ruxn_mft *m = mft_of(T);
	if (!flags) return E_POINTER;
	EnterCriticalSection(&m->lock);
	*flags = m->out_type && m->q_count > 0 ? MFT_OUTPUT_STATUS_SAMPLE_READY : 0;
	LeaveCriticalSection(&m->lock);
	return S_OK;
}

static HRESULT STDMETHODCALLTYPE mft_set_bounds(IMFTransform *T, LONGLONG lo, LONGLONG hi) { (void)T; (void)lo; (void)hi; return E_NOTIMPL; }
static HRESULT STDMETHODCALLTYPE mft_proc_event(IMFTransform *T, DWORD id, IMFMediaEvent *e) { (void)T; (void)id; (void)e; return E_NOTIMPL; }

/* Keep the negotiated types, never the pictures or durations of a dead session. */
static void lose_session(struct ruxn_mft *m)
{
	free_queue(m);
	vdec_close(m->conn);
	m->conn = NULL;
	m->discontinuity = TRUE;
	m->need_clean = TRUE;
}

static HRESULT STDMETHODCALLTYPE mft_proc_msg(IMFTransform *T, MFT_MESSAGE_TYPE msg, ULONG_PTR param)
{
	struct ruxn_mft *m = mft_of(T);
	HRESULT hr = S_OK;
	(void)param;
	EnterCriticalSection(&m->lock);
	if (msg == MFT_MESSAGE_COMMAND_FLUSH) {
		free_queue(m);
		if (m->started) m->need_clean = TRUE;
		if (m->conn && !vdec_flush(m->conn)) hr = MF_E_HW_MFT_FAILED_START_STREAMING;
	} else if (msg == MFT_MESSAGE_COMMAND_DRAIN) {
		/* End of stream: the frames still held for display order come out now; ProcessOutput
		 * hands them on and answers MF_E_TRANSFORM_NEED_MORE_INPUT after the last. */
		if (m->conn && !vdec_drain(m->conn, on_vdec_frame, m))
			hr = MF_E_HW_MFT_FAILED_START_STREAMING;
		m->draining = m->q_count > 0;
		memset(m->pending, 0, sizeof(m->pending));
		m->p_next = 0;
	}
	if (FAILED(hr)) lose_session(m);
	LeaveCriticalSection(&m->lock);
	return hr;
}

/* Many demuxers mark clean points. Raw Annex B sources (including the
 * probe) may have only the IDR or HEVC random access NAL to go by. */
static BOOL clean_point(IMFSample *sample, uint32_t codec, const BYTE *p, DWORD len)
{
	UINT32 clean = 0;
	if (SUCCEEDED(IMFSample_GetUINT32(sample, &MFSampleExtension_CleanPoint, &clean)) && clean)
		return TRUE;
	for (DWORD i = 3; i < len; ++i) {
		if (p[i-3] || p[i-2] || p[i-1] != 1) continue;
		if (codec == VDEC_CODEC_H264) {
			if ((p[i] & 31) == 5) return TRUE;
		} else {
			unsigned t = (p[i] >> 1) & 63;
			if (t >= 16 && t <= 21 && i + 1 < len) return TRUE;
		}
	}
	return FALSE;
}

static HRESULT temporal_unit(struct ruxn_mft *m, IMFSample *sample, const BYTE *ptr, DWORD len, struct video_unit *u)
{
	UINT32 gap = 0;
	if (SUCCEEDED(IMFSample_GetUINT32(sample, &MFSampleExtension_Discontinuity, &gap)) && gap) {
		m->discontinuity = TRUE;
		/* The very first sample can carry this flag and use the media type's av1C. */
		if (m->started) {
			m->need_clean = TRUE;
			if (m->conn && !vdec_flush(m->conn)) lose_session(m);
		}
	}
	struct video_sequence seq = m->sequence;
	if (m->codec == VDEC_CODEC_AV1) {
		size_t need = len + sizeof(seq.av1) + 4; /* a final OBU without a size */
		if (need > VDEC_MAX_AU) need = VDEC_MAX_AU;
		if (m->capacity < need) {
			BYTE *tmp = realloc(m->unit, need);
			if (!tmp) return E_OUTOFMEMORY;
			m->unit = tmp;
			m->capacity = need;
		}
		if (!av1_sample(&seq, ptr, len, u, m->unit, m->capacity)) return MF_E_INVALID_STREAM_DATA;
	} else if (!vp9_sample(&seq, ptr, len, u)) {
		return MF_E_INVALID_STREAM_DATA;
	}
	m->sequence = seq;
	m->colour = output_colour(m->input_colour, m->codec, seq.colour);
	return S_OK;
}

static HRESULT submit(struct ruxn_mft *m, IMFSample *sample, BYTE *ptr, DWORD len, LONGLONG pts, LONGLONG dur)
{
	if (!len || len > VDEC_MAX_AU) {
		if (temporal(m->codec)) lose_session(m);
		return MF_E_INVALID_STREAM_DATA;
	}
	struct video_unit u = {.data = ptr, .len = len, .show = true};
	BOOL is_temporal = temporal(m->codec);
	if (is_temporal) {
		HRESULT hr = temporal_unit(m, sample, ptr, len, &u);
		if (FAILED(hr)) {
			lose_session(m);
			return hr;
		}
		if (!u.len || (m->need_clean && !u.clean)) return S_OK;
		m->started = TRUE;
		m->need_clean = FALSE;
	}
	/* On a transient loss consume dependent pictures without producing
	 * output. ProcessOutput asks for more input until a clean point.
	 * Retry the current AU once if it was itself that clean point. */
	for (unsigned attempt = 0; attempt < 2; ++attempt) {
		BOOL opening = !m->conn;
		if (opening) {
			if (!(is_temporal ? u.clean : clean_point(sample, m->codec, ptr, len))) return S_OK;
			m->conn = vdec_open(m->codec, m->width, m->height, m->header, m->header_len);
			if (!m->conn) return MF_E_HW_MFT_FAILED_START_STREAMING;
			m->need_clean = FALSE;
		}
		uint32_t before = m->q_count;
		if (u.show) pending_add(m, pts, dur);
		if (vdec_decode(m->conn, u.data, (uint32_t)u.len, (uint64_t)pts, (uint64_t)dur, on_vdec_frame, m) &&
		    (!is_temporal || m->q_count == before + u.show))
			return S_OK;
		BOOL rejected = vdec_rejected(m->conn);
		lose_session(m);
		if (rejected) return MF_E_INVALID_STREAM_DATA;
		if (opening) break;
	}
	return MF_E_HW_MFT_FAILED_START_STREAMING;
}

/* A player can retry a shown sample. Check a copy before touching the decoder,
 * even when the sample also carries a discontinuity or a new sequence. */
static HRESULT untimed_sample(const struct ruxn_mft *m, const BYTE *ptr, DWORD len)
{
	if (!temporal(m->codec)) return MF_E_NO_SAMPLE_TIMESTAMP;
	struct video_sequence seq = m->sequence;
	struct video_unit u;
	bool valid = m->codec == VDEC_CODEC_AV1 ? av1_sample(&seq, ptr, len, &u, NULL, VDEC_MAX_AU)
					       : vp9_sample(&seq, ptr, len, &u);
	if (!valid) return MF_E_INVALID_STREAM_DATA;
	return u.show ? MF_E_NO_SAMPLE_TIMESTAMP : S_OK;
}

static HRESULT STDMETHODCALLTYPE mft_proc_input(IMFTransform *T, DWORD id, IMFSample *sample, DWORD flags)
{
	struct ruxn_mft *m = mft_of(T);
	(void)flags;
	if (id != 0) return MF_E_INVALIDSTREAMNUMBER;
	if (!sample) return E_POINTER;
	EnterCriticalSection(&m->lock);
	if (!m->in_type || !m->out_type) {
		LeaveCriticalSection(&m->lock);
		return MF_E_TRANSFORM_TYPE_NOT_SET;
	}
	if (m->q_count >= MAX_OUT_QUEUE || (m->draining && m->q_count > 0)) {
		LeaveCriticalSection(&m->lock);
		return MF_E_NOTACCEPTING;
	}
	IMFMediaBuffer *buf = NULL;
	HRESULT hr = IMFSample_ConvertToContiguousBuffer(sample, &buf);
	if (FAILED(hr)) { LeaveCriticalSection(&m->lock); return hr; }
	BYTE *ptr = NULL; DWORD cur_len = 0;
	hr = IMFMediaBuffer_Lock(buf, &ptr, NULL, &cur_len);
	if (SUCCEEDED(hr)) {
		LONGLONG pts = 0, dur = 0;
		if (FAILED(IMFSample_GetSampleTime(sample, &pts))) {
			hr = untimed_sample(m, ptr, cur_len);
			pts = 0;
		}
		if (SUCCEEDED(hr)) {
			m->draining = FALSE;
			if (FAILED(IMFSample_GetSampleDuration(sample, &dur)) || dur < 0) dur = 0;
			hr = submit(m, sample, ptr, cur_len, pts, dur);
		}
		IMFMediaBuffer_Unlock(buf);
	}
	IMFMediaBuffer_Release(buf);
	LeaveCriticalSection(&m->lock);
	return hr;
}

static HRESULT STDMETHODCALLTYPE mft_proc_output(IMFTransform *T, DWORD flags, DWORD count,
						 MFT_OUTPUT_DATA_BUFFER *samples, DWORD *status)
{
	struct ruxn_mft *m = mft_of(T);
	(void)flags;
	if (!samples || !status || count < 1) return E_INVALIDARG;
	*status = 0;
	samples[0].dwStatus = 0;
	EnterCriticalSection(&m->lock);
	if (m->q_count == 0) {
		m->draining = FALSE;
		LeaveCriticalSection(&m->lock);
		return MF_E_TRANSFORM_NEED_MORE_INPUT;
	}
	struct decoded_frame f = m->queue[m->q_head];
	if (!m->out_type) {
		LeaveCriticalSection(&m->lock);
		return MF_E_TRANSFORM_TYPE_NOT_SET;
	}
	if (m->out_size != (((UINT64)f.w << 32) | f.h) ||
	    (temporal(m->codec) && memcmp(&m->out_colour, &f.colour, sizeof(f.colour)))) {
		/* Keep the first frame of the new format for the retried call,
		 * including when the old buffer was large enough to hold it. */
		IMFMediaType_Release(m->out_type);
		m->out_type = NULL;
		samples[0].dwStatus = MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE;
		LeaveCriticalSection(&m->lock);
		return MF_E_TRANSFORM_STREAM_CHANGE;
	}
	if (!samples[0].pSample) {
		LeaveCriticalSection(&m->lock);
		return E_INVALIDARG;
	}
	IMFMediaBuffer *buf = NULL;
	HRESULT hr = IMFSample_GetBufferByIndex(samples[0].pSample, 0, &buf);
	if (SUCCEEDED(hr)) {
		BYTE *dst = NULL; DWORD max_len = 0;
		hr = IMFMediaBuffer_Lock(buf, &dst, &max_len, NULL);
		if (SUCCEEDED(hr)) {
			DWORD bytes = nv12_sample_bytes(f.w, f.h);
			if (max_len < bytes) {
				hr = MF_E_BUFFERTOOSMALL;
			} else {
				nv12_copy(dst, f.data, f.w, f.h, f.bytes);
				hr = IMFMediaBuffer_SetCurrentLength(buf, bytes);
				if (SUCCEEDED(hr)) hr = IMFSample_SetSampleTime(samples[0].pSample, (LONGLONG)f.pts);
				if (SUCCEEDED(hr)) hr = IMFSample_SetSampleDuration(samples[0].pSample, f.duration);
			}
			IMFMediaBuffer_Unlock(buf);
		}
		IMFMediaBuffer_Release(buf);
	}
	if (SUCCEEDED(hr))
		hr = IMFSample_SetUINT32(samples[0].pSample, &MFSampleExtension_Discontinuity, f.discontinuity);
	if (SUCCEEDED(hr)) {
		free(f.data);
		m->queue[m->q_head].data = NULL;
		m->q_head = (m->q_head + 1) % OUT_QUEUE_CAP;
		m->q_count--;
		/* more frames wait: the caller should take them before it sends input */
		if (m->q_count > 0) {
			m->width = m->queue[m->q_head].w;
			m->height = m->queue[m->q_head].h;
			samples[0].dwStatus |= MFT_OUTPUT_DATA_BUFFER_INCOMPLETE;
		}
	}
	LeaveCriticalSection(&m->lock);
	return hr;
}

static IMFTransformVtbl g_mft_vtbl = {
	mft_qi, mft_addref, mft_release,
	mft_get_stream_limits, mft_get_stream_count, mft_get_stream_ids,
	mft_get_in_info, mft_get_out_info,
	mft_get_attrs, mft_get_in_attrs, mft_get_out_attrs,
	mft_del_in, mft_add_in,
	mft_get_in_avail, mft_get_out_avail,
	mft_set_in, mft_set_out,
	mft_get_in_cur, mft_get_out_cur,
	mft_get_in_status, mft_get_out_status,
	mft_set_bounds, mft_proc_event, mft_proc_msg, mft_proc_input, mft_proc_output
};

// --- IClassFactory ---
struct class_factory { IClassFactory iface; volatile LONG refs; };
static HRESULT STDMETHODCALLTYPE cf_qi(IClassFactory *T, REFIID riid, void **ppv)
{
	if (!ppv) return E_POINTER;
	if (IsEqualIID(riid, &IID_IUnknown) || IsEqualIID(riid, &IID_IClassFactory)) {
		*ppv = T; IClassFactory_AddRef(T); return S_OK;
	}
	*ppv = NULL; return E_NOINTERFACE;
}
static ULONG STDMETHODCALLTYPE cf_addref(IClassFactory *T) { return (ULONG)InterlockedIncrement(&((struct class_factory *)T)->refs); }
static ULONG STDMETHODCALLTYPE cf_release(IClassFactory *T)
{
	struct class_factory *cf = (struct class_factory *)T;
	ULONG r = (ULONG)InterlockedDecrement(&cf->refs);
	if (r == 0) { free(cf); InterlockedDecrement(&g_dll_refs); }
	return r;
}
static HRESULT STDMETHODCALLTYPE cf_create(IClassFactory *T, IUnknown *outer, REFIID riid, void **ppv)
{
	(void)T;
	if (outer) return CLASS_E_NOAGGREGATION;
	struct ruxn_mft *m = (struct ruxn_mft *)calloc(1, sizeof(*m));
	if (!m) return E_OUTOFMEMORY;
	m->iface.lpVtbl = &g_mft_vtbl;
	m->refs = 1;
	InitializeCriticalSection(&m->lock);
	InterlockedIncrement(&g_dll_refs);
	HRESULT hr = mft_qi(&m->iface, riid, ppv);
	mft_release(&m->iface);
	return hr;
}
static HRESULT STDMETHODCALLTYPE cf_lock(IClassFactory *T, BOOL lock) { (void)T; (void)lock; return S_OK; }
static IClassFactoryVtbl g_cf_vtbl = { cf_qi, cf_addref, cf_release, cf_create, cf_lock };

HRESULT WINAPI DllGetClassObject(REFCLSID clsid, REFIID riid, void **ppv)
{
	if (!ppv) return E_POINTER;
	*ppv = NULL;
	if (!IsEqualCLSID(clsid, &CLSID_RuxnVdecMft)) return CLASS_E_CLASSNOTAVAILABLE;
	struct class_factory *cf = (struct class_factory *)calloc(1, sizeof(*cf));
	if (!cf) return E_OUTOFMEMORY;
	cf->iface.lpVtbl = &g_cf_vtbl;
	cf->refs = 1;
	InterlockedIncrement(&g_dll_refs);
	HRESULT hr = cf_qi(&cf->iface, riid, ppv);
	cf_release(&cf->iface);
	return hr;
}

HRESULT WINAPI DllCanUnloadNow(void) { return g_dll_refs == 0 ? S_OK : S_FALSE; }

// ARM64 and x64 share a registry view and the same ARM64X DLL. The x86 DLL
// uses its own redirected view. MFTRegister alone does not install a COM server.
extern IMAGE_DOS_HEADER __ImageBase;
static const WCHAR server_key[] =
	L"SOFTWARE\\Classes\\CLSID\\{9D7A2F10-6B22-4C11-8810-5255584E5601}\\InprocServer32";

static HRESULT module_path(WCHAR *path)
{
	DWORD n = GetModuleFileNameW((HMODULE)&__ImageBase, path, MAX_PATH);
	if (!n) return HRESULT_FROM_WIN32(GetLastError());
	return n < MAX_PATH ? S_OK : HRESULT_FROM_WIN32(ERROR_INSUFFICIENT_BUFFER);
}

HRESULT WINAPI DllRegisterServer(void)
{
	/* Setup can run before the port starts. Check the Mac when a player asks for a type. */
	MFT_REGISTER_TYPE_INFO in[] = {
		{ MFMediaType_Video, MFVideoFormat_H264 },
		{ MFMediaType_Video, MFVideoFormat_HEVC },
		{ MFMediaType_Video, MFVideoFormat_VP90 },
		{ MFMediaType_Video, MFVideoFormat_AV1 },
	};
	MFT_REGISTER_TYPE_INFO out[1] = { { MFMediaType_Video, MFVideoFormat_NV12 } };
	WCHAR path[MAX_PATH];
	HRESULT hr = module_path(path);
	if (FAILED(hr)) return hr;
	LSTATUS rc = RegSetKeyValueW(HKEY_LOCAL_MACHINE, server_key, L"ThreadingModel",
				     REG_SZ, L"Both", sizeof(L"Both"));
	if (rc != ERROR_SUCCESS) return HRESULT_FROM_WIN32(rc);
	rc = RegSetKeyValueW(HKEY_LOCAL_MACHINE, server_key, NULL,
			     REG_SZ, path, (lstrlenW(path) + 1) * sizeof(WCHAR));
	if (rc != ERROR_SUCCESS) return HRESULT_FROM_WIN32(rc);
	return MFTRegister(CLSID_RuxnVdecMft, MFT_CATEGORY_VIDEO_DECODER, L"Guesthouse VideoToolbox MFT",
			   MFT_ENUM_FLAG_SYNCMFT, ARRAYSIZE(in), in, 1, out, NULL);
}

HRESULT WINAPI DllUnregisterServer(void)
{
	WCHAR path[MAX_PATH], current[MAX_PATH];
	HRESULT hr = module_path(path);
	if (FAILED(hr)) return hr;
	DWORD bytes = sizeof(current);
	LSTATUS rc = RegGetValueW(HKEY_LOCAL_MACHINE, server_key, NULL, RRF_RT_REG_SZ, NULL, current, &bytes);
	if (rc == ERROR_FILE_NOT_FOUND || rc == ERROR_PATH_NOT_FOUND) return S_OK;
	if (rc != ERROR_SUCCESS) return HRESULT_FROM_WIN32(rc);
	if (lstrcmpiW(path, current)) return S_OK; // A newer package owns it.
	hr = MFTUnregister(CLSID_RuxnVdecMft);
	if (FAILED(hr)) return hr;
	rc = RegDeleteKeyW(HKEY_LOCAL_MACHINE, server_key);
	return HRESULT_FROM_WIN32(rc);
}
