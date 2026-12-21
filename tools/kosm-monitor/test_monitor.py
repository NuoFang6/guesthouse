# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
# Usage: python3 -IB tools/kosm-monitor/test_monitor.py
from io import StringIO
import json
from pathlib import Path
import runpy
import tempfile
import unittest

monitor = runpy.run_path(str(Path(__file__).parent / "kit/monitor.py"))
live = monitor["LIVE"]
start = b"0\t-\t0\tstart 123 31\n"


class Monitor(unittest.TestCase):
    def test_limits_and_source(self):
        for invalid in [b"cost 42 100 0", b"cost 31 1001 0", b"gpu 31 101", b"gpu 32 88"]:
            with self.assertRaises(ValueError):
                live["Session"](StringIO()).packet(start + b"1\t-\t0\t" + invalid + b"\n", 0)

    def test_metrics_and_unavailable(self):
        session = live["Session"](StringIO())
        session.packet(start + b"1\t-\t0\tcost 31 125 10485760\n2\t-\t0\tgpu 31 -1\n", 0)
        data = session.summary("Live")
        self.assertEqual(data["history"]["cpu"], [12.5])
        self.assertEqual(data["history"]["ram"], [10])
        self.assertIn("Kein Messwert", live["dashboard"](data, True))
        session.packet(b"3\t-\t0\tgpu 31 67\n" * 100, 1)
        self.assertEqual(len(session.history["gpu"]), 90)
        self.assertIn("67 %", live["dashboard"](session.summary("Live"), True))

    def test_catalogue(self):
        library = runpy.run_path(str(Path(__file__).parent / "kit/library.py"))
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            run = root / "2026-01-03_121314_test"
            run.mkdir()
            (run / "profiles.html").touch()
            (run / "summary.json").write_text(json.dumps({"applications": [{"exe": "<demo>.exe"}]}))
            page = library["catalogue"](root, monitor["APPS"]["stream"]["regular_file"])
            self.assertIn("&lt;demo&gt;.exe", page.read_text())
            self.assertIn("12:13:14", page.read_text())
            self.assertNotIn("<demo>", page.read_text())

    def test_report(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            paths = [root / "a", root / "b"]
            for d in paths:
                d.mkdir()
                log = d / "umd-31-0x1234.log"
                log.write_text("umd process v=1 pid=31 umd=arm64 exe=Game.exe\n"
                               "umd12 frame 5 (15 us since the last): execute 1, draws 5\n")
            self.assertEqual(monitor["BENCH"]["diagnose"](paths[0])[0]["drawing"], ["D3D12"])
            self.assertIn("Game.exe", monitor["profile_report"](paths, root).read_text())
            self.assertTrue(json.loads((root / "summary.json").read_text())["comparison"])
            log.write_bytes(b"x" * 65537)
            with self.assertRaises(ValueError):
                monitor["APPS"]["profile"](log)


if __name__ == "__main__":
    unittest.main()
