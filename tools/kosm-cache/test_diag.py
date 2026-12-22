# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
"""Usage: python3 -IB tools/kosm-cache/test_diag.py -v"""
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zlib

spec = importlib.util.spec_from_file_location("diag", Path(__file__).with_name("diag.py"))
diag = importlib.util.module_from_spec(spec)
spec.loader.exec_module(diag)


def png(width, height, rows, color=2):
    def chunk(name, body):
        return struct.pack(">I", len(body)) + name + body + struct.pack(">I", zlib.crc32(name + body))
    header = struct.pack(">IIBBBBB", width, height, 8, color, 0, 0, 0)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) +
            chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


class TraceTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.trace = Path(tmp.name) / "capture.trace"
        self.key = "a" * 32
        record = bytearray(104)
        record[24] = 70
        self.trace.write_text(f"P 1 {self.key} render built A B - {record.hex()}\n"
                              f"U 1000 42 17 {self.key} draw 64 64 28 1\n"
                              f"U 1001 43 18 {self.key} samples 64 64 18 2\n"
                              f"U 2500 42 17 {self.key} draw 64 64 28 3\n"
                              "L 2 - 7 0 refused\n"
                              "P 3 - compute refused - - - -\nU 9")

    def test_filters_apply_only_to_uses(self):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            active = diag.report(self.trace, pid=42, at_ms=1000)
        self.assertEqual(list(active.values()), [1])
        for tag in ("library error", "build error", "write/greater", "color=1"):
            self.assertIn(tag, out.getvalue())
        self.assertIn("incomplete", err.getvalue())
        self.assertNotIn("samples 64x64", out.getvalue())

    def test_wrong_schema_and_terminal_controls_fail_closed(self):
        for line in (b"\n", b"L 2 invalid\n", b"L 2 - 7 0 \x1b[31m\n",
                     b"U x 42 17 - draw 64 64 28 1\n", b"X 3\n",
                     b"P 1 " + self.key.encode() + b" render built A B - abcd\n"):
            self.trace.write_bytes(line)
            with self.assertRaisesRegex(ValueError, "line 1"):
                diag.report(self.trace)

    def test_limits_apply_before_filtering(self):
        with patch.object(diag, "MAX_ROWS", 2):
            with self.assertRaisesRegex(ValueError, "limit exceeded"):
                diag.report(self.trace, pid=99)
        self.trace.write_bytes(b"X" * (diag.MAX_LINE + 1))
        with self.assertRaisesRegex(ValueError, "limit exceeded"):
            diag.report(self.trace)

    def test_mesh_attachment_masks(self):
        record = bytearray(108)
        record[2] = 1
        record[22] = 4
        record[28] = record[30] = 70
        record[44] = 1
        record[51] = 15
        self.assertEqual(diag.describe("mesh", record.hex()), "color=1 blend=1 samples=4")
        self.assertEqual(diag.describe("compute", "-"), "-")


class RegionTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.image = Path(tmp.name) / "capture.png"

    def test_threshold_uses_all_three_colors_and_ignores_alpha(self):
        rgba = bytes([0, 0, 23, 12, 255, 0, 24, 0, 0])
        self.image.write_bytes(png(2, 1, rgba, color=6))
        command = [sys.executable, "-IB", diag.__file__, "roi", self.image,
                   "--region", "0", "0", "1", "1", "--region", "1", "0", "1", "1"]
        result = subprocess.run(command, capture_output=True, check=True, timeout=10)
        self.assertEqual(json.loads(result.stdout)["dark"], [1, 0])

    def test_all_png_filters(self):
        rows = [[10, 20, 30, 40, 50, 60], [10, 20, 30, 30, 30, 30],
                [4, 4, 4, 6, 6, 6], [7, 12, 17, 18, 18, 18], [4, 4, 4, 6, 6, 6]]
        for mode, encoded in enumerate(rows):
            row = bytearray(encoded)
            diag.unfilter(row, bytes([6, 16, 26, 34, 44, 54]), 3, mode)
            self.assertEqual(list(row), rows[0])

    def test_invalid_images_and_regions(self):
        valid = png(1, 1, b"\0abc")
        for data in (valid[:-1], valid[:-1] + b"!", png(1, 1, b"\5abc"),
                     png(1, 1, b"\0abc" * 1024), png(10000, 1, b"")):
            self.image.write_bytes(data)
            with self.assertRaises(ValueError):
                diag.measure(self.image, [(0, 0, 1, 1)], 24)
        self.image.write_bytes(valid)
        with self.assertRaisesRegex(ValueError, "region outside"):
            diag.measure(self.image, [(0, 0, 2, 1)], 24)


if __name__ == "__main__":
    unittest.main()
