// SPDX-License-Identifier: MIT
#include <windows.h>
#include <stdlib.h>
#include <string.h>
#include "vdec_proto.h"
#include "nv12_lz4.h"

struct vdec_conn {
	HANDLE pipe;
	CRITICAL_SECTION lock;
	uint32_t session_id;
	BOOL compress;
	BYTE *scratch;
	DWORD capacity;
	LARGE_INTEGER frequency;
	uint64_t reads, payload, read_ticks, unpack_ticks;
	uint32_t features; /* VDEC_FEAT_* the Mac side granted at OPEN; 0 from an older one */
};

static BOOL write_exact(HANDLE h, const void *buf, DWORD len)
{
	const BYTE *p = (const BYTE *)buf;
	while (len > 0) {
		DWORD wrote = 0;
		if (!WriteFile(h, p, len, &wrote, NULL) || wrote == 0)
			return FALSE;
		p += wrote;
		len -= wrote;
	}
	return TRUE;
}

static BOOL read_counted(HANDLE h, void *buf, DWORD len, uint64_t *reads)
{
	BYTE *p = (BYTE *)buf;
	while (len > 0) {
		DWORD got = 0;
		/* vioser returns at most one 4 KiB descriptor per request. Avoid
		 * mapping the entire remaining multi-megabyte frame on each read. */
		DWORD request = len < 4096 ? len : 4096;
		if (!ReadFile(h, p, request, &got, NULL) || got == 0)
			return FALSE;
		if (reads) ++*reads;
		p += got;
		len -= got;
	}
	return TRUE;
}

static BOOL read_exact(HANDLE h, void *buf, DWORD len)
{
	return read_counted(h, buf, len, NULL);
}

static BOOL send_hdr(HANDLE h, uint32_t cmd, uint32_t sid, uint32_t payload_len,
		     uint64_t pts, uint32_t w, uint32_t hgt, uint32_t extra)
{
	struct vdec_msg_hdr hdr = {
		.magic = VDEC_MAGIC,
		.cmd = cmd,
		.session_id = sid,
		.payload_len = payload_len,
		.pts_lo = (uint32_t)(pts & 0xffffffffu),
		.pts_hi = (uint32_t)(pts >> 32),
		.w = w,
		.h = hgt,
		.extra = extra,
	};
	return write_exact(h, &hdr, sizeof(hdr));
}

static void close_session(HANDLE pipe, uint32_t session_id)
{
	struct vdec_msg_hdr rsp;
	if (send_hdr(pipe, VDEC_CMD_CLOSE, session_id, 0, 0, 0, 0, 0))
		read_exact(pipe, &rsp, sizeof(rsp));
}

struct vdec_conn *vdec_open(uint32_t codec, uint32_t width, uint32_t height,
			    const void *extradata, uint32_t extra_len)
{
	HANDLE h = CreateFileW(L"\\\\.\\Global\\com.ruxn.guesthouse.vdec",
			       GENERIC_READ | GENERIC_WRITE, 0, NULL, OPEN_EXISTING,
			       FILE_ATTRIBUTE_NORMAL, NULL);
	if (h == INVALID_HANDLE_VALUE)
		return NULL;
	/* An older vdec ignores the flag and keeps decode order (features 0). */
	if (!send_hdr(h, VDEC_CMD_OPEN, VDEC_OPEN_DISPLAY_ORDER | VDEC_OPEN_LZ4, extra_len, 0, width, height, codec)) {
		CloseHandle(h);
		return NULL;
	}
	if (extra_len > 0 && extradata && !write_exact(h, extradata, extra_len)) {
		CloseHandle(h);
		return NULL;
	}
	struct vdec_msg_hdr rsp;
	if (!read_exact(h, &rsp, sizeof(rsp)) || rsp.magic != VDEC_MAGIC || rsp.cmd != VDEC_RSP_OK ||
	    !rsp.session_id || rsp.payload_len) {
		CloseHandle(h);
		return NULL;
	}
	struct vdec_conn *c = (struct vdec_conn *)calloc(1, sizeof(*c));
	if (!c) {
		close_session(h, rsp.session_id);
		CloseHandle(h);
		return NULL;
	}
	c->pipe = h;
	QueryPerformanceFrequency(&c->frequency);
	c->session_id = rsp.session_id;
	c->features = rsp.extra & (VDEC_FEAT_DISPLAY_ORDER | VDEC_FEAT_LZ4);
	InitializeCriticalSection(&c->lock);
	return c;
}

