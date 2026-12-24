// SPDX-License-Identifier: MIT
#include <windows.h>
#include <winioctl.h>
#include <stdlib.h>
#include <string.h>
#include "vdec_proto.h"
#include "nv12_lz4.h"

/* Keep in sync with guest/drivers/windows-kosm-bus/include/kosmbus.h. */
#define IOCTL_KOSM_STREAM_GET_INFO \
	CTL_CODE(FILE_DEVICE_UNKNOWN, 0x801u, METHOD_BUFFERED, FILE_READ_ACCESS)

struct kosm_stream_info {
	uint32_t channel_id;
	uint32_t tx_ring_size;
	uint32_t rx_ring_size;
	uint32_t host_connected;
	uint32_t direct_shm;
	uint32_t epoch;
	uint64_t tx_pending_bytes;
	uint64_t rx_available_bytes;
};

/* The budget covers a whole command, including all partial transfers.
 * A DRAIN or a format change can return up to 256 MiB at once. */
#define COMMAND_MS 5000
#define CLOSE_MS 250

struct port_io {
	OVERLAPPED op;
	struct kosm_stream_info info;
	BYTE data[65536];
};

/* Published before closing the exclusive port. A late cancellation must
 * never write into a caller's sample, stack or a subsequent request. */
static struct port_io *retired;

struct vdec_conn {
	struct port_io *io;
	ULONGLONG deadline;
	HANDLE pipe;
	CRITICAL_SECTION lock;
	uint32_t session_id;
	BOOL kosm_stream;
	BOOL compress;
	BOOL rejected;
	BYTE *scratch;
	DWORD capacity;
	LARGE_INTEGER frequency;
	uint64_t reads, payload, read_ticks, unpack_ticks;
	uint32_t features; /* VDEC_FEAT_* the Mac side granted at OPEN; 0 from an older one */
};

static void free_io(struct port_io *io)
{
	if (!io) return;
	if (io->op.hEvent) CloseHandle(io->op.hEvent);
	free(io);
}

static BOOL transfer(struct vdec_conn *c, const BYTE *src, BYTE *dst, DWORD len, uint64_t *reads)
{
	struct port_io *io = c->io;
	while (len) {
		/* Legacy vioser delivers at most one 4 KiB descriptor per read; Kosm-Bus streams
		 * accept full-buffer reads up to sizeof(io->data) (64 KiB). */
		DWORD limit = (src || c->kosm_stream) ? sizeof(io->data) : 4096;
		DWORD n = len < limit ? len : limit, done = 0;
		if (GetTickCount64() >= c->deadline) return FALSE;
		if (src) memcpy(io->data, src, n);
		BOOL ok = src ? WriteFile(c->pipe, io->data, n, NULL, &io->op)
			      : ReadFile(c->pipe, io->data, n, NULL, &io->op);
		if (!ok) {
			if (GetLastError() != ERROR_IO_PENDING) return FALSE;
			ULONGLONG now = GetTickCount64();
			DWORD left = now < c->deadline ? (DWORD)(c->deadline - now) : 0;
			if (WaitForSingleObject(io->op.hEvent, left) != WAIT_OBJECT_0) {
				CancelIoEx(c->pipe, &io->op);
				/* Cancellation is asynchronous. Leave this single block
				 * to the next owner instead of waiting without a limit. */
				retired = io;
				c->io = NULL;
				return FALSE;
			}
		}
		/* Read the count from the completed request even if it finished inline. */
		if (!GetOverlappedResult(c->pipe, &io->op, &done, FALSE) || !done || done > n)
			return FALSE;
		if (src) {
			src += done;
		} else {
			memcpy(dst, io->data, done);
			dst += done;
			if (reads) ++*reads;
		}
		len -= done;
	}
	return TRUE;
}

static BOOL write_exact(struct vdec_conn *c, const void *buf, DWORD len)
{
	return transfer(c, buf, NULL, len, NULL);
}

static BOOL read_exact(struct vdec_conn *c, void *buf, DWORD len)
{
	return transfer(c, NULL, buf, len, NULL);
}

static BOOL send_hdr(struct vdec_conn *c, uint32_t cmd, uint32_t sid, uint32_t payload_len,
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
	return write_exact(c, &hdr, sizeof(hdr));
}

static BOOL close_session(struct vdec_conn *c, uint32_t id)
{
	struct vdec_msg_hdr rsp;
	return send_hdr(c, VDEC_CMD_CLOSE, id, 0, 0, 0, 0, 0) && read_exact(c, &rsp, sizeof(rsp)) &&
		rsp.magic == VDEC_MAGIC && rsp.cmd == VDEC_RSP_DONE && rsp.session_id == id && !rsp.payload_len;
}

