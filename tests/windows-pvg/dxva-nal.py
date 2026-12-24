# SPDX-License-Identifier: MIT
"""Construct short-slice buffers from the NAL units of a reproducible test stream."""
import ctypes as c
from fractions import Fraction
from pathlib import Path
import re
import socket
import struct
import subprocess
import sys
import tempfile

import av
import numpy as np
from vdec_sim import pack_frame


def packets(name, width, height, count=60):
    ten_bit = name == "hevc10"
    codec = "libx264" if name == "h264" else "libx265"
    enc = av.CodecContext.create(codec, "w")
    enc.width, enc.height = width, height
    enc.time_base = Fraction(1, 60 if width >= 3840 else 30)
    enc.pix_fmt = "yuv420p10le" if ten_bit else "yuv420p"
    enc.thread_count = 1
    if name == "h264":
        settings = {"x264-params": "ref=4:bframes=3:slices=2:scenecut=0:keyint=45"}
    elif ten_bit and width >= 3840:
        # Match preset=medium's SPS/PPS feature flags (SAO, signhide, weightp,
        # aq-mode=2, strong-intra-smoothing) while keeping 4K encode fast.
        settings = {"x265-params": "pools=2:no-wpp=1:frame-threads=1:log-level=error:scenecut=0:keyint=60:"
                                   "profile=main10:me=dia:subme=0:rd=2:b-adapt=0:rc-lookahead=10:ref=3:bframes=3"}
    elif ten_bit:
        settings = {"x265-params": "pools=none:frame-threads=1:log-level=error:scenecut=0:keyint=45:profile=main10"}
    else:
        settings = {"x265-params": "pools=none:frame-threads=1:log-level=error:scenecut=0:keyint=45"}
    enc.options = {"preset": "medium", **settings}
    if ten_bit:
        yy, xx = np.indices((height, width))
        cy, cx = yy[::2, ::2], xx[::2, ::2]
        for i in range(count):
            pic = av.VideoFrame(width, height, "yuv420p10le")
            y = ((xx * 3 + yy * 5 + i * 19 + ((xx - i * 3) ** 2 + yy ** 2 < 3600) * 250) % 876 + 64).astype("<u2")
            u = ((cx * 2 + cy * 3 + i * 13) % 896 + 64).astype("<u2")
            v = ((cx * 5 + cy * 2 + i * 17) % 896 + 64).astype("<u2")
            pic.planes[0].update(y.tobytes())
            pic.planes[1].update(u.tobytes())
            pic.planes[2].update(v.tobytes())
            pic.pts = i
            yield from enc.encode(pic)
    else:
        yy, xx = np.indices((height * 3 // 2, width))
        for i in range(count):
            buf = ((xx//9 + yy//17 + i*2 + ((xx-i*3)**2 + yy**2 < 3600)*75) % 225 + 16).astype(np.uint8)
            pic = av.VideoFrame.from_ndarray(buf, format=enc.pix_fmt)
            pic.pts = i
            yield from enc.encode(pic)
    yield from enc.encode(None)


def headers(ffmpeg, stream):
    result = subprocess.run([ffmpeg, "-nostdin", "-hide_banner", "-nostats", "-threads", "1",
                             "-f", "hevc", "-i", "-", "-c:v", "copy", "-bsf:v", "trace_headers",
                             "-f", "null", "-"], input=b"".join(map(bytes, stream)), capture_output=True, check=True)
    records = []
    for line in result.stderr.decode().splitlines():
        if "Slice Segment Header" in line:
            records.append({})
        elif records and " = " in line and "trace_headers" in line:
            _, _, _, at, field, *rest = line.split()
            records[-1].setdefault(field, (int(at), int(rest[-1])))
    assert len(records) == len(stream)
    return records


def use_sps(nal, fields, refs):
    # Express the same short-term reference set by index instead of in
    # the slice. The driver's only source for it is now the DXVA list.
    if "short_term_ref_pic_set_sps_flag" not in fields:
        return nal
    start, flag = fields["short_term_ref_pic_set_sps_flag"]
    assert not flag
    end = fields["slice_temporal_mvp_enabled_flag"][0]
    alignment = fields["alignment_bit_equal_to_one"][0]
    i = 0
    for side, label in enumerate(("negative", "positive")):
        distance = 0
        for j in range(fields[f"num_{label}_pics"][1]):
            distance += fields[f"delta_poc_s{side}_minus1[{j}]"][1] + 1
            assert i < 15
            refs[i] = distance if side else -distance
            refs[i+15] = fields[f"used_by_curr_pic_s{side}_flag[{j}]"][1]
            i += 1
    plain = nal.replace(b"\x00\x00\x03", b"\x00\x00")
    header = "".join(f"{n:08b}" for n in plain[:alignment//8+1])
    header = header[:start] + "1" + header[end:alignment+1]
    header += "0" * (-len(header) % 8)
    data = int(header, 2).to_bytes(len(header)//8, "big") + plain[alignment//8+1:]
    out = bytearray()
    for b in data:
        if b <= 3 and out[-2:] == b"\x00\x00":
            out.append(3)
        out.append(b)
    return bytes(out)


def check(lib, fd, name, ffmpeg=None, width=320, height=192, count=60, stem=None):
    ten_bit = name == "hevc10"
    dec_name = "h264" if name == "h264" else "hevc"
    stream = list(packets(name, width, height, count))
    fields = headers(ffmpeg, stream) if ffmpeg else None
    ref = av.CodecContext.create(dec_name, "r")
    ref.thread_count = 1
    original = [f for p in stream for f in ref.decode(p)] + ref.decode(None)
    assert len(original) == len(stream) == count
    assert lib.begin_fmt(fd, 1 if name == "h264" else 2, width, height, 1 if ten_bit else 0)
    frame_bytes = width * height * 3 if ten_bit else width * height * 3 // 2
    frame = c.create_string_buffer(frame_bytes)
    params = c.create_string_buffer(4096)
    lib.reference_hash.restype = c.c_uint64
    stream_bytes = bytearray()
    index = bytearray(struct.pack("<4sIII", b"DXN1", width, height, 1 if name == "h264" else 2))
    hashes = []
    for i, packet in enumerate(stream):
        data = bytearray()
        ctrl = bytearray()
        units = re.split(b"\x00\x00\x00?\x01", bytes(packet))
        refs = (c.c_int32 * 30)() if fields else None
        last = 0
        for nal in units:
            if not nal or ((nal[0] & 31) not in (1, 5) if name == "h264" else (nal[0] >> 1) > 31):
                continue
            if fields:
                nal = use_sps(nal, fields[i], refs)
            at = len(data)
            data.extend(b"\x00\x00\x01" + nal)
            last = len(data) - at
            ctrl.extend(struct.pack("<IIH", at, last, 0))
        assert ctrl
        extra = -len(data) % 128
        struct.pack_into("<I", ctrl, len(ctrl)-6, last + extra)
        data.extend(bytes(extra))
        args = bytes(ctrl), len(ctrl)//10, bytes(data), len(data), frame, params
        pp_size = lib.h264(*args) if name == "h264" else lib.hevc(*args, refs)
        assert 0 < pp_size <= len(params), i
        ref_frame = pack_frame(original[packet.pts], ten_bit)
        if ten_bit and i == 0:
            samples = np.frombuffer(ref_frame, dtype="<u2")
            assert (samples & 0x003f).max() == 0 and np.any(samples & 0x00c0), "expected genuine 10-bit P010"
        assert frame.raw == ref_frame, (i, packet.pts)
        hashes.append(f"{lib.reference_hash(ref_frame, len(ref_frame)):016x}\n")
        index.extend(struct.pack("<IIII", len(stream_bytes), len(data), pp_size, len(ctrl)))
        index.extend(params.raw[:pp_size])
        index.extend(ctrl)
        stream_bytes.extend(data)
    assert lib.finish()
    prefix = stem or name
    base = prefix + ("-sps" if fields else "") + ".nal"
    (root / base).write_bytes(stream_bytes)
    (root / (base + ".dxva")).write_bytes(index)
    (root / (base + ".hashes")).write_text("".join(hashes))
    print(prefix, "with SPS reference sets" if fields else "short slices", len(stream),
          "P010" if ten_bit else "NV12", "pictures identical to", ref.name)


if __name__ == "__main__":
    argv = sys.argv[1:]
    sim = False
    size_4k = False
    while argv and argv[0] in ("--sim", "--4k60"):
        flag = argv.pop(0)
        if flag == "--sim":
            sim = True
        else:
            size_4k = True
    root = Path(argv[0])
    codec_arg = argv[1]
    ffmpeg = argv[2] if len(argv) > 2 else None
    lib = c.CDLL(str(root / "dxva-host.dylib"))
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp, socket.socket(socket.AF_UNIX) as server:
        endpoint = str(Path(tmp) / "video")
        server.bind(endpoint)
        server.listen(1)
        server.settimeout(5)
        helper_cmd = ([sys.executable, str(Path(__file__).with_name("vdec_sim.py")), "--socket", endpoint]
                      if sim else [root / "guesthouse-vdec", "--socket", endpoint])
        helper = subprocess.Popen(helper_cmd)
        try:
            with server.accept()[0] as port:
                if size_4k:
                    check(lib, port.fileno(), codec_arg, None, 3840, 2160, 60, stem=codec_arg + "_4k60")
                else:
                    check(lib, port.fileno(), codec_arg)
                    if codec_arg in ("hevc", "hevc10") and ffmpeg:
                        check(lib, port.fileno(), codec_arg, ffmpeg)
        finally:
            helper.terminate()
            helper.wait(timeout=5)