typedef BOOL (*vdec_frame_cb)(void *ctx, uint32_t w, uint32_t h, uint64_t pts,
			      BYTE *nv12, uint32_t nv12_bytes);

BOOL vdec_display_order(struct vdec_conn *c)
{
	return c && (c->features & VDEC_FEAT_DISPLAY_ORDER) != 0;
}

/* A successful callback takes ownership of the frame. Never copy a frame into a second queue. */
static BOOL read_frames(struct vdec_conn *c, vdec_frame_cb on_frame, void *ctx)
{
	for (;;) {
		struct vdec_msg_hdr rsp;
		if (!read_exact(c->pipe, &rsp, sizeof(rsp)) || rsp.magic != VDEC_MAGIC ||
		    rsp.session_id != c->session_id)
			return FALSE;
		if (rsp.cmd == VDEC_RSP_DONE)
			return rsp.payload_len == 0;
		/* ERR ends a reply just like DONE. The host still owns the session
		 * until CLOSE, even when Windows drops its handle to the port. */
		if (rsp.cmd == VDEC_RSP_ERR && !rsp.payload_len) {
			close_session(c->pipe, c->session_id);
			return FALSE;
		}
		BOOL compressed = rsp.cmd == VDEC_RSP_LZ4 && (c->features & VDEC_FEAT_LZ4);
		if ((!compressed && rsp.cmd != VDEC_RSP_FRAME) || !rsp.w || !rsp.h ||
		    rsp.w > VDEC_MAX_SIDE || rsp.h > VDEC_MAX_SIDE)
			return FALSE;
		uint32_t bytes = rsp.w * (rsp.h + (rsp.h + 1) / 2);
		if (!rsp.payload_len || (compressed ? rsp.payload_len >= bytes : rsp.payload_len != bytes))
			return FALSE;
		BYTE *frame = malloc(bytes);
		if (!frame) return FALSE;
		if (compressed && c->capacity < rsp.payload_len) {
			BYTE *tmp = realloc(c->scratch, bytes);
			if (!tmp) { free(frame); return FALSE; }
			c->scratch = tmp;
			c->capacity = bytes;
		}
		BYTE *wire = compressed ? c->scratch : frame;
		LARGE_INTEGER start, end;
		QueryPerformanceCounter(&start);
		BOOL ok = read_counted(c->pipe, wire, rsp.payload_len, &c->reads);
		QueryPerformanceCounter(&end);
		if (ok && c->frequency.QuadPart > 0) {
			c->payload += rsp.payload_len;
			c->read_ticks += end.QuadPart - start.QuadPart;
			uint64_t usec = (uint64_t)(end.QuadPart - start.QuadPart) * 1000000 / c->frequency.QuadPart;
			c->compress = prefer_lz4(c->compress, rsp.payload_len, usec);
		}
		if (compressed) {
			ok = ok && unpack_nv12(wire, rsp.payload_len, frame, bytes);
			QueryPerformanceCounter(&start);
			c->unpack_ticks += start.QuadPart - end.QuadPart;
		}
		uint64_t pts = ((uint64_t)rsp.pts_hi << 32) | rsp.pts_lo;
		if (!ok || !on_frame || !on_frame(ctx, rsp.w, rsp.h, pts, frame, bytes)) {
			free(frame);
			return FALSE;
		}
	}
}

/* A partial reply cannot be followed by CLOSE because its payload may
 * still be on the wire. Retire that handle and let the next input reopen. */
static BOOL finish(struct vdec_conn *c, BOOL ok)
{
	if (!ok) {
		CloseHandle(c->pipe);
		c->pipe = INVALID_HANDLE_VALUE;
	}
	LeaveCriticalSection(&c->lock);
	return ok;
}

