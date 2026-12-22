# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
"""Usage: python3 -IB tools/kosm-monitor/test_bench.py"""
from pathlib import Path
import runpy
import tempfile
import unittest

bench = runpy.run_path(str(Path(__file__).parent / "kit/kosm-bench"))
Log = bench["Log"]


def windows(upload=False, large=False):
    if large:
        yield "kosm-windows v=3 samples=21 warmup=3 tiles=1024"
    elif upload:
        yield "kosm-windows v=2 samples=9 warmup=2"
    yield "kosm-device adapter=Guesthouse-Kosmodrom pci=1af4:10f1 driver=0.3.239.0 api=d3d11 arch=arm64"
    if not large:
        for i in range(1, 10):
            for calls in ([64, 1] if i % 2 else [1, 64]):
                name = "single" if calls == 64 else "batched"
                yield (f"kosm-sample case=d3d11-{name} sample={i} draws={calls} "
                       f"record_ns={10*i} total_ns={100*i}")
    if upload or large:
        for i in range(1, 22 if large else 10):
            for name in (("discard", "append") if i % 2 else ("append", "discard")):
                yield (f"kosm-sample case=d3d11-{name} sample={i} draws={1024 if large else 64} "
                       f"record_ns={20*i} total_ns={200*i}")
    yield "kosm-bench PASS"


def linux(detailed=False, warmups=False):
    version = 3 if warmups else 2
    yield (f"kosm-linux v={version} samples=1 experiment=driver order=BAAB" if detailed else
           "kosm-linux v=1 samples=1 experiment=multi")
    yield "Linux test"
    for name in ("driver.so", "libgallium-27.0.0-devel.so", "geometry", "quad",
                 "geometry.frag.spv", "geometry.vert.spv"):
        yield "0" * 64 + "  " + name
    if detailed:
        yield "1" * 64 + "  candidate.so"
    pid = 0
    for run, variant in enumerate("BAAB" if detailed else "ABBA", 1):
        for mode, calls, stride in (("single", 64, 0), ("packed", 8, 8), ("growth", 32, 24)):
            yield f"kosm-run run={run} variant={variant} mode={mode}"
            yield f"mode={mode} calls={calls} stride={stride}"
            yield "kosm-device test, driver KosmicKrisp, version 1, test"
            pid += 1
            yield "kosm-pipeline count=4 create_ns=123" + (f" process_ns=150 pid={pid}" if detailed else "")
            if warmups:
                for i in (1, 2):
                    yield (f"kosm-warmup case=vk-{mode} sample={i} draws={calls} record_ns=5 total_ns=500 "
                           "submit_ns=10 record_cpu_ns=6 submit_cpu_ns=0 wait_cpu_ns=4")
            yield "geometry PASS tests=64 failed=0 pixels=1048576 mismatches=0"
            yield (f"kosm-sample case=vk-{mode} sample=1 draws={calls} record_ns=5 total_ns={run * 100}" +
                   (" submit_ns=10 record_cpu_ns=6 submit_cpu_ns=0 wait_cpu_ns=4" if detailed else ""))
            yield "kosm-bench PASS"
            yield bench["GROWTH" if mode == "growth" else "ATLAS"] + "  atlas.rgba"
        if run <= 2:
            for mode, (n, digest) in bench["QUADS"].items():
                yield f"kosm-check mode={mode}"
                yield "renderer=zink Vulkan (MESA_KOSMICKRISP)"
                for i in range(n):
                    yield f"row={i} case=fixture mismatches=0"
                if mode == "xfb":
                    yield "feedback 4 5 7 5 6 7 -1 -1"
                yield f"quad PASS rows={n} mismatches=0 xfb=" + ("PASS" if mode == "xfb" else "off")
                yield digest + "  quad.rgba"
    yield "kosm-linux PASS"


class TestBenchmark(unittest.TestCase):
    def test_linked(self):
        text = "\n".join(line for line in linux(True, True) if not line.endswith("candidate.so"))
        text = text.replace("experiment=driver", "experiment=linked")
        self.assertEqual(Log(text).summary()["experiment"], "linked")
        with self.assertRaises(ValueError):
            Log(text.replace("v=3", "v=2")).summary()

    def test_windows(self):
        for log in [windows(), windows(upload=True), windows(large=True)]:
            data = list(log)
            self.assertEqual(Log("\n".join(data)).summary()["platform"], "windows11")
            with self.assertRaises(ValueError):
                Log("\n".join(data[:-1])).summary()

    def test_changes_and_gaps(self):
        with tempfile.TemporaryDirectory() as folder:
            def measure(seq):
                log = Path(folder) / "window.log"
                rows = [f"fps uptime_ns={t} seq={i} generation=1 hash={v:016x}"
                        for i, t, v in seq]
                log.write_text("\n".join(rows))
                return bench["fps_report"](Path(folder), (1, 4))
            rows = [(1, 1, 5), (2, 10000001, 7), (3, 20000001, 7), (4, 50000001, 3)]
            result = measure(rows)
            self.assertEqual((result["fps"], result["p95_ms"], result["duplicates"]), (40, 40, 1))
            self.assertIn("40.00 Mac", bench["frame_page"](result))
            partial = measure(rows[:2]+rows[3:])
            self.assertFalse(partial["complete"])
            self.assertIn("incomplete", bench["frame_page"](partial))
            for invalid in [rows[:-1], rows[::-1], rows[:1] + [(4, 1, 1)], [(1, 1, 1), (4, 10**18, 2)]]:
                with self.assertRaises(ValueError):
                    measure(invalid)


if __name__ == "__main__":
    unittest.main()
