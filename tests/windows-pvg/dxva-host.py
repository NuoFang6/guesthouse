# SPDX-License-Identifier: MIT
"""Compare the decoder escape's NV12 or P010 output with a software decode, one frame at a time."""
import ctypes as c
import io
from pathlib import Path
import runpy
import socket
import struct
import subprocess
import sys
import tempfile

import av
import numpy as np
from vdec_sim import pack_frame


def check_10bit_precision(raw, ten_bit):
    if not ten_bit:
        return
    # P010 stores 10-bit samples in bits 15..6; verify the low 2 bits of the
    # 10-bit value (bits 7..6, mask 0x00c0) are non-zero somewhere in the frame.
    samples = np.frombuffer(raw, dtype="<u2")
    assert (samples & 0x003f).max() == 0, "P010 low 6 padding bits must be zero"
    assert np.any(samples & 0x00c0), "expected genuine 10-bit P010 samples, not 8-bit shifted"


def compare(lib, hashes, frame, expected, count, ten_bit=False):
    ref_bytes = pack_frame(expected, ten_bit)
    assert frame.raw == ref_bytes, count
    if count == 0:
        check_10bit_precision(ref_bytes, ten_bit)
    print(f"{lib.reference_hash(ref_bytes, len(ref_bytes)):016x}", file=hashes)