/* One access unit. With display order it may answer with no frame yet, or with several. */
BOOL vdec_decode(struct vdec_conn *c, const void *au, uint32_t len, uint64_t pts, uint64_t dur,
		 vdec_frame_cb on_frame, void *ctx)
{
	if (!c || c->pipe == INVALID_HANDLE_VALUE || !au || !len || len > VDEC_MAX_AU)
		return FALSE;
	EnterCriticalSection(&c->lock);
	uint32_t dur32 = dur <= 0xffffffffu ? (uint32_t)dur : 0;
	uint32_t flags = (c->features & VDEC_FEAT_LZ4) && !c->compress ? VDEC_DECODE_RAW : 0;
	BOOL ok = send_hdr(c->pipe, VDEC_CMD_DECODE, c->session_id, len, pts, flags, 0, dur32);
	if (ok)
		ok = write_exact(c->pipe, au, len);
	if (ok)
		ok = read_frames(c, on_frame, ctx);
	return finish(c, ok);
}

/* The frames the Mac side still holds for display order (end of stream). Nothing to do when it
 * keeps decode order: then every frame came back with its own DECODE. */
BOOL vdec_drain(struct vdec_conn *c, vdec_frame_cb on_frame, void *ctx)
{
	if (!c || c->pipe == INVALID_HANDLE_VALUE)
		return FALSE;
	if (!vdec_display_order(c))
		return TRUE;
	EnterCriticalSection(&c->lock);
	BOOL ok = send_hdr(c->pipe, VDEC_CMD_DRAIN, c->session_id, 0, 0, 0, 0, 0) &&
		  read_frames(c, on_frame, ctx);
	return finish(c, ok);
}

/* Drops what the Mac side holds (a seek). */
BOOL vdec_flush(struct vdec_conn *c)
{
	if (!c || c->pipe == INVALID_HANDLE_VALUE)
		return FALSE;
	EnterCriticalSection(&c->lock);
	BOOL ok = send_hdr(c->pipe, VDEC_CMD_FLUSH, c->session_id, 0, 0, 0, 0, 0) &&
		  read_frames(c, NULL, NULL);
	return finish(c, ok);
}

void vdec_close(struct vdec_conn *c)
{
	if (!c)
		return;
	if (c->pipe != INVALID_HANDLE_VALUE) {
		EnterCriticalSection(&c->lock);
		close_session(c->pipe, c->session_id);
		CloseHandle(c->pipe);
		c->pipe = INVALID_HANDLE_VALUE;
		LeaveCriticalSection(&c->lock);
	}
	/* Only the diagnostic probe asks for aggregate timing. */
	char opt[2];
	if (GetEnvironmentVariableA("GUESTHOUSE_VDEC_STATS", opt, sizeof(opt)) == 1 &&
	    opt[0] == '1' && c->frequency.QuadPart > 0) {
		/* Keep this DLL free of variadic ARM64EC CRT thunks. */
		const char *keys[] = {"payload=", " reads=", " read_us=", " unpack_us="};
		uint64_t values[] = {c->payload, c->reads, c->read_ticks * 1000000 / c->frequency.QuadPart,
				     c->unpack_ticks * 1000000 / c->frequency.QuadPart};
		char summary[192], *p = summary;
		for (unsigned i = 0; i < 4; ++i) {
			size_t len = strlen(keys[i]);
			memcpy(p, keys[i], len);
			p += len;
			char digits[20], *q = digits + sizeof(digits);
			do {
				*--q = '0' + values[i] % 10;
				values[i] /= 10;
			} while (values[i]);
			while (q < digits + sizeof(digits)) *p++ = *q++;
		}
		*p++ = '\r';
		*p++ = '\n';
		DWORD wrote;
		WriteFile(GetStdHandle(STD_OUTPUT_HANDLE), summary, (DWORD)(p - summary), &wrote, NULL);
	}
	free(c->scratch);
	DeleteCriticalSection(&c->lock);
	free(c);
}
