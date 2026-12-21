#!/usr/bin/env python3
# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
# Usage: python3 -I tools/kosm-cache/diag.py report capture.trace [--pid PID]
"""Summarize saved Kosm P/L/U records or measure dark pixels in PNG regions.

The trace format has no version header. See README.md for the accepted layout.
This reader never sends instructions to a running graphics process.
"""
import argparse
from collections import Counter
import json
from pathlib import Path
import re
import struct
import sys
import zlib


MAX_ROWS = 200_000
MAX_LINE = 1024
WINDOW_MS = 550
KEY = re.compile(r"[0-9a-fA-F]{32}")
COMPARE = "never less equal lequal greater unequal gequal always".split()
DEPTH_WRITE = 8
DEPTH_ENABLED = 16
# Byte offsets in the normalized render and mesh descriptors.
LAYOUT = {"render": (24, 17), "mesh": (28, 22)}
ATTACHMENTS = 8
FORMAT_BYTES = 2
BLEND_BYTES = 8
MASK_OFFSET = 7
MASK_PRESENT = 1

PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
PNG_HEADER = struct.Struct(">IIBBBBB")
MAX_PNG_BYTES = 32 * 1024 * 1024
MAX_PIXELS = 8 * 1024 * 1024
MAX_SIDE = 8192
MAX_REGIONS = 8


def describe(kind, raw):
    if kind not in (*LAYOUT, "compute", "unknown"):
        raise ValueError("unknown pipeline kind")
    if raw == "-" or kind == "compute":
        return "-"
    if kind not in LAYOUT:
        raise ValueError("unexpected pipeline descriptor")
    offset, sample_offset = LAYOUT[kind]
    record = bytes.fromhex(raw)
    blend = offset + ATTACHMENTS * FORMAT_BYTES
    if len(record) != blend + ATTACHMENTS * BLEND_BYTES:
        raise ValueError("wrong descriptor size")
    writes = blends = 0
    for i, fmt in enumerate(struct.unpack_from("<8H", record, offset)):
        entry = blend + i * BLEND_BYTES
        mask = record[entry + MASK_OFFSET] & 15
        if fmt and (not record[2] & MASK_PRESENT or mask):
            writes += 1
            blends += bool(record[entry])
    return f"color={writes} blend={blends} samples={record[sample_offset] or 1}"


def rows(path):
    if not path.is_file():
        raise ValueError("expected a regular trace file")
    with path.open("rb") as stream:
        index = 0
        while line := stream.readline(MAX_LINE + 1):
            index += 1
            if len(line) > MAX_LINE or index > MAX_ROWS:
                raise ValueError(f"trace limit exceeded at line {index}")
            if not line.endswith(b"\n"):
                print("ignoring incomplete final trace line", file=sys.stderr)
                break
            text = line[:-1].removesuffix(b"\r").decode("ascii").replace("\t", " ")
            fields = text.split()
            if not fields or not text.isprintable():
                raise ValueError(f"invalid text at line {index}")
            yield index, fields


def number(token):
    if not token.isdecimal() or len(token) > 20:
        raise ValueError("expected an unsigned decimal field")
    return int(token)


def report(path, pid=None, at_ms=None, window_ms=WINDOW_MS):
    builds = {}
    counts = Counter()
    active = Counter()
    index = 0
    for index, fields in rows(path):
        try:
            if fields[0] == "P":
                _, ms, key, kind, status, a, b, c, data = fields
                number(ms)
                if not KEY.fullmatch(key) and (key != "-" or status == "built"):
                    raise ValueError("bad pipeline key")
                counts[status] += 1
                if key != "-":
                    builds[key] = (kind, a, b, c, describe(kind, data))
                if status != "built":
                    print("build error", ms, key, kind, status, a, b, c)
            elif fields[0] == "U":
                _, ms, guest, serial, key, action, w, h, depth, calls = fields
                for token in (ms, guest, serial, w, h, depth, calls):
                    number(token)
                if not KEY.fullmatch(key):
                    raise ValueError("bad pipeline key")
                if pid is not None and int(guest) != pid:
                    continue
                if at_ms is not None and abs(int(ms) - at_ms) > window_ms:
                    continue
                active[guest, serial, key, action, w, h, int(depth)] += 1
            elif fields[0] == "L" and len(fields) == 6:
                number(fields[1])
                print("library error", *fields[1:])
                counts["library_refused"] += 1
            else:
                raise ValueError("unknown record")
        except ValueError as error:
            raise ValueError(f"trace line {index}: {error}") from error

    print("all builds", dict(counts), "unique keys", len(builds))
    if index == MAX_ROWS:
        print("trace limit reached", file=sys.stderr)
    print("guest serial pipeline action target depth samples_seen kind attachments shader_libraries")
    for (guest, serial, key, action, w, h, depth), n in active.most_common():
        kind, a, b, c, state = builds.get(key, ("unknown", "-", "-", "-", "-"))
        depth_op = "-"
        if depth & DEPTH_ENABLED:
            depth_op = ("write/" if depth & DEPTH_WRITE else "read/") + COMPARE[depth & 7]
        print(guest, serial, key, action, f"{w}x{h}", depth_op, n, kind,
              state, a[:16], b[:16], c[:16])
    return active