def vp9(lib, fd, path, width, height, hashes, ten_bit=False):
    reference = av.CodecContext.create("vp9" if ten_bit else "libvpx-vp9", "r")
    reference.thread_count = 1
    frame = c.create_string_buffer(width * height * 3 if ten_bit else width * height * 3 // 2)
    stream = path.read_bytes()
    count = 0
    for line in Path(str(path) + ".idx").read_text().splitlines():
        pos, size, _ = map(int, line.split())
        unit = stream[pos:pos + size]
        (expected,) = reference.decode(av.Packet(unit))
        if count == 0:
            if not ten_bit and len(unit) <= 60 * 1024:
                assert lib.owners(fd, width, height, unit, len(unit), frame)
                assert frame.raw == expected.to_ndarray(format="nv12").tobytes()
                print("16 sessions, a rejected picture, partial upload and unread replies passed")
            assert lib.begin_fmt(fd, 3, width, height, 1 if ten_bit else 0)
        # Count padding in the same way as a short-slice submission.
        padded = unit + bytes(-size % 128)
        assert lib.vp9(padded, len(padded), frame), count
        compare(lib, hashes, frame, expected, count, ten_bit)
        count += 1
    assert lib.finish()
    print(path.name, count, "P010" if ten_bit else "NV12", "pictures identical to", reference.name)


def av1(lib, fd, path, width, height, hashes, index, ten_bit=False):
    reference = av.CodecContext.create("libdav1d", "r")
    reference.thread_count = 1
    stream = path.read_bytes()
    assert lib.begin_fmt(fd, 4, width, height, 1 if ten_bit else 0)
    records = index.read_bytes()
    assert records[:12] == b"DXA1" + struct.pack("<II", width, height)
    frame_bytes = width * height * 3 if ten_bit else width * height * 3 // 2
    frames = [c.create_string_buffer(frame_bytes) for _ in range(16)]

    def decoded():
        for at in range(12, len(records), 920):
            offset, size = struct.unpack_from("<II", records, at)
            params = records[at+8:at+920]
            index = params[16]
            if size:
                tile = struct.pack("<IIHHHBB", 0, size, 0, 0, 0, 255, 0)
                data = stream[offset:offset+size]
                assert len(params) == 912 and len(data) == size
                assert lib.av1(params, tile, 1, data, size, frames[index]), (at-12)//920
                if not params[284] & 4:
                    continue
            yield frames[index]

    def original():
        for line in Path(str(path) + ".idx").read_text().splitlines():
            pos, size, _ = map(int, line.split())
            yield from reference.decode(av.Packet(stream[pos:pos + size]))
        yield from reference.decode(None)

    count = 0
    for actual, expected in zip(decoded(), original(), strict=True):
        compare(lib, hashes, actual, expected, count, ten_bit)
        count += 1
    assert lib.finish()
    print(path.name, count, "P010" if ten_bit else "NV12", "pictures identical to", reference.name)


def av1_grid(lib, fd, path, ffmpeg):
    width, height = 7680, 4320
    subprocess.run([ffmpeg, "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i",
                    f"testsrc2=s={width}x{height}:r=1", "-frames:v", "1", "-c:v", "libaom-av1",
                    "-threads", "2", "-cpu-used", "8", "-tiles", "2x2", "-crf", "38", "-aom-params",
                    "enable-restoration=0:enable-cdef=0:enable-intrabc=0:enable-palette=0",
                    "-f", "obu", path], check=True)
    data = path.read_bytes()
    Path(str(path) + ".idx").write_text(f"0 {len(data)} 0\n")
    index = runpy.run_path(str(Path(__file__).with_name("av1-index.py")))
    seq = {}
    for _, end, offset, frame in index["trace"](ffmpeg, path, width, height):
        if frame["obu_type"] == 1:
            seq = frame
        if frame["obu_type"] == 6:
            break
    else:
        raise ValueError("Expected an AV1 frame OBU")
    assert frame["frame_type"] == 0 and not frame["tile_start_and_end_present_flag"]
    pp = index["picture"](seq, frame, 0, [255] * 8, width, height, grid=True)
    tiles = bytearray()
    for i in range(4):
        size = end - offset
        if i < 3:
            n = frame["tile_size_bytes_minus1"] + 1
            size = 1 + int.from_bytes(data[offset:offset+n], "little")
            offset += n
        assert 0 < size <= end - offset
        tiles.extend(struct.pack("<IIHHHBB", offset, size, i // 2, i % 2, 0, 255, 0))
        offset += size

    output = c.create_string_buffer(width * height * 3 // 2)
    assert lib.begin(fd, 4, width, height)
    assert lib.av1(bytes(pp), bytes(tiles), 4, data, len(data), output)
    assert lib.finish()
    reference = av.CodecContext.create("libdav1d", "r")
    reference.thread_count = 1
    (expected,) = reference.decode(av.Packet(data)) + reference.decode(None)
    assert output.raw == expected.to_ndarray(format="nv12").tobytes()
    print("AV1 7680x4320, four uniform tiles, identical to libdav1d")


if __name__ == "__main__":
    argv = sys.argv[1:]
    sim = False
    ten_bit = False
    while argv and argv[0] in ("--sim", "--10bit"):
        if argv.pop(0) == "--sim":
            sim = True
        else:
            ten_bit = True
    root, source = Path(argv[0]), Path(argv[1])
    lib = c.CDLL(str(root / "dxva-host.dylib"))
    lib.reference_hash.restype = c.c_uint64
    lib.probe.restype = c.c_uint32
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp, socket.socket(socket.AF_UNIX) as server:
        endpoint = str(Path(tmp) / "video")
        server.bind(endpoint)
        server.listen(1)
        server.settimeout(5)
        helper_cmd = ([sys.executable, str(Path(__file__).with_name("vdec_sim.py")), "--socket", endpoint]
                      if sim else [root / "guesthouse-vdec", "--socket", endpoint])
        helper = subprocess.Popen(helper_cmd)
        try:
            with server.accept()[0] as port, io.StringIO() as hashes:
                if argv[1] == "--av1-grid":
                    av1_grid(lib, port.fileno(), Path(tmp) / "grid.av1", argv[2])
                    sys.exit(0)
                if sim and ten_bit:
                    mask = lib.probe(port.fileno())
                    # Expect 8-bit H.264/HEVC/VP9/AV1 and 10-bit HEVC/VP9/AV1, no 10-bit H.264.
                    assert mask == 0x1c1e, f"unexpected probe mask {mask:#x}"
                args = lib, port.fileno(), source, int(argv[2]), int(argv[3]), hashes
                if len(argv) > 4:
                    av1(*args, Path(argv[4]), ten_bit=ten_bit)
                else:
                    vp9(*args, ten_bit=ten_bit)
                (root / (source.name + ".hashes")).write_text(hashes.getvalue())
        finally:
            helper.terminate()
            helper.wait(timeout=5)
