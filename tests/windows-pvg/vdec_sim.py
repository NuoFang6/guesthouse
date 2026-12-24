# SPDX-License-Identifier: MIT
"""Simulated guesthouse-vdec helper speaking vdec_proto.h over a Unix socket.

Supports 8-bit NV12 and 10-bit P010 (VDEC_OPEN_10BIT / VDEC_FEAT_10BIT) for
VP9 profile 0/2, AV1 profile 0 (8/10-bit), HEVC Main/Main10 and H.264 (8-bit).
Decodes the actual synthesized wire bitstreams with PyAV software decoders so
the Windows bitstream synthesis, vdec_mux framing, and P010 packing can be
verified end to end without the Mac VideoToolbox helper.
"""
import argparse
import re
import socket
import struct
import sys

import av
import numpy as np

VDEC_MAGIC = 0x43454456
VDEC_CMD_OPEN = 1
VDEC_CMD_DECODE = 2
VDEC_CMD_FLUSH = 3
VDEC_CMD_CLOSE = 4
VDEC_RSP_OK = 0x81
VDEC_RSP_FRAME = 0x82
VDEC_RSP_DONE = 0x83
VDEC_RSP_ERR = 0x84

VDEC_OPEN_RESET = 0x4
VDEC_FEAT_RESET = 0x4
VDEC_OPEN_10BIT = 0x10
VDEC_FEAT_10BIT = 0x10

VDEC_MAX_AU = 16 << 20
HDR = struct.Struct("<9I")