def png_data(path):
    """Read only non-interlaced, 8-bit RGB or RGBA screenshots."""
    if not path.is_file() or path.stat().st_size > MAX_PNG_BYTES:
        raise ValueError("expected a regular PNG of at most 32 MiB")
    with path.open("rb") as stream:
        data = stream.read(MAX_PNG_BYTES + 1)
    if len(data) > MAX_PNG_BYTES or not data.startswith(PNG_SIGNATURE):
        raise ValueError("invalid or oversized PNG")
    pos = len(PNG_SIGNATURE)
    encoded = bytearray()
    header = None
    while pos + 12 <= len(data):
        size, kind = struct.unpack_from(">I4s", data, pos)
        pos += 8
        end = pos + size
        if end + 4 > len(data):
            raise ValueError("truncated PNG chunk")
        checksum, = struct.unpack_from(">I", data, end)
        if zlib.crc32(data[pos-4:end]) != checksum:
            raise ValueError("bad PNG checksum")
        if header is None:
            if kind != b"IHDR" or size != PNG_HEADER.size:
                raise ValueError("missing PNG header")
            header = PNG_HEADER.unpack_from(data, pos)
            w, h, bits, color, compression, filtering, interlace = header
            if not (0 < w <= MAX_SIDE and 0 < h <= MAX_SIDE and w * h <= MAX_PIXELS):
                raise ValueError("unsupported PNG dimensions")
            if bits != 8 or color not in (2, 6) or compression or filtering or interlace:
                raise ValueError("expected non-interlaced 8-bit RGB or RGBA")
            channels = 3 if color == 2 else 4
        elif kind == b"IDAT":
            encoded.extend(data[pos:end])
        elif kind == b"IEND" and size == 0 and end + 4 == len(data):
            expected = h * (1 + w * channels)
            decoder = zlib.decompressobj()
            raw = decoder.decompress(encoded, expected + 1)
            if len(raw) != expected or not decoder.eof or decoder.unused_data:
                raise ValueError("unexpected PNG data length")
            return w, h, channels, raw
        elif kind == b"acTL" or (kind != b"PLTE" and not kind[0] & 32):
            raise ValueError("unsupported PNG chunk")
        pos = end + 4
    raise ValueError("missing PNG end")


def unfilter(row, prior, channels, mode):
    if mode == 0:
        return
    if mode > 4:
        raise ValueError("unknown PNG row filter")
    for i, byte in enumerate(row):
        left = row[i - channels] if i >= channels else 0
        above = prior[i]
        if mode == 1:
            predict = left
        elif mode == 2:
            predict = above
        elif mode == 3:
            predict = (left + above) // 2
        else:
            corner = prior[i - channels] if i >= channels else 0
            estimate = left + above - corner
            predict = min((left, above, corner), key=lambda x: abs(x - estimate))
        row[i] = (byte + predict) & 255


def measure(path, regions, threshold):
    w, h, channels, raw = png_data(path)
    for x, y, width, height in regions:
        if min(x, y) < 0 or min(width, height) <= 0 or x + width > w or y + height > h:
            raise ValueError(f"region outside {w}x{h} image")
    stride = w * channels
    prior = bytearray(stride)
    counts = [0] * len(regions)
    for y in range(h):
        start = y * (stride + 1)
        row = bytearray(raw[start+1:start+1+stride])
        unfilter(row, prior, channels, raw[start])
        for i, (x, top, width, height) in enumerate(regions):
            if top <= y < top + height:
                counts[i] += sum(max(row[p:p+3]) < threshold
                                 for p in range(x * channels, (x + width) * channels, channels))
        prior = row
    return counts


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="op", required=True)
    view = commands.add_parser("report", help="read a saved trace")
    view.add_argument("trace", type=Path)
    view.add_argument("--pid", type=int, help="filter uses by guest process")
    view.add_argument("--at-ms", type=int, help="Unix timestamp in milliseconds")
    view.add_argument("--window-ms", type=int, default=WINDOW_MS,
                      help="time on either side of --at-ms (default 550)")
    roi = commands.add_parser("roi", help="count dark pixels in one or more rectangles")
    roi.add_argument("images", nargs="+", type=Path)
    roi.add_argument("--region", type=int, nargs=4, metavar=("X", "Y", "WIDTH", "HEIGHT"),
                     action="append", required=True)
    roi.add_argument("--threshold", type=int, default=24,
                     help="all three RGB values must be below this threshold (default 24)")
    args = parser.parse_args()
    try:
        if args.op == "report":
            if args.window_ms < 0:
                parser.error("expected a nonnegative time window")
            report(args.trace, args.pid, args.at_ms, args.window_ms)
        else:
            if len(args.region) > MAX_REGIONS or not 1 <= args.threshold <= 256:
                parser.error("expected at most eight regions and a threshold from 1 to 256")
            for image in args.images:
                dark = measure(image, args.region, args.threshold)
                print(json.dumps({"image": str(image), "dark": dark}))
    except (ValueError, OSError, zlib.error, struct.error) as error:
        parser.exit(1, f"{parser.prog}: {ascii(str(error))}\n")


if __name__ == "__main__":
    main()
