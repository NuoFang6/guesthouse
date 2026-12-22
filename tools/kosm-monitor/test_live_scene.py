# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
# Usage: python3 -IB tools/kosm-monitor/test_live_scene.py
import argparse
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch

scene = runpy.run_path(str(Path(__file__).parent / "kit/live_scene.py"))
Scene = scene["Scene"]
GODOT = b"Project FPS: 58 (17.24 mspf)\r\n"


def frame(seq, ms, digest="1" * 16, generation=1, dark=None):
    line = f"fps uptime_ns={ms * 1000000} seq={seq} generation={generation} hash={digest}"
    if dark is not None:
        line += f" dark_permille={dark}"
    return (line + "\n").encode()


class SceneTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.image = Path(folder.name) / "frames"
        self.engine = Path(folder.name) / "engine"
        self.parser = argparse.ArgumentParser()
        scene["add_scene_args"](self.parser)

    def start(self, pid=8432):
        self.reader = Scene(self.parser.parse_args(["--scene-pid", str(pid), "--frame-log", str(self.image),
                                                   "--engine-log", str(self.engine)]))

    def append(self, path, block):
        with path.open("ab") as stream:
            stream.write(block)
        return self.reader.poll()

    def changes(self, *samples):
        return [r["feature"] for r in self.append(self.image, b"".join(samples))]

    def test_explicit_opt_in(self):
        self.assertEqual(Scene(self.parser.parse_args([])).poll(), [])
        argument = ["--frame-log", str(self.image)]
        for args in (argument, ["--scene-pid", "1"], argument + ["--scene-pid", "0"]):
            with self.assertRaises(ValueError):
                Scene(self.parser.parse_args(args))
        self.reader = Scene(self.parser.parse_args(argument + ["--scene-pid", "root"]))
        self.assertEqual(self.append(self.image, frame(1, 1))[0]["pid"], "root")

    def test_only_new_complete_allowed_lines(self):
        self.engine.write_bytes(GODOT + b"Private ")
        self.image.write_bytes(frame(1, 300))
        self.start()
        self.assertEqual(self.reader.poll(), [])
        self.assertEqual(self.append(self.engine, GODOT + b"Private\n" + GODOT[:-1]), [])
        self.assertEqual(self.append(self.engine, b"\n" + GODOT[:-2] + b" private\n"),
                         [dict(kind="engine", pid=8432, attribution="manual", feature="godot_fps", engine_fps=58)])
        self.assertEqual(self.append(self.image, frame(2, 400)[:-3]), [])
        result = self.append(self.image, frame(2, 400)[-3:])
        self.assertEqual(result[0]["seq"], 2)
        self.assertNotIn("hash", result[0])
        self.assertEqual(self.reader.poll(), [])

    def test_oversize_continuation_dropped(self):
        self.start()
        self.assertEqual(self.append(self.engine, b"x" * 65536), [])
        self.assertEqual(self.append(self.engine, GODOT), [])
        self.assertEqual(len(self.append(self.engine, GODOT)), 1)

    def test_strict_unity_error(self):
        self.start(4204)
        line = b"d3d12: failed to create D3D11On12 device (0x887A0020)."
        for bad in (line + b" private", line.replace(b"887A", b"007A"), b"private " + line):
            self.assertEqual(self.append(self.engine, bad + b"\n"), [])
        self.assertEqual(self.append(self.engine, line + b"\r\n"),
                         [dict(kind="engine", pid=4204, attribution="manual",
                               feature="d3d11on12_creation_failed", hresult="0x887a0020")])

    def test_lost_and_replaced(self):
        self.start()
        self.append(self.engine, GODOT)
        self.engine.write_bytes(b"")
        self.assertEqual(self.reader.poll()[0]["feature"], "source_lost")
        self.assertEqual(self.append(self.engine, GODOT), [])
        self.append(self.image, frame(1, 1))
        self.engine.replace(self.image)
        self.assertEqual(self.reader.poll()[0]["feature"], "source_lost")

    def test_no_follow(self):
        self.start()
        self.image.write_bytes(GODOT)
        self.engine.symlink_to(self.image)
        self.assertEqual([r["feature"] for r in self.reader.poll()], ["source_lost"])

    def test_burst_limit(self):
        self.start()
        events = self.append(self.engine, GODOT * 1000)
        self.assertEqual(len(events), 65)
        self.assertEqual(events[-1]["feature"], "source_overflow")
        self.assertEqual(self.append(self.engine, GODOT), [])

    def test_change_still_dark_and_recovery(self):
        self.start()
        self.assertEqual(self.changes(frame(1, 1), frame(2, 500), frame(3, 1000)), ["centre_sample"])
        self.assertEqual(self.changes(frame(4, 1001), frame(5, 1200)), ["centre_still"])
        self.assertEqual(self.changes(frame(6, 1250, "0"*16, dark=1000), frame(7, 1260, dark=989)),
                         ["centre_dark", "centre_changing"])

    def test_gap_resets(self):
        self.start()
        self.assertEqual(self.changes(frame(1, 1), frame(3, 800), frame(4, 1100), frame(5, 1300, generation=2),
                                      frame(6, 1500, "invalid"), frame(7, 1700, "invalid"), frame(8, 2000),
                                      frame(9, 4000), frame(10, 3999)),
                         ["centre_sample", "centre_gap", "centre_discontinuity", "centre_invalid",
                          "centre_sample", "centre_gap", "centre_discontinuity"])

    def test_no_samples_not_still(self):
        with patch("time.monotonic", return_value=0):
            self.start()
            self.changes(frame(1, 100))
        with patch("time.monotonic", return_value=3):
            self.assertEqual(self.changes(), ["centre_no_samples"])
            self.assertEqual(self.changes(), [])
            self.assertEqual(self.changes(frame(2, 1100)), ["centre_sample"])


if __name__ == "__main__":
    unittest.main()