def pack_p010(frame):
    """Pack a yuv420p10le VideoFrame into packed P010 rows (16-bit LE << 6)."""
    if frame.format.name != "yuv420p10le":
        raise ValueError(f"expected yuv420p10le, got {frame.format.name}")
    w, h = frame.width, frame.height
    cw, ch = (w + 1) // 2, (h + 1) // 2
    p0, p1, p2 = frame.planes
    y = np.frombuffer(p0, dtype="<u2").reshape(h, p0.line_size // 2)[:, :w]
    u = np.frombuffer(p1, dtype="<u2").reshape(ch, p1.line_size // 2)[:, :cw]
    v = np.frombuffer(p2, dtype="<u2").reshape(ch, p2.line_size // 2)[:, :cw]
    uv = np.empty((ch, cw * 2), dtype="<u2")
    uv[:, 0::2] = u << 6
    uv[:, 1::2] = v << 6
    return (y << 6).tobytes() + uv.tobytes()


def pack_frame(frame, ten_bit):
    if ten_bit:
        return pack_p010(frame)
    if frame.format.name != "yuv420p":
        raise ValueError(f"expected yuv420p, got {frame.format.name}")
    return frame.to_ndarray(format="nv12").tobytes()


def _unescape(b):
    return b.replace(b"\x00\x00\x03", b"\x00\x00")


def _escape(b):
    out = bytearray()
    for x in b:
        if x <= 3 and out[-2:] == b"\x00\x00":
            out.append(3)
        out.append(x)
    return bytes(out)


class _BitReader:
    def __init__(self, data):
        self.b, self.p = data, 0

    def u(self, n):
        v = 0
        for _ in range(n):
            v = (v << 1) | ((self.b[self.p >> 3] >> (7 - (self.p & 7))) & 1)
            self.p += 1
        return v

    def ue(self):
        z = 0
        while not self.u(1):
            z += 1
        return ((1 << z) - 1 + self.u(z)) if z else 0


def _validate_and_patch_hevc(payload, ten_bit):
    """Validate VPS profile_idc and SPS bit depth, and zero sps_max_num_reorder_pics
    so libavcodec emits B-frames immediately in decode order (like VideoToolbox)."""
    want_profile = 2 if ten_bit else 1
    want_depth = 2 if ten_bit else 0
    parts = re.split(b"(\x00\x00\x00?\x01)", payload)
    out = bytearray()
    saw_vps = saw_sps = False
    for i in range(1, len(parts), 2):
        sc, nal = parts[i], parts[i + 1]
        if len(nal) < 2:
            out.extend(sc + nal)
            continue
        ntype = (nal[0] >> 1) & 0x3f
        if ntype == 32:
            rbsp = _unescape(nal[2:])
            if len(rbsp) < 5 or (rbsp[4] & 0x1f) != want_profile:
                raise ValueError("HEVC VPS profile mismatch")
            saw_vps = True
        elif ntype == 33:
            rbsp = _unescape(nal[2:])
            r = _BitReader(rbsp)
            r.u(4)
            max_sub = r.u(3)
            r.u(1)
            if (r.u(8) & 0x1f) != want_profile:
                raise ValueError("HEVC SPS profile mismatch")
            r.u(88)
            sub_p = [r.u(1) for _ in range(max_sub)]
            sub_l = [r.u(1) for _ in range(max_sub)]
            if max_sub > 0:
                for _ in range(8 - max_sub):
                    r.u(2)
            for k in range(max_sub):
                if sub_p[k]:
                    r.u(88)
                if sub_l[k]:
                    r.u(8)
            r.ue()
            chroma = r.ue()
            if chroma == 3:
                r.u(1)
            r.ue()
            r.ue()
            if r.u(1):
                for _ in range(4):
                    r.ue()
            bd_y = r.ue()
            bd_c = r.ue()
            if bd_y != want_depth or bd_c != want_depth:
                raise ValueError(f"HEVC SPS bit depth mismatch: {bd_y},{bd_c} != {want_depth}")
            r.ue()
            ord_present = r.u(1)
            start_i = 0 if ord_present else max_sub
            bits = "".join(f"{x:08b}" for x in rbsp)
            pieces = []
            cur = 0
            for _ in range(start_i, max_sub + 1):
                r.ue()
                p0 = r.p
                r.ue()
                p1 = r.p
                pieces.append(bits[cur:p0] + "1")
                cur = p1
                r.ue()
            pieces.append(bits[cur:])
            nb = "".join(pieces)
            trail = nb.rfind("1")
            nb = nb[:trail + 1]
            nb += "0" * (-len(nb) % 8)
            nal = nal[:2] + _escape(int(nb, 2).to_bytes(len(nb) // 8, "big"))
            saw_sps = True
        out.extend(sc + nal)
    if not (saw_vps and saw_sps):
        raise ValueError("HEVC unit missing VPS or SPS")
    return bytes(out)


def _recv_exact(sock, n):
    buf = bytearray()
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            return None
        buf.extend(chunk)
    return bytes(buf)


def _send_hdr(sock, cmd, sid=0, payload_len=0, pts_lo=0, pts_hi=0, w=0, h=0, extra=0):
    sock.sendall(HDR.pack(VDEC_MAGIC, cmd, sid, payload_len, pts_lo, pts_hi, w, h, extra))


class _Session:
    def __init__(self, codec, ten_bit):
        self.codec = codec
        self.ten_bit = ten_bit
        name = {1: "h264", 2: "hevc", 3: "vp9", 4: "libdav1d"}[codec]
        self.ctx = av.CodecContext.create(name, "r")
        self.ctx.thread_count = 1
        if codec in (1, 2):
            self.ctx.flags |= av.codec.context.Flags.low_delay

    def decode(self, payload):
        if self.codec == 3:
            want = 0x90 if self.ten_bit else 0x80
            if not payload or (payload[0] & 0xf0) != want:
                raise ValueError("VP9 profile header mismatch")
        elif self.codec == 2:
            payload = _validate_and_patch_hevc(payload, self.ten_bit)
        frames = self.ctx.decode(av.Packet(payload))
        if not frames:
            raise ValueError("no frame decoded")
        frame = frames[-1]
        raw = pack_frame(frame, self.ten_bit)
        return frame.width, frame.height, raw


def serve(endpoint, refuse_10bit=()):
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.connect(endpoint)
    sessions = {}
    next_id = 1
    try:
        while True:
            raw_hdr = _recv_exact(sock, HDR.size)
            if not raw_hdr:
                break
            magic, cmd, sid, plen, pts_lo, pts_hi, w, h, extra = HDR.unpack(raw_hdr)
            if magic != VDEC_MAGIC or plen > VDEC_MAX_AU:
                break
            payload = _recv_exact(sock, plen) if plen else b""
            if plen and payload is None:
                break

            if cmd == VDEC_CMD_OPEN:
                flags = sid
                codec = extra
                ten_bit = bool(flags & VDEC_OPEN_10BIT)
                if flags & VDEC_OPEN_RESET:
                    sessions.clear()
                if (codec not in (1, 2, 3, 4) or len(sessions) >= 16 or
                        (ten_bit and (codec == 1 or codec in refuse_10bit))):
                    _send_hdr(sock, VDEC_RSP_ERR, extra=1)
                    continue
                session_id = next_id
                next_id += 1
                sessions[session_id] = _Session(codec, ten_bit)
                feat = 0
                if flags & VDEC_OPEN_RESET:
                    feat |= VDEC_FEAT_RESET
                if ten_bit:
                    feat |= VDEC_FEAT_10BIT
                _send_hdr(sock, VDEC_RSP_OK, sid=session_id,
                          pts_lo=pts_lo if (flags & VDEC_OPEN_RESET) else 0,
                          pts_hi=pts_hi if (flags & VDEC_OPEN_RESET) else 0,
                          w=w, h=h, extra=feat)
            elif cmd == VDEC_CMD_CLOSE:
                if sid not in sessions:
                    _send_hdr(sock, VDEC_RSP_ERR, sid=sid, extra=2)
                else:
                    del sessions[sid]
                    _send_hdr(sock, VDEC_RSP_DONE, sid=sid)
            elif cmd == VDEC_CMD_FLUSH:
                if sid not in sessions:
                    _send_hdr(sock, VDEC_RSP_ERR, sid=sid, extra=2)
                else:
                    _send_hdr(sock, VDEC_RSP_DONE, sid=sid)
            elif cmd == VDEC_CMD_DECODE:
                sess = sessions.get(sid)
                if not sess:
                    _send_hdr(sock, VDEC_RSP_ERR, sid=sid, extra=2)
                    continue
                try:
                    fw, fh, raw = sess.decode(payload)
                except Exception:
                    _send_hdr(sock, VDEC_RSP_ERR, sid=sid, extra=3)
                    continue
                _send_hdr(sock, VDEC_RSP_FRAME, sid=sid, payload_len=len(raw),
                          pts_lo=pts_lo, pts_hi=pts_hi, w=fw, h=fh)
                sock.sendall(raw)
                _send_hdr(sock, VDEC_RSP_DONE, sid=sid)
            else:
                _send_hdr(sock, VDEC_RSP_ERR, sid=sid, extra=4)
    finally:
        sock.close()


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("--socket", required=True)
    p.add_argument("--refuse-10bit", default="", help="comma-separated codec numbers refusing 10-bit")
    args = p.parse_args()
    refuse = tuple(int(x) for x in args.refuse_10bit.split(",") if x)
    serve(args.socket, refuse_10bit=refuse)