struct vdec_conn *vdec_open(uint32_t codec, uint32_t width, uint32_t height,
			    const void *extradata, uint32_t extra_len)
{
	if (extra_len > VDEC_MAX_HEADER || (extra_len && !extradata)) return NULL;
	HANDLE h = CreateFileW(L"\\\\.\\Global\\com.ruxn.guesthouse.vdec",
			       GENERIC_READ | GENERIC_WRITE, 0, NULL, OPEN_EXISTING,
			       FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED, NULL);
	if (h == INVALID_HANDLE_VALUE)
		h = CreateFileW(L"\\\\.\\KosmVdec",
				GENERIC_READ | GENERIC_WRITE, 0, NULL, OPEN_EXISTING,
				FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED, NULL);
	if (h == INVALID_HANDLE_VALUE)
		return NULL;
	/* Only the holder of the exclusive handle may access retired. */
	if (retired && WaitForSingleObject(retired->op.hEvent, 0) != WAIT_OBJECT_0) {
		CloseHandle(h);
		return NULL;
	}
	free_io(retired);
	retired = NULL;
	struct vdec_conn *c = calloc(1, sizeof(*c));
	if (!c) { CloseHandle(h); return NULL; }
	c->pipe = h;
	c->deadline = GetTickCount64() + COMMAND_MS;
	c->io = calloc(1, sizeof(*c->io));
	if (!c->io || !(c->io->op.hEvent = CreateEventW(NULL, TRUE, FALSE, NULL))) goto failed;
	{
		DWORD got = 0;
		ResetEvent(c->io->op.hEvent);
		BOOL qok = DeviceIoControl(h, IOCTL_KOSM_STREAM_GET_INFO, NULL, 0,
					   &c->io->info, sizeof(c->io->info), &got, &c->io->op);
		if (!qok && GetLastError() == ERROR_IO_PENDING) {
			ULONGLONG now = GetTickCount64();
			DWORD left = now < c->deadline ? (DWORD)(c->deadline - now) : 0;
			if (WaitForSingleObject(c->io->op.hEvent, left) != WAIT_OBJECT_0) {
				CancelIoEx(h, &c->io->op);
				retired = c->io;
				c->io = NULL;
				goto failed;
			}
			qok = GetOverlappedResult(h, &c->io->op, &got, FALSE);
		}
		if (qok && got == sizeof(c->io->info) && c->io->info.rx_ring_size > 0)
			c->kosm_stream = TRUE;
		ResetEvent(c->io->op.hEvent);
	}
	/* The port has one owner at a time, so whatever sessions the Mac side still has belong to a
	 * program that is gone: RESET ends them. The number sent as pts comes back with the OK that
	 * answers this OPEN, and not with a reply that was on its way to that program.
	 * An older vdec ignores the flags and keeps decode order (features 0). */
	LARGE_INTEGER now;
	QueryPerformanceCounter(&now);
	uint64_t mark = ((uint64_t)GetCurrentProcessId() << 32) ^ (uint64_t)now.QuadPart;
	BOOL temporal = codec == VDEC_CODEC_VP9 || codec == VDEC_CODEC_AV1;
	uint32_t flags = VDEC_OPEN_DISPLAY_ORDER | VDEC_OPEN_LZ4 | VDEC_OPEN_RESET;
	if (temporal) flags |= VDEC_OPEN_TEMPORAL;
	if (!send_hdr(c, VDEC_CMD_OPEN, flags, extra_len, mark, width, height, codec) ||
	    (extra_len && !write_exact(c, extradata, extra_len)))
		goto failed;
	struct vdec_msg_hdr rsp;
	if (!read_exact(c, &rsp, sizeof(rsp)) || rsp.magic != VDEC_MAGIC || rsp.cmd != VDEC_RSP_OK ||
	    !rsp.session_id || rsp.payload_len ||
	    ((rsp.extra & VDEC_FEAT_RESET) && (((uint64_t)rsp.pts_hi << 32) | rsp.pts_lo) != mark))
		goto failed;
	QueryPerformanceFrequency(&c->frequency);
	c->session_id = rsp.session_id;
	if (temporal && !(rsp.extra & VDEC_FEAT_TEMPORAL)) {
		c->deadline = GetTickCount64() + CLOSE_MS;
		close_session(c, c->session_id);
		goto failed;
	}
	c->features = rsp.extra & (VDEC_FEAT_DISPLAY_ORDER | VDEC_FEAT_LZ4);
	InitializeCriticalSection(&c->lock);
	return c;
failed:
	free_io(c->io);
	free(c);
	CloseHandle(h);
	return NULL;
}

typedef BOOL (*vdec_frame_cb)(void *ctx, uint32_t w, uint32_t h, uint64_t pts,
			      BYTE *nv12, uint32_t nv12_bytes);

BOOL vdec_rejected(struct vdec_conn *c)
{
	return c->rejected;
}

BOOL vdec_display_order(struct vdec_conn *c)
{
	return c && (c->features & VDEC_FEAT_DISPLAY_ORDER) != 0;
}

