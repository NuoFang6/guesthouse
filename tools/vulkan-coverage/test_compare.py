# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
"""Usage: python3 -B test_compare.py (no GPU or Vulkan installation needed)."""

from contextlib import redirect_stdout
import io
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest

import compare
import in_vm


class Coverage(unittest.TestCase):
    def test_strip_and_hole(self):
        self.assertEqual(compare.ideal(0, 0, "nearest"), (True, 0, 33 / 64))
        self.assertEqual(compare.ideal(1, 0, "nearest"), (True, 1, 33 / 64))
        self.assertEqual(compare.ideal(3, 0, "nearest"), (False, 0, 33 / 64))

    def test_cutoff_accepts_both_coherent_decisions(self):
        expected = compare.ideal(1, 0, "edge")
        self.assertEqual(expected, (True, 514 / 1024, 0.5))
        self.assertTrue(compare.valid((0, 255, 128, 128, 0.75), "edge", *expected))
        self.assertTrue(compare.valid((255, 0, 127, 64, 0.5), "edge", *expected))
        for bad in ((0, 255, 128, 128, 0.5), (255, 0, 127, 64, 0.75),
                    (0, 255, 128, 64, 0.75), (0, 255, 128, 128, float("nan"))):
            self.assertFalse(compare.valid(bad, "edge", *expected))
        self.assertFalse(compare.valid((255, 0, 127, 64, 0.5), "manual", *expected))

    def test_depth_and_length(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            data = bytes((0, 255, 1, 2)) * compare.PIXELS + struct.pack("<f", 0.75) * compare.PIXELS
            file = folder / "test.bin"
            file.write_bytes(data)
            self.assertEqual(next(compare.pixels(compare.read(folder, "test"))), (0, 255, 1, 2, 0.75))
            for invalid in (data[:-1], data + b"x"):
                file.write_bytes(invalid)
                with self.assertRaises(ValueError):
                    compare.read(folder, "test")

    def test_repeat_and_prepass_policy(self):
        def plane(mode):
            colour, depth = bytearray(), bytearray()
            for index in range(compare.PIXELS):
                y, x = divmod(index, compare.SIDE)
                inside, alpha, cutoff = compare.ideal(x, y, mode)
                front = inside and alpha >= cutoff
                level = min(1, max(0, 0.5 + 128 * (alpha - 0.5)))
                colour.extend((0 if front else 255, 255 if front else 0,
                               round(255 * alpha), round(255 * level)))
                depth.extend(struct.pack("<f", 0.75 if front else 0.5))
            return colour + depth

        with tempfile.TemporaryDirectory() as tmp, redirect_stdout(io.StringIO()):
            folder = Path(tmp)
            for name in compare.CASES:
                (folder / (name + ".bin")).write_bytes(plane(name))
            linear = plane("linear")
            for name in compare.PREPASSES:
                (folder / (name + ".bin")).write_bytes(linear)
            repeat = plane("edge")
            (folder / "edge-repeat.bin").write_bytes(repeat)
            self.assertEqual(compare.inspect(folder, True)[1], 0)
            linear[0] ^= 1
            (folder / "mixed.bin").write_bytes(linear)
            self.assertEqual(compare.inspect(folder, False)[1], 0)
            self.assertEqual(compare.inspect(folder, True)[1], 1)
            repeat[0] ^= 1
            (folder / "edge-repeat.bin").write_bytes(repeat)
            self.assertEqual(compare.inspect(folder, False)[1], 1)
            linear[-1] ^= 1
            (folder / "mixed-off.bin").write_bytes(linear)
            self.assertEqual(compare.inspect(folder, False)[1], 2)

    def test_vm_output(self):
        output = io.StringIO()
        with subprocess.Popen([sys.executable, "-c", "print('\\x1b[2J')"], stdout=subprocess.PIPE) as proc:
            with redirect_stdout(output):
                self.assertEqual(in_vm.receive(proc), 0)
        self.assertEqual(output.getvalue(), "\\x1b[2J\n")
        with subprocess.Popen([sys.executable, "-c", f"print('x' * {in_vm.LIMIT})"],
                              stdout=subprocess.PIPE) as proc:
            with self.assertRaises(ValueError):
                in_vm.receive(proc)


if __name__ == "__main__":
    unittest.main()