/* A successful callback takes ownership of the frame. Never copy a frame into a second queue. */
static BOOL read_frames(struct vdec_conn *c, vdec_frame_cb on_frame, void *ctx)
{
	for (;;) {
		struct vdec_msg_hdr rsp;
		if (!read_exact(c, &rsp, sizeof(rsp)) || rsp.magic != VDEC_MAGIC ||
		    rsp.session_id != c->session_id)
			return FALSE;
		if (rsp.cmd == VDEC_RSP_DONE)
			return rsp.payload_len == 0;
		/* ERR ends a reply just like DONE. The host still owns the session
		 * until CLOSE, even when Windows drops its handle to the port. */
		if (rsp.cmd == VDEC_RSP_ERR && !rsp.payload_len) {
			c->rejected = rsp.extra == 3 || rsp.extra == VDEC_ERR_TOO_LARGE;
			close_session(c, c->session_id);
			return FALSE;
		}
		BOOL compressed = rsp.cmd == VDEC_RSP_LZ4 && (c->features & VDEC_FEAT_LZ4);
		if ((!compressed && rsp.cmd != VDEC_RSP_FRAME) || !rsp.w || !rsp.h ||
		    rsp.w > VDEC_MAX_SIDE || rsp.h > VDEC_MAX_SIDE)
			return FALSE;
		uint32_t bytes = rsp.w * rsp.h + ((rsp.w + 1) & ~1u) * ((rsp.h + 1) / 2);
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
		BOOL ok = transfer(c, NULL, wire, rsp.payload_len, &c->reads);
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

/* Test another input type on the port we already own. OPEN without RESET keeps
 * the current decoder and all of its references. Even an old helper can grant
 * the temporary session without the requested feature, so close it either way. */
BOOL vdec_probe(struct vdec_conn *c, uint32_t codec)
{
	if (c->pipe == INVALID_HANDLE_VALUE) return FALSE;
	EnterCriticalSection(&c->lock);
	c->deadline = GetTickCount64() + COMMAND_MS;
	struct vdec_msg_hdr rsp;
	if (!send_hdr(c, VDEC_CMD_OPEN, VDEC_OPEN_TEMPORAL, 0, 0, 0, 0, codec) ||
	    !read_exact(c, &rsp, sizeof(rsp)) || rsp.magic != VDEC_MAGIC || rsp.payload_len)
		return finish(c, FALSE);
	if (rsp.cmd == VDEC_RSP_ERR && !rsp.session_id) {
		LeaveCriticalSection(&c->lock);
		return FALSE;
	}
	if (rsp.cmd != VDEC_RSP_OK || !rsp.session_id || rsp.session_id == c->session_id)
		return finish(c, FALSE);
	return finish(c, close_session(c, rsp.session_id)) && (rsp.extra & VDEC_FEAT_TEMPORAL);
}

/* One access unit. With display order it may answer with no frame yet, or with several. */
BOOL vdec_decode(struct vdec_conn *c, const void *au, uint32_t len, uint64_t pts, uint64_t dur,
		 vdec_frame_cb on_frame, void *ctx)
{
	if (!c || c->pipe == INVALID_HANDLE_VALUE || !au || !len || len > VDEC_MAX_AU)
		return FALSE;
	EnterCriticalSection(&c->lock);
	c->deadline = GetTickCount64() + COMMAND_MS;
	uint32_t dur32 = dur <= 0xffffffffu ? (uint32_t)dur : 0;
	uint32_t flags = (c->features & VDEC_FEAT_LZ4) && !c->compress ? VDEC_DECODE_RAW : 0;
	BOOL ok = send_hdr(c, VDEC_CMD_DECODE, c->session_id, len, pts, flags, 0, dur32);
	if (ok)
		ok = write_exact(c, au, len);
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
	c->deadline = GetTickCount64() + COMMAND_MS;
	BOOL ok = send_hdr(c, VDEC_CMD_DRAIN, c->session_id, 0, 0, 0, 0, 0) &&
		  read_frames(c, on_frame, ctx);
	return finish(c, ok);
}

/* Drops what the Mac side holds (a seek). */
BOOL vdec_flush(struct vdec_conn *c)
{
	if (!c || c->pipe == INVALID_HANDLE_VALUE)
		return FALSE;
	EnterCriticalSection(&c->lock);
	c->deadline = GetTickCount64() + COMMAND_MS;
	BOOL ok = send_hdr(c, VDEC_CMD_FLUSH, c->session_id, 0, 0, 0, 0, 0) &&
		  read_frames(c, NULL, NULL);
	return finish(c, ok);
}

void vdec_close(struct vdec_conn *c)
{
	if (!c)
		return;
	if (c->pipe != INVALID_HANDLE_VALUE) {
		EnterCriticalSection(&c->lock);
		c->deadline = GetTickCount64() + CLOSE_MS;
		close_session(c, c->session_id);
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
	free_io(c->io);
	free(c->scratch);
	DeleteCriticalSection(&c->lock);
	free(c);
}
