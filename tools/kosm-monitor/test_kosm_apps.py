# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
# Usage: python3 -IB tools/kosm-monitor/test_kosm_apps.py
import json
from pathlib import Path
import runpy
import subprocess
import tempfile
import unittest

TOOL = Path(__file__).parent / "kit/kosm-apps"
apps = runpy.run_path(str(TOOL))
profile = apps["profile"]
ProfileStream = apps["ProfileStream"]
HEADER = "umd process v=1 pid=7 umd=arm64ec exe=Städte Test.exe"
STATS = ("umd11 stats v=1 pid=7 device=1 phase=present mode=drawing presents=1 blts=0 draws=8 "
         "resources=2 maps=4 unmaps=3 copies=1 updates=0 resolves=0 dispatches=0 indirect=0 queries=1")


class Profiles(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / "umd-7-0x11.log"

    def read(self, *lines, header=HEADER, end="\r\n"):
        self.path.write_bytes(("\r\n".join([header, *lines]) + end).encode())
        return profile(self.path)

    def test_stream_preserves_identity_and_source_lines(self):
        stream = ProfileStream(self.path.name)
        with self.assertRaises(ValueError):
            stream.snapshot()
        with self.assertRaises(ValueError):
            stream.feed(2, HEADER)
        self.assertEqual(stream.feed(1, HEADER), [
            dict(kind="process", api="umd", feature="Städte Test.exe", pid=7, umd="arm64ec")])
        stream.feed(19, STATS)
        self.assertEqual(stream.snapshot()["first_lines"], {"D3D11": 19})
        for n, line in ((19, STATS), (21, HEADER), (22, STATS.replace("pid=7", "pid=8")),
                        (23, "dummy\n" + STATS)):
            with self.subTest(n=n), self.assertRaises(ValueError):
                stream.feed(n, line)
        other = ProfileStream("another.log")
        other.feed(1, HEADER)
        self.assertEqual(other.snapshot()["d3d11_devices"], [])

    def test_stream_queries_requests_and_counting_are_not_rendering(self):
        stream = ProfileStream(self.path)
        stream.feed(1, HEADER)
        events = []
        for i, line in enumerate(("umd12 OpenAdapter12",
                                  "umd12 GetCaps EXAMPLE (42) size 4 info 0x0 hr=0x80004005",
                                  "CheckFormatSupport format, answer 0x0000006700000000",
                                  "CheckMultisampleQualityLevels format, samples, levels 0x0000001c00000400",
                                  "umd12 D3D11 CreateShader DXBC vs_5_0 bytes 20 hash 0xf container 52",
                                  STATS.replace("drawing", "counting")), 2):
            events.extend(stream.feed(i, line))
        self.assertEqual([(e["kind"], e["api"]) for e in events], [
            ("observation", "D3D12"), ("query", "D3D12"), ("query", "shared"), ("query", "D3D11"),
            ("observation", "D3D11"), ("request", "D3D11"), ("fallback", "D3D11")])
        events = stream.feed(20, STATS.replace("device=1", "device=2"))
        self.assertIn(dict(kind="use", api="D3D11", feature="D3D11 draws", device=2, value=8), events)
        self.assertFalse(stream.feed(21, STATS.replace("device=1", "device=2").replace("draws=8", "draws=9")))
        self.assertEqual(stream.snapshot()["d3d11_devices"][1]["counters"]["draws"], 9)

    def test_stream_driver_measurements_are_not_api_calls(self):
        stream = ProfileStream(self.path)
        stream.feed(1, HEADER)
        counters = ["preemptions", "drain us", "bound wait us", "barriers not passed on", "new counter"]
        events = stream.feed(2, "umd12 frame 1 (0 us since the last): " +
                             ", ".join(name + " 1" for name in counters))
        self.assertTrue(all(event["kind"] == "observation" for event in events))
        self.assertEqual(stream.snapshot()["d3d12"]["counters"], dict.fromkeys(counters, 1))

    def test_stream_first_call_and_sample_are_one_event(self):
        stream = ProfileStream(self.path, include_samples=True)
        stream.feed(1, HEADER)
        first = stream.feed(2, "umd12 first indexed draws: argument 0")
        self.assertIn(dict(kind="use", api="D3D12", feature="D3D12 indexed draws"), first)
        self.assertFalse(stream.feed(3, "umd12 frame 1 (0 us since the last): indexed draws 8, dispatches 0"))
        sample = stream.feed(4, "umd12 frame 2 (9 us since the last): dispatches 3, most targets 2")
        self.assertEqual(sample, [
            dict(kind="use", api="D3D12", feature="D3D12 dispatches", value=3, frame=2),
            dict(kind="peak", api="D3D12", feature="D3D12 most targets", value=2, frame=2)])
        before = stream.snapshot()
        with self.assertRaises(ValueError):
            stream.feed(5, "umd12 frame 3 (9 us since the last): draws 4, draws 2")
        self.assertEqual(before, stream.snapshot())
        stream.feed(6, "umd12 frame 4 (9 us since the last): indexed draws 1, most targets 3")
        self.assertEqual(before["d3d12"]["frame_numbers"], [1, 2])
        self.assertEqual(before["evidence_lines"]["d3d12"]["most targets"], 4)
        self.assertEqual(stream.snapshot()["d3d12"]["counters"]["indexed draws"], 9)

    def test_stream_first_findings_and_offline_parity(self):
        stream = ProfileStream(self.path)
        stream.feed(1, HEADER)
        lines = ["umd12 STUB first called: CORE[9] CreateFoo", "umd11 FAIL Map hr=0x80004005 runtime=0x0",
                 "winemetal: KOSM_OPEN failed values=262144 status=0xc000009a header=0xc000009a block=4554752"]
        events = [stream.feed(i, line)[0] for i, line in enumerate(lines, 2)]
        before = stream.snapshot()
        self.assertEqual([(e["kind"], e["api"]) for e in events],
                         [("stub", "D3D12"), ("failure", "D3D11"), ("fallback", "winemetal")])
        self.assertEqual(events[2]["first_details"], {"block_bytes": 4554752})
        for i, line in enumerate(lines, 5):
            self.assertFalse(stream.feed(i, line))
        self.assertEqual([x["occurrences"] for x in before["findings"]], [1, 1, 1])
        self.assertEqual(stream.snapshot(), self.read(*(lines * 2)))

    def test_context_pressure_and_blt_return(self):
        pressure = "winemetal: KOSM_OPEN failed values=262144 status=0xc000009a header=0xc000009a block=4554752"
        opened = "winemetal: KOSM_OPEN ok ctx=8 version=0x1000b values=65536 block=1409024 ring=262144"
        returned = "first blt: PresentCb returned 0x0000000000000000"
        stream = ProfileStream(self.path)
        stream.feed(1, HEADER)
        stream.feed(2, pressure)
        self.assertIn(dict(kind="recovery", api="winemetal", feature="winemetal: KOSM_OPEN ok values=65536",
                           previous_line=2), stream.feed(3, opened))
        stream.feed(4, pressure)
        self.assertFalse(stream.feed(10, opened))
        self.assertEqual(stream.feed(11, "winemetal: KOSM_OPEN unusable ctx=8")[0]["kind"], "failure")
        row = self.read(pressure, opened, STATS, returned)
        self.assertEqual(row["first_lines"][opened], 3)
        self.assertEqual(row["first_lines"][returned], 5)
        self.assertEqual([item["kind"] for item in row["findings"]], ["fallback"])
        html = subprocess.check_output([str(TOOL), str(self.path.parent), "--html"], text=True)
        self.assertIn("Kontextblock 4554752 Byte", html)
        for bad in (pressure.replace("262144", "65536"), pressure.replace("4554752", "0"),
                    "winemetal: FAILED: D3DKMTCreateDevice adapter=1 nt=0xc000009a device=0",
                    "winemetal: KOSM_OPEN unusable ctx=1 block_mapped=0 device_mapped=1",
                    "first blt: PresentCb returned 0x00000000887a0005"):
            with self.subTest(line=bad):
                self.assertEqual(self.read(bad)["findings"][0]["kind"], "failure")

    def test_one_pass_reports(self):
        self.read(STATS, "umd11 fallback pid=7 device=1 feature=occlusion")
        dest = self.path.with_name("game.html")
        cmd = [str(TOOL), str(self.path)]
        both = cmd + ["--json", "--html-file", str(dest)]
        self.assertEqual(subprocess.check_output(both), subprocess.check_output(cmd + ["--json"]))
        expected = subprocess.check_output(cmd + ["--html"])
        self.assertEqual(dest.read_bytes(), expected)
        for bad in (both, cmd + ["--html-file", str(dest)], both + ["--renderer"]):
            self.assertNotEqual(subprocess.run(bad, capture_output=True).returncode, 0)
        self.assertEqual(dest.read_bytes(), expected)

    def test_module_samples_without_a_driver_log(self):
        path = self.path.parent / "APPS.TXT"
        path.write_bytes(("\ufeffSample 36\r\n\r\nProcessName  : alpha & beta\r\nId  : 7\r\n"
                          "MainWindowTitle : private\r\nSDL2.dll\r\nother.dll\r\n"
                          "Sample 37\r\nProcessName : alpha & beta\r\nId : 7\r\n"
                          "d3d11.dll\r\nD3D10WARP.DLL\r\nd3d10warp.dll\r\n"
                          "Sample 37\r\nProcessName : <other>\r\nId : 8\r\nruxnumd32.dll\r\n").encode())
        cmd = [str(TOOL), "--renderer", str(path.parent)]
        rows = json.loads(subprocess.check_output(cmd + ["--json"]))["module_samples"]
        self.assertEqual(rows[0], dict(exe="alpha & beta.exe", pid=7, samples=[
            dict(index=36, modules=["sdl2.dll"]), dict(index=37, modules=["d3d10warp.dll", "d3d11.dll"])]))
        self.assertEqual(rows[1]["samples"], [dict(index=37, modules=["ruxnumd32.dll"])])
        html = subprocess.check_output(cmd + ["--html"], text=True)
        self.assertIn("&lt;other&gt;.exe", html)
        self.assertIn("alpha &amp; beta.exe", html)
        self.assertNotIn("private", html)
        self.assertNotIn("other.dll", html)
        self.assertEqual(html.count("<strong>d3d10warp.dll</strong>"), 1)

    def test_module_sample_requires_one_process_and_unique_index(self):
        read = runpy.run_path(str(TOOL))["renderer_samples"]
        sample = "Sample 1\nProcessName : demo\nId : 7\n"
        for bad in ("", sample + sample, sample + "Id : 8\n", "Sample 1\nId : 7\n", sample.replace("7", "0")):
            self.path.write_text(bad)
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                read(self.path)

    def test_per_present_work_uses_the_same_drawing_device(self):
        self.read(STATS, STATS.replace("phase=present", "phase=end").replace("presents=1", "presents=3"),
                  STATS.replace("device=1", "device=2").replace("presents=1", "presents=900"),
                  STATS.replace("device=1", "device=3").replace("drawing", "counting"),
                  STATS.replace("device=1", "device=4").replace("presents=1", "presents=0"))
        command = [str(TOOL), str(self.path)]
        page = subprocess.check_output(command + ["--html"], text=True)
        work = page.split("D3D11-Aufrufe pro Present</h2>")[1].split("</dl>")[0]
        self.assertIn("Gerät 1 · 3 Presents", work)
        self.assertIn("draws 2,67 · maps 1,33", work)
        self.assertIn("Abschluss · Zeile 3", work)
        self.assertIn("Zwischenstand · Zeile 4", work)
        self.assertIn("queries &lt;0,01", work)
        self.assertNotIn("Gerät 3", work)
        self.assertNotIn("Gerät 4", work)
        self.assertIn("per Present (3 presents, end, line 3)  draws 2.67", subprocess.check_output(command, text=True))

    def test_device_samples_are_cumulative(self):
        row = self.read(STATS, STATS.replace("phase=present", "phase=end").replace("maps=4", "maps=7"),
                        STATS.replace("device=1", "device=2").replace("drawing", "counting"),
                        "umd11 fallback pid=7 device=1 feature=occlusion")
        self.assertEqual(row["d3d11_devices"][0]["counters"]["maps"], 7)
        self.assertNotIn("maps", row["d3d11_devices"][1]["counters"])
        self.assertEqual([x["first_line"] for x in row["findings"]], [4, 5])

    def test_counted_visibility_requires_a_valid_readback_record(self):
        sample = "umd11 counted pid=7 device=1 feature=occlusion"
        row = self.read(STATS, sample, sample, sample + "_predicate", sample.replace("device=1", "device=2"))
        self.assertEqual(row["first_lines"]["D3D11 occlusion · counted (DXMT) (device 1)"], 3)
        self.assertEqual(row["first_lines"]["D3D11 occlusion_predicate · counted (DXMT) (device 1)"], 5)
        self.assertFalse(row["findings"])
        report = json.loads(subprocess.check_output([str(TOOL), str(self.path), "--json"]))
        hits = next(r["evidence"] for r in report["matrix"] if r["feature"] == "D3D11 occlusion · counted (DXMT)")
        self.assertEqual([(h["device"], h["line"], h["value"]) for h in hits], [(1, 3, None), (2, 6, None)])
        html = subprocess.check_output([str(TOOL), str(self.path), "--html"], text=True)
        self.assertIn("Gerät 2 · Zeile 6", html)
        self.assertNotIn("· None ·", html)
        for bad in (sample.replace("pid=7", "pid=8"), sample.replace("device=1", "device=0"),
                    sample + "_unknown", sample.replace("occlusion", "predication")):
            with self.subTest(line=bad), self.assertRaises(ValueError):
                self.read(bad)

    def test_queries_do_not_prove_use(self):
        row = self.read("CheckFormatSupport format, answer 0x0000006700000000",
                        "CheckMultisampleQualityLevels format, samples, levels 0x0000001c00000400",
                        "umd12 GetCaps unhandled OPTIONS (112)",
                        "umd12 AllocationInfo type 3 0x0001 x 5 x 1 mips 1 format 87 samples 4 flags 0",
                        "umd12 table CL has 45 slots, stubs for 2")
        self.assertEqual(len(row["capability_queries"]), 4)
        self.assertEqual(list(row["evidence_lines"]["capability_queries"].values()), [2, 3, 4, 5])
        report = json.loads(subprocess.check_output([str(TOOL), str(self.path), "--json"]))
        self.assertFalse(report["matrix"])
        self.assertFalse(row["findings"])
        self.assertFalse(row["d3d11_resource_requests"])
        self.assertFalse(row["d3d12"]["sampled_frames"])

    def test_resource_and_shader_inputs(self):
        row = self.read("CreateResource fmt,samples,w,h 0x0067010078000438",
                        "umd12 D3D11 CreateShader DXBC vs_5_0 bytes 20 hash 0xf container 52",
                        "umd12 CreatePixelShader DXIL ps_6_2 bytes 34 hash 0xab container 73")
        self.assertEqual(row["d3d11_resource_requests"], {"103 NV12 · 1x samples": 1})
        self.assertEqual(row["shaders"], {"D3D11 DXBC vs_5_0": 1, "D3D12 DXIL ps_6_2": 1})
        self.assertEqual(row["evidence_lines"]["d3d11_resource_requests"], {"103 NV12 · 1x samples": 2})
        self.assertEqual(row["evidence_lines"]["shaders"], {"D3D11 DXBC vs_5_0": 3, "D3D12 DXIL ps_6_2": 4})

    def test_d3d12_resource_descriptors_are_requests_not_allocation_queries(self):
        desc = ("umd12 raw   res args: reuse hResource 0xabcdef offset 0x0 type 3 width 0x180 height 256 "
                "depth/array 2 mips 1 format 28 samples 4/1 layout 0 flags 0x10 state 0x400 row major 0x0")
        query = "umd12 AllocationInfo type 3 0x180 x 256 x 2 mips 1 format 103 samples 4 flags 0"
        self.read(query, "umd12 raw CalcHeapAndResourceSizes heap args 0x0 res args 0x1", desc,
                  desc.replace("0xabcdef", "0x0"), desc.replace("samples 4/1", "samples 1/0"),
                  desc.replace("type 3", "type 1").replace("width 0x180", "width 0x100000000"),
                  "umd12 CreateHeapAndResource failed hr=0x80004005", desc, end="")
        command = [str(TOOL), self.path]
        report = json.loads(subprocess.check_output(command + ["--json"]))
        row = report["processes"][0]
        self.assertTrue(row["truncated_line"])
        self.assertEqual(len(row["capability_queries"]), 1)
        self.assertEqual(row["findings"][0]["kind"], "failure")
        self.assertFalse(row["d3d11_resource_requests"])
        requests = row["d3d12_resource_requests"]
        self.assertEqual(len(requests), 3)
        texture = "D3D12 Texture2D · 384×256 · depth/array 2 · mips 1 · 28 RGBA8_UNORM · 4x samples · quality 1"
        self.assertEqual(requests[texture], 2)
        self.assertEqual(requests["D3D12 Buffer · 4294967296 bytes"], 1)
        evidence = next(m["evidence"] for m in report["matrix"] if m["feature"] == texture)
        self.assertEqual(evidence, [{"process": 0, "line": 4, "value": 2}])
        scene = report["applications"][0]["scenes"][0]
        self.assertCountEqual(scene["d3d12_resource_requests"], requests)
        self.assertNotIn("NV12", json.dumps(scene))
        html = subprocess.check_output(command + ["--html"], text=True)
        self.assertIn(texture, html.partition("<nav>")[0])
        self.assertNotIn("0xabcdef", html)
        self.assertIn(texture, subprocess.check_output(command, text=True))

    def test_d3d12_queue_and_query_heap_counts_are_log_entries(self):
        row = self.read("umd12 CreateCommandQueue type 0x0000000000000000",
                        "umd12 CreateQueryHeap type 1 count 68", "umd12 CreateQueryHeap type 1 count 2",
                        "umd12 CreateQueryHeap type 0 count 2")
        self.assertEqual(row["d3d12_calls"], {"D3D12 CreateCommandQueue type 0": 1,
                         "D3D12 CreateQueryHeap type 1": 2, "D3D12 CreateQueryHeap type 0": 1})
        self.assertEqual(row["evidence_lines"]["d3d12_calls"]["D3D12 CreateQueryHeap type 1"], 3)
        self.assertFalse(row["findings"])
        self.assertFalse(row["d3d12"]["sampled_frames"])

    def test_reserved_resource_failure_is_not_a_completed_substitution(self):
        prefix = "umd12 reserved resource 384x256x1 format 28 "
        attempt = prefix + "made committed (stand-in) hr="
        self.assertFalse(self.read(prefix + "requested")["findings"])
        failed = self.read(attempt + "0x8007000E")["findings"]
        self.assertEqual([hit["kind"] for hit in failed], ["failure"])
        self.assertIn("0x8007000E", failed[0]["feature"])
        passed = self.read(attempt + "0x00000000")["findings"]
        self.assertEqual([hit["kind"] for hit in passed], ["fallback"])

    def test_tile_mapping_fallback_requires_the_explicit_skip_message(self):
        mapping = "umd12 UpdateTileMappings regions 3 ranges 1"
        skipped = mapping + " (all committed, nothing to do)"
        self.assertFalse(self.read(mapping, "umd12 first CopyTiles texture calls: flags 0x2")["findings"])
        row = self.read(mapping, skipped, skipped.replace("regions 3", "regions 7"))
        self.assertEqual(row["findings"], [dict(kind="fallback", first_line=3, occurrences=2,
                                               first_details=dict(regions=3, ranges=1),
                                               feature="D3D12 UpdateTileMappings skipped (all committed)")])
        self.assertFalse(row["d3d12_resource_requests"])

    def test_tile_requests_are_independent_of_mapping_outcome(self):
        prefix = "umd12 tile request range mask "
        row = self.read(prefix + "6", prefix + "25", prefix + "0")
        for index, name in enumerate(("sequential", "NULL", "SKIP", "REUSE_SINGLE_TILE", "unknown")):
            line = row["first_lines"]["D3D12 UpdateTileMappings requested · " + name]
            self.assertEqual(line, 2 if index in (1, 2) else 3)
        self.assertFalse(row["findings"])
        with self.assertRaises(ValueError):
            self.read(prefix + "32")

    def test_tile_remap_separates_identity_null_restore_and_disabling(self):
        prefix = "umd12 UpdateTileMappings emulated first "
        row = self.read(prefix + "0 tiles 6 saved 0 cleared 0 restored 0",
                        prefix + "4 tiles 1 saved 1 cleared 1 restored 0",
                        prefix + "4 tiles 1 saved 0 cleared 1 restored 0",
                        prefix + "4 tiles 1 saved 0 cleared 0 restored 1",
                        "umd12 tile remap disabled mode 4 regions 1 ranges 1 heap 1",
                        "umd12 FAIL tile remap recovery pending 1")
        findings = {h["feature"]: h for h in row["findings"]}
        self.assertEqual(len(findings), 5)
        name = "D3D12 UpdateTileMappings emulated "
        self.assertEqual(findings[name + "(NULL)"]["occurrences"], 2)
        self.assertEqual(findings[name + "(restore)"]["first_line"], 5)
        self.assertEqual(findings[name + "(identity)"]["first_details"]["tiles"], 6)
        self.assertEqual(findings["D3D12 tile remap recovery pending 1"]["kind"], "failure")
        self.assertEqual(findings["D3D12 tile remap disabled"]["first_details"]["mode"], 4)
        page = subprocess.check_output([str(TOOL), str(self.path), "--html"], text=True)
        self.assertIn("Ab Kachel 4 · Anzahl 1 · gesichert 1", page)
        self.assertIn("Modus 4 · Regionen 1", page)
        self.assertNotIn("UpdateTileMappings skipped", page)

    def test_tile_remap_rejects_impossible_transitions(self):
        for tiles, saved, cleared, restored in ((0, 0, 0, 0), (1, 1, 0, 0), (1, 0, 2, 0),
                                                 (2, 1, 1, 1), (17, 0, 0, 17), (1, 0, 0, 2)):
            with self.subTest(counts=(tiles, saved, cleared, restored)), self.assertRaises(ValueError):
                self.read(f"umd12 UpdateTileMappings emulated first 0 tiles {tiles} "
                          f"saved {saved} cleared {cleared} restored {restored}")

    def test_scene_checks_cite_first_resource_and_mapping_separately(self):
        prefix = "umd12 reserved resource 384x256x1 format 28 made committed (stand-in) hr="
        self.read(prefix + "0x00000000", prefix.replace("384x", "2048x") + "0x00000000",
                  prefix.replace("format 28", "format 777") + "0x8007000e",
                  "umd12 UpdateTileMappings regions 2 ranges 5 (all committed, nothing to do)",
                  "umd12 CopyTileMappings (all committed, nothing to do)",
                  "umd12 first CopyTiles texture calls: CopyTiles format, flags 0x1c 0x2")
        command = [str(TOOL), self.path]
        report = json.loads(subprocess.check_output(command + ["--json"]))
        checks = report["applications"][0]["scenes"][0]["checks"]
        self.assertEqual(len(checks), 4)
        failed = checks[0]
        self.assertEqual(failed["kind"], "failure")
        self.assertEqual(failed["evidence"][0]["first_details"]["format"], 777)
        self.assertIn("fehlgeschlagen", failed["explanation"])
        hit = {c["feature"]: c["evidence"] for c in checks}
        self.assertEqual(hit["D3D12 committed backing for reserved resource"],
                         [dict(process=0, line=2, first_details=dict(width=384, height=256, depth_or_array=1, format=28))])
        self.assertEqual(hit["D3D12 UpdateTileMappings skipped (all committed)"],
                         [dict(process=0, line=5, first_details=dict(regions=2, ranges=5))])
        self.assertEqual(hit["D3D12 CopyTileMappings skipped (all committed)"], [dict(process=0, line=6)])
        summary = subprocess.check_output(command + ["--html"], text=True).partition("<nav>")[0]
        self.assertIn("Prüfpunkte", summary)
        self.assertIn("P1 · Zeile 2 · 384×256×1 · 28 RGBA8_UNORM", summary)
        self.assertNotIn("2048×256", summary)
        self.assertIn("P1 · Zeile 4 · 384×256×1 · DXGI format 777", summary)
        self.assertIn("P1 · Zeile 5 · Regionen 2 · Bereiche 5", summary)
        self.assertIn("P1 · Zeile 6", summary)
        self.assertNotIn("CopyTiles texture omitted", summary)
        self.assertIn("First entry  regions=2  ranges=5", subprocess.check_output(command, text=True))

    def test_scene_checks_require_actual_predication_binding(self):
        self.read("umd11 counted pid=7 device=1 feature=occlusion_predicate",
                  "umd12 occlusion queries: counted (DXMT)", "umd12 CopyTileMappings",
                  "umd12 UpdateTileMappings regions 1 ranges 1", "umd12 first CopyTiles texture calls: flags 0x2")
        command = [str(TOOL), self.path.parent]
        scene = json.loads(subprocess.check_output(command + ["--json"]))["applications"][0]["scenes"][0]
        self.assertEqual(scene["checks"], [])
        self.assertNotIn("Prüfpunkte", subprocess.check_output(command + ["--html"], text=True))
        fallback = "umd11 fallback pid=7 device=1 feature=predication"
        self.read(fallback, fallback.replace("device=1", "device=2"),
                  "umd12 cl SetPredication ignored 0x0000000000000001", "umd12 STUB first called: CL[9] DrawFoo")
        second = self.path.with_name("umd-7-0x12.log")
        second.write_text(f"{HEADER}\n{fallback}\n", encoding="utf-8")
        scene = json.loads(subprocess.check_output(command + ["--json"]))["applications"][0]["scenes"][0]
        checks = {c["feature"]: c for c in scene["checks"]}
        self.assertEqual(checks["D3D11 predication"]["evidence"],
                         [dict(process=0, line=2, device=1), dict(process=0, line=3, device=2),
                          dict(process=1, line=2, device=1)])
        self.assertIn("ignoriert", checks["D3D12 SetPredication ignored"]["explanation"])
        self.assertIn("Platzhalter", checks["D3D12 CL[9] DrawFoo"]["explanation"])
        self.assertIn("P2 · Zeile 2 · Gerät 1", subprocess.check_output(command + ["--html"], text=True))

    def test_overview_groups_by_name_driver_and_scene(self):
        menu, play = [self.path.parent / scene for scene in ("menu", "play")]
        menu.mkdir()
        play.mkdir()
        marker = "umd12 first CopyTiles texture calls: CopyTiles format, flags 0x1c 0x2"
        fallback = "umd11 fallback pid=7 device=1 feature=occlusion"
        (menu / self.path.name).write_text("\n".join([HEADER, STATS, fallback, marker, ""]), encoding="utf-8")
        (menu / "umd-7-0x12.log").write_text("\n".join([HEADER, fallback.replace("device=1", "device=2"),
            "umd12 frame 1 (0 us since the last): CopyTiles texture calls 2, most targets 1, draws 0, ",
            "umd12 STUB first called: CL[9] CreateFoo", "umd12 FAIL cut"]), encoding="utf-8")
        (menu / "umd-7-0x13.log").write_text(HEADER.replace("arm64ec", "x86") +
            "\numd12 FAIL CreateGraphicsPipelineState hr=0x80004005\n", encoding="utf-8")
        (play / self.path.name).write_text("\n".join([HEADER,
            "CreateResource fmt,samples,w,h 0x001c010078000438",
            "umd12 CreatePixelShader DXIL ps_6_2 bytes 34 hash 0xab container 73",
            "CheckFormatSupport format, answer 0x0000006700000000", ""]), encoding="utf-8")
        (play / "umd-7-0x12.log").write_text(HEADER.replace("Städte Test", "Launcher") + "\n", encoding="utf-8")
        command = [str(TOOL), play, menu, menu / self.path.name]
        report = json.loads(subprocess.check_output(command + ["--json"]))
        apps = {(app["exe"], app["umd"]): app["scenes"] for app in report["applications"]}
        self.assertEqual(len(apps), 3)
        a, b = apps["Städte Test.exe", "arm64ec"]
        self.assertEqual((a["scene"], b["scene"]), ("menu", "play"))
        self.assertEqual(a["processes"], [0, 1])
        self.assertEqual(a["truncated_processes"], [1])
        self.assertEqual(a["fallbacks"], ["D3D11 occlusion"])
        self.assertEqual(a["stubs"], ["D3D12 CL[9] CreateFoo"])
        self.assertFalse(a["failures"])
        self.assertEqual(a["calls"].count("D3D12 CopyTiles texture calls"), 1)
        self.assertNotIn("D3D12 draws", a["calls"])
        self.assertEqual(a["peaks"], ["D3D12 most targets"])
        self.assertEqual(a["observations"], ["D3D11", "D3D12"])
        self.assertEqual(b["shaders"], ["D3D12 DXIL ps_6_2"])
        self.assertEqual(b["d3d11_resource_requests"], ["28 RGBA8_UNORM · 1x samples"])
        self.assertFalse(b["calls"])
        self.assertEqual(b["capability_query_entries"], 1)
        self.assertNotIn("NV12", json.dumps(report["applications"]))
        self.assertEqual(apps["Städte Test.exe", "x86"][0]["failures"],
                         ["D3D12 CreateGraphicsPipelineState 0x80004005"])
        self.assertEqual(apps["Launcher.exe", "arm64ec"][0]["processes"], [4])
        html = subprocess.check_output(command + ["--html"], text=True)
        summary = html.partition("<nav>")[0]
        self.assertIn("Was braucht dieses Programm?", summary)
        self.assertIn('Städte Test.exe · arm64ec · 2 Szenen · <span class="stub">Stubs</span>', summary)
        self.assertIn('Städte Test.exe · x86 · 1 Szene · <span class="failure">Fehler</span>', summary)
        self.assertIn("Unvollständige letzte Zeile in P2", summary)
        self.assertIn("D3D12 CL[9] CreateFoo", summary)
        self.assertIn("D3D11 occlusion", summary)
        self.assertNotIn("NV12", summary)
        self.assertNotIn(str(self.path.parent), html)

    def test_overview_shows_query_only_scene_without_claiming_activity(self):
        self.read("CheckFormatSupport format, answer 0x0000006700000000",
                  header=HEADER.replace("Städte Test", "App & <Test>"))
        html = subprocess.check_output([str(TOOL), self.path, "--html"], text=True)
        summary = html.partition("<nav>")[0]
        self.assertIn("App &amp; &lt;Test&gt;.exe", summary)
        self.assertIn("Separate Abfrageeinträge · 1", summary)
        self.assertIn("Keine weiteren D3D-Belege", summary)
        self.assertNotIn("<dt", summary)
        self.assertNotIn("NV12", summary)
        self.assertIn("CheckFormatSupport 103 NV12", html)

    def test_frame_aggregates(self):
        row = self.read("umd12 frame 1 objects: buffer 32",
                        "umd12 frame 1 (0 us since the last): draws 3, most targets 1, marks completed by timeout 0, ",
                        "umd12 frame 2 (100 us since the last): draws 0, most targets 3, ",
                        "umd12 frame 120 (16500 us since the last): draws 7, most targets 2, marks completed by timeout 1, ")
        self.assertEqual(row["d3d12"]["sampled_frames"], 3)
        self.assertEqual(row["d3d12"]["counters"]["draws"], 10)
        self.assertEqual(row["d3d12"]["counters"]["most targets"], 3)
        self.assertEqual(row["findings"][0]["kind"], "failure")
        self.assertEqual(row["evidence_lines"]["d3d12"],
                         {"draws": 3, "most targets": 4, "marks completed by timeout": 5})

    def test_matrix_keeps_identical_process_names_in_distinct_scenes(self):
        first, second = [self.path.parent / scene / "run" / self.path.name for scene in ("menu", "play")]
        for path in (first, second):
            path.parent.mkdir(parents=True)
        fallback = "umd11 fallback pid=7 device=1 feature=occlusion"
        first.write_text("\n".join([HEADER, STATS, STATS.replace("maps=4", "maps=7"),
                                    STATS.replace("device=1", "device=2"), fallback, fallback, ""]), encoding="utf-8")
        second.write_text("\n".join([HEADER, fallback.replace("device=1", "device=9"), ""]), encoding="utf-8")
        report = json.loads(subprocess.check_output([str(TOOL), second, first.parent, first, first, "--json"]))
        self.assertEqual(report["version"], 1)
        rows = report["processes"]
        self.assertEqual([row["scene"] for row in rows], ["menu/run", "play/run"])
        self.assertEqual(rows[1]["findings"][0]["feature"], "D3D11 occlusion (device 9)")
        matrix = {(item["kind"], item["feature"]): item["evidence"] for item in report["matrix"]}
        self.assertNotIn(("call", "D3D11 dispatches"), matrix)
        maps = matrix["call", "D3D11 maps"]
        self.assertCountEqual([(e["process"], e["line"], e["value"]) for e in maps], [(0, 3, 7), (0, 4, 4)])
        shared = matrix["fallback", "D3D11 occlusion"]
        self.assertCountEqual([(e["process"], e["line"], e["value"]) for e in shared], [(0, 5, 2), (1, 2, 1)])

    def test_compare_follows_argument_order_and_matches_exe_and_driver(self):
        before, after = [self.path.parent / name for name in ("Standard", "Counted")]
        before.mkdir()
        after.mkdir()
        fallback = "umd11 fallback pid=7 device=1 feature=occlusion"
        query = "CheckFormatSupport format, answer 0x0000006700000000"
        (before / self.path.name).write_text(f"{HEADER}\n{query}\n{STATS}\n{fallback}\n", encoding="utf-8")
        (after / self.path.name).write_text("\n".join([HEADER, STATS.replace("maps=4", "maps=7"),
            fallback + "_predicate", ""]), encoding="utf-8")
        # The old fallback also appears in unrelated logs in the second scene.
        for i, header in enumerate((HEADER.replace("arm64ec", "x86"), HEADER.replace("Städte Test", "Launcher"))):
            (after / f"umd-extra-{i}.log").write_text(f"{header}\n{fallback}\n", encoding="utf-8")
        report = json.loads(subprocess.check_output([str(TOOL), "--compare", before, after, "--json"]))
        comparison = report["comparison"]
        self.assertEqual((comparison["before"], comparison["after"]), ("Standard", "Counted"))
        changes = comparison["changes"]
        self.assertCountEqual([(c["kind"], c["feature"], c["status"]) for c in changes], [
            ("call", "D3D11 maps", "changed"),
            ("fallback", "D3D11 occlusion", "before_only"),
            ("fallback", "D3D11 occlusion_predicate", "after_only")])
        for change in changes:
            self.assertEqual((change["exe"], change["umd"]), ("Städte Test.exe", "arm64ec"))
            for side in ("before", "after"):
                self.assertEqual(len(change[side]), int(change["status"] in ("changed", side + "_only")))
                for hit in change[side]:
                    row = report["processes"][hit["process"]]
                    self.assertEqual((row["scene"], row["exe"], row["umd"]),
                                     (comparison[side], change["exe"], change["umd"]))
        maps = next(c for c in changes if c["feature"] == "D3D11 maps")
        self.assertEqual([(h["line"], h["value"]) for h in maps["before"] + maps["after"]], [(3, 4), (2, 7)])
        ordinary = json.loads(subprocess.check_output([str(TOOL), before, after, "--json"]))
        self.assertNotIn("comparison", ordinary)

    def compare_capture_quality(self, before, after):
        folders = [self.path.parent / name for name in ("before", "after")]
        for folder, logs in zip(folders, (before, after)):
            folder.mkdir(exist_ok=True)
            for i, body in enumerate(logs):
                (folder / f"umd-{i}.log").write_text(f"{HEADER}\n{body}", encoding="utf-8")
        report = json.loads(subprocess.check_output([str(TOOL), "--compare", *folders, "--json"]))
        self.assertFalse(any(row["findings"] for row in report["processes"]))
        return report["comparison"]

    def test_compare_incomplete_device_warns_without_changing_counters(self):
        diff = self.compare_capture_quality([STATS + "\numd11 FAIL cut"],
                                            [STATS.replace("phase=present", "phase=end") + "\n"])
        self.assertFalse(diff["changes"])
        warnings = diff["applications"][0]["warnings"]
        self.assertCountEqual([(w["code"], w["processes"]) for w in warnings],
                              [("open_device", [0]), ("truncated_line", [0])])

    def test_compare_distinguishes_empty_profiles_from_first_calls(self):
        first = "umd12 first CopyTiles texture calls: CopyTiles format, flags 0x1c 0x2\n"
        diff = self.compare_capture_quality([first], [first, "", "CheckFormatSupport format, answer 0x1\n",
                                                     "OpenAdapter10_2 interface 0x1\n", "umd12 OpenAdapter12\n"])
        warnings = diff["applications"][0]["warnings"]
        self.assertIn("different_process_count", [w["code"] for w in warnings])
        inactive = [p for w in warnings if w["code"] == "no_activity" for p in w["processes"]]
        self.assertCountEqual(inactive, [2, 3, 4, 5])
        self.assertNotIn("open_device", [w["code"] for w in warnings])

    def test_compare_sampling_windows_with_equal_totals(self):
        frame = "umd12 frame {} (0 us since the last): draws {}, \n"
        baseline = frame.format(1, 2) + frame.format(2, 1)
        for other in (baseline, frame.format(2, 3), frame.format(1, 2) + frame.format(120, 1)):
            with self.subTest(other=other):
                diff = self.compare_capture_quality([baseline], [other])
                self.assertFalse(diff["changes"])
                warnings = diff["applications"][0]["warnings"]
                self.assertEqual([w["code"] for w in warnings], [] if other == baseline else ["different_sampling"])

    def test_compare_checks_interior_frame_numbers_and_repeats(self):
        def samples(*ids):
            return "".join(f"umd12 frame {i} (0 us since the last): draws 1, \n" for i in ids)

        baseline = samples(1, 2, 4)
        for ids, codes in [((4, 2, 1), []), ((1, 3, 4), ["different_sampling"]),
                           ((1, 1, 4), ["repeated_frame", "different_sampling"])]:
            with self.subTest(ids=ids):
                diff = self.compare_capture_quality([baseline], [samples(*ids)])
                self.assertFalse(diff["changes"])
                self.assertEqual([w["code"] for w in diff["applications"][0]["warnings"]], codes)
        cmd = [str(TOOL), "--compare", self.path.parent / "before", self.path.parent / "after"]
        html = subprocess.check_output(cmd + ["--html"], text=True)
        self.assertIn("Frames 1–2, 4", html)
        self.assertIn("Frames 1, 1, 4", html)
        self.assertNotIn("Keine Unterschiede", html)
        self.assertIn("Repeated D3D12 frame numbers", subprocess.check_output(cmd, text=True))

    def test_compare_warns_if_feature_combinations_move_between_logs(self):
        a = "umd12 first draw: call\n"
        b = "umd12 first execute: call\n"
        c = "umd12 first copy: call\n"
        diff = self.compare_capture_quality([a + b, c], [c, b + a])
        self.assertFalse(diff["applications"][0]["warnings"])
        diff = self.compare_capture_quality([a + b, c], [a + c, b])
        self.assertFalse(diff["changes"])
        self.assertEqual(diff["applications"][0]["warnings"],
                         [dict(code="different_process_mix", processes=[0, 1, 2, 3])])

    def test_compare_warns_about_marker_after_device_end(self):
        end = STATS.replace("phase=present", "phase=end") + "\n"
        marker = "umd11 counted pid=7 device=1 feature=occlusion\n"
        diff = self.compare_capture_quality([marker + end], [end + marker])
        self.assertFalse(diff["changes"])
        self.assertEqual(diff["applications"][0]["warnings"], [dict(code="late_marker", processes=[1])])

    def test_reject_incomplete_identity_and_duplicate_frame_counter(self):
        with self.assertRaisesRegex(ValueError, "incomplete process header"):
            self.read(end="")
        with self.assertRaisesRegex(ValueError, "duplicate frame counter"):
            self.read("umd12 frame 1 (0 us since the last): draws 1, draws 2, ")
        row = self.read("umd12 frame 1 objects: buffer 32", "umd12 frame 1 (0 us since the last):")
        self.assertEqual(row["d3d12"]["sampled_frames"], 1)
        self.assertNotIn("frame_numbers", row["d3d12"])

    def test_compare_keeps_device_values_and_uncounted_evidence(self):
        before, after = [self.path.parent / name for name in ("A & B", "Test")]
        before.mkdir()
        after.mkdir()
        marker = "umd11 counted pid=7 device=1 feature=occlusion"
        (before / self.path.name).write_text("\n".join([HEADER, STATS,
            STATS.replace("device=1", "device=2"), marker, marker.replace("device=1", "device=2"), ""]))
        (after / self.path.name).write_text("\n".join([HEADER, STATS.replace("maps=4", "maps=8"), marker, ""]))
        command = [str(TOOL), "--compare", before, after]
        diff = json.loads(subprocess.check_output(command + ["--json"]))["comparison"]
        changes = {hit["feature"]: hit for hit in diff["changes"]}
        self.assertEqual(changes["D3D11 maps"]["status"], "changed")
        observed = changes["D3D11 occlusion · counted (DXMT)"]
        self.assertEqual([x["value"] for x in observed["before"]], [None, None])
        self.assertEqual([x["value"] for x in observed["after"]], [None])
        html = subprocess.check_output(command + ["--html"], text=True)
        self.assertIn("A &amp; B → Test", html)
        self.assertIn('data-values="4,4"', html)
        self.assertIn('data-values="+,+"', html)
        self.assertIn("P1 · Gerät 2 · Zeile 5", html)

    def test_compare_requires_exactly_two_distinct_scene_folders(self):
        self.read(STATS)
        other = self.path.with_name("umd-7-0x12.log")
        other.write_bytes(self.path.read_bytes())
        second = self.path.parent / "second"
        second.mkdir()
        (second / self.path.name).write_bytes(self.path.read_bytes())
        for paths in [(self.path,), (self.path, other), (self.path.parent, self.path), (self.path, other, second)]:
            with self.subTest(paths=paths):
                result = subprocess.run([str(TOOL), "--compare", *paths, "--json"], capture_output=True)
                self.assertEqual(result.returncode, 2)
                self.assertEqual(result.stdout, b"")

    def test_compare_first_parameters_even_with_equal_counts(self):
        a, b = [self.path.parent / scene for scene in ("before", "after")]
        a.mkdir()
        b.mkdir()
        resource = "umd12 reserved resource 384x256x1 format 28 made committed (stand-in) hr=0x00000000"
        mapping = "umd12 UpdateTileMappings regions 1 ranges 1 (all committed, nothing to do)"
        (a / self.path.name).write_text(f"{HEADER}\n{resource}\n{mapping}\n", encoding="utf-8")
        (b / self.path.name).write_text("\n".join([HEADER, mapping.replace("1 ranges 1", "20 ranges 15"),
            resource.replace("384x256x1 format 28", "8192x4096x8 format 87"), ""]), encoding="utf-8")
        cmd = [str(TOOL), "--compare", a, b]
        result = json.loads(subprocess.check_output(cmd + ["--json"]))
        changes = result["comparison"]["changes"]
        self.assertEqual(len(changes), 2)
        for change in changes:
            self.assertEqual(change["status"], "changed")
            self.assertEqual(change["before"][0]["value"], change["after"][0]["value"])
            evidence = next(m["evidence"] for m in result["matrix"] if m["feature"] == change["feature"])
            self.assertEqual(evidence, change["before"] + change["after"])
            self.assertNotEqual(evidence[0]["first_details"], evidence[1]["first_details"])
        text = subprocess.check_output(cmd, text=True)
        self.assertIn("First entry · width=8192  height=4096  depth_or_array=8  format=87", text)
        self.assertIn("First entry · regions=20  ranges=15", text)
        html = subprocess.check_output(cmd + ["--html"], text=True)
        summary, _, matrix = html.partition("<nav>")
        for part in (summary, matrix):
            self.assertIn("Erste Meldung · Regionen 20 · Bereiche 15", part)
            self.assertIn("Erste Meldung · 8192×4096×8 · 87 BGRA8_UNORM", part)
        self.assertIn('data-values="1|ranges=1|regions=1"', matrix)
        self.assertIn('data-values="1|ranges=15|regions=20"', matrix)

    def test_compare_first_parameters_stay_with_process_counts(self):
        a, b = [self.path.parent / scene for scene in ("before", "after")]
        a.mkdir()
        b.mkdir()
        def capture(folder, name, first, second=None):
            lines = [HEADER, "other" if folder == b else "line"]
            for n in (first, second):
                if n is not None:
                    lines.append(f"umd12 UpdateTileMappings regions {n} ranges 1 (all committed, nothing to do)")
            if folder == b:
                lines.insert(1, "another line")
            (folder / f"umd-{name}.log").write_text("\n".join(lines + [""]), encoding="utf-8")
        capture(a, 1, 2, 8)
        capture(a, 2, 5)
        capture(b, 1, 5)
        capture(b, 2, 2, 99)
        cmd = [str(TOOL), "--compare", a, b, "--json"]
        # Reordering processes, moving lines or changing later parameters does not
        # affect the first observation or its count.
        self.assertFalse(json.loads(subprocess.check_output(cmd))["comparison"]["changes"])
        capture(b, 1, 5, 99)
        capture(b, 2, 2)
        changes = json.loads(subprocess.check_output(cmd))["comparison"]["changes"]
        self.assertEqual(len(changes), 1)
        self.assertEqual(changes[0]["status"], "changed")
        self.assertEqual([(h["value"], h["first_details"]["regions"]) for h in changes[0]["after"]],
                         [(2, 5), (1, 2)])

    def test_matrix_first_call_is_evidence_without_an_extra_count(self):
        marker = "umd12 first CopyTiles texture calls: CopyTiles format, flags 0x1c 0x2"
        self.read(marker, "umd12 frame 1 (0 us since the last): CopyTiles texture calls 2, draws 0, most targets 0, ")
        second = self.path.with_name("umd-7-0x12.log")
        second.write_text(f"{HEADER}\n{marker}\n", encoding="utf-8")
        report = json.loads(subprocess.check_output([str(TOOL), self.path.parent, "--json"]))
        activity = [m for m in report["matrix"] if m["kind"] in ("call", "peak")]
        self.assertEqual([m["feature"] for m in activity], ["D3D12 CopyTiles texture calls"])
        sampled, marker_only = activity[0]["evidence"]
        self.assertEqual((sampled["process"], sampled["first_line"], sampled["line"], sampled["value"]), (0, 2, 3, 2))
        self.assertEqual((marker_only["process"], marker_only["line"]), (1, 2))
        self.assertIsNone(marker_only["value"])

    def test_matrix_counts_scenes_separately_from_process_logs(self):
        menu, play = (self.path.parent / scene for scene in ("menu", "play"))
        menu.mkdir()
        play.mkdir()
        shared = "umd12 fallback ResolveQueryData occlusion"
        local = "umd12 fallback ResolveQueryData binary_occlusion"
        for name in (self.path.name, "umd-7-0x12.log"):
            (menu / name).write_text(f"{HEADER}\n{shared}\n{local}\n", encoding="utf-8")
        (play / self.path.name).write_text(f"{HEADER}\n{shared}\n", encoding="utf-8")
        report = json.loads(subprocess.check_output([str(TOOL), menu, play, "--json"]))
        paths = {m["feature"]: m for m in report["matrix"] if m["kind"] == "fallback"}
        common = paths["D3D12 ResolveQueryData occlusion"]
        self.assertEqual(common["scenes"], ["menu", "play"])
        self.assertEqual(common["applications"], ["Städte Test.exe"])
        self.assertEqual(len(common["evidence"]), 3)
        menu_only = paths["D3D12 ResolveQueryData binary_occlusion"]
        self.assertEqual(menu_only["scenes"], ["menu"])
        self.assertEqual(len(menu_only["evidence"]), 2)

    def test_actual_failures_and_stub_calls(self):
        row = self.read("umd12 FAIL CreateGraphicsPipelineState hr=0x80004005 vs 0x11",
                        "umd12 STUB first called: CORE[9] CreateFoo", "first call of table slot 0x20",
                        "umd12 ExecuteBundle: bundles are not carried out yet",
                        "umd12 CopyTiles for textures left out", "umd12 CopyTiles for textures left out",
                        "umd async: ends: 100 presents, 2 bound waits, 0 timeouts, 0 failed signals")
        self.assertEqual([r["kind"] for r in row["findings"]], ["failure", "stub", "stub", "fallback", "fallback"])
        self.assertEqual(row["findings"][-1]["occurrences"], 2)
        self.assertIn("0x80004005", row["findings"][0]["feature"])

    def test_refuse_mixed_or_invalid_profiles(self):
        for bad in [HEADER, STATS.replace("pid=7", "pid=8"), "umd11 stats unknown",
                    "umd11 fallback pid=8 device=1 feature=occlusion", "umd12 frame 1 (0 us since the last): draws bad"]:
            with self.subTest(line=bad), self.assertRaises(ValueError):
                self.read(bad)
        with self.assertRaises(ValueError):
            self.read(STATS, header="OpenAdapter10_2 interface 0x1")
        with self.assertRaises(ValueError):
            self.read(STATS, header=HEADER.replace("Städte", "C:\\Games\\Städte"))

    def test_incomplete_write(self):
        row = self.read(STATS, "umd12 FAIL cut", end="")
        self.assertTrue(row["truncated_line"])
        self.assertFalse(row["findings"])

    def test_empty_capture_cannot_disappear_from_comparison(self):
        self.read(STATS)
        empty = self.path.parent / "empty-scene"
        empty.mkdir()
        result = subprocess.run([str(TOOL), str(self.path.parent), str(empty), "--json"],
                                capture_output=True, text=True)
        self.assertEqual(result.returncode, 2)
        self.assertIn("empty-scene", result.stderr)
        self.assertEqual(result.stdout, "")

    def test_query_heap_and_resolution_are_distinct(self):
        heap = "umd12 occlusion queries: always visible (stand-in)"
        self.assertFalse(self.read(heap)["findings"])
        html = subprocess.check_output([str(TOOL), str(self.path), "--html"], text=True)
        self.assertIn("Erst ResolveQueryData belegt das Auslesen", html)
        counted = self.read("umd12 occlusion queries: counted (DXMT)")
        self.assertFalse(counted["findings"])
        html = subprocess.check_output([str(TOOL), str(self.path), "--html"], text=True)
        self.assertIn("Zählmodus gewählt", html)
        self.assertNotIn("Fester Sichtbarkeitswert", html)
        row = self.read(heap, "umd12 first CopyTiles texture calls: CopyTiles format, flags 0x1c 0x2",
                        "umd12 fallback ResolveQueryData occlusion",
                        "umd11 FAIL CreateShader failed hr=0x80004005 runtime=0x8007000e")
        self.assertEqual(row["first_lines"]["D3D12 CopyTiles texture calls"], 3)
        self.assertEqual([x["first_line"] for x in row["findings"]], [4, 5])
        self.assertIn("0x8007000e", row["findings"][1]["feature"])

    def test_html_escapes_driver_text(self):
        self.read("umd12 STUB first called: CL[9] <script>bad()</script>", STATS)
        html = subprocess.check_output([str(TOOL), str(self.path), "--html"], text=True)
        self.assertIn("&lt;script&gt;bad()", html)
        self.assertEqual(html.count("<script>"), 1)
        self.assertIn("Zeile 2", html)
        self.assertIn("Zeile 3", html)

    def test_html_keeps_query_only_profile_and_marks_truncation(self):
        self.read("CheckFormatSupport format, answer 0x0000006700000000", "umd12 FAIL cut", end="")
        html = subprocess.check_output([str(TOOL), self.path, "--html"], text=True)
        self.assertIn("Letzte Zeile unvollständig", html)
        self.assertIn("Keine bekannten Aufrufe im Profil", html)
        self.assertIn('<tr data-k="query" hidden>', html)
        self.assertIn("CheckFormatSupport 103 NV12", html)
        self.assertIn("Zeile 2", html)
        self.assertNotIn('<tr data-k="failure"', html)

    def test_html_matrix_escapes_scene_and_shows_shared_fallback(self):
        scenes = [self.path.parent / scene for scene in ("menu & intro", "play")]
        for scene in scenes:
            scene.mkdir()
            (scene / self.path.name).write_text(f"{HEADER}\numd12 fallback ResolveQueryData occlusion\n",
                                                encoding="utf-8")
        html = subprocess.check_output([str(TOOL), *scenes, "--html"], text=True)
        self.assertNotIn("menu & intro", html)
        self.assertIn("Gemeinsame Ersatzpfade", html)
        self.assertIn("Szenenunterschiede", html)
        self.assertIn('<table id="matrix"', html)
        matrix = html.partition('<table id="matrix"')[2].partition("</table>")[0]
        self.assertIn("menu &amp; intro", matrix)
        self.assertIn("play", matrix)
        self.assertIn("ResolveQueryData occlusion", matrix)
        self.assertIn("Zeile 2", html)

    def test_child_and_launcher_separate_even_with_reused_pid(self):
        self.read(STATS)
        second = self.path.with_name("umd-7-0x12.log")
        second.write_text(HEADER.replace("Städte Test", "Launcher") + "\n")
        command = [str(TOOL), str(second.parent)]
        rows = json.loads(subprocess.check_output(command + ["--json"]))["processes"]
        self.assertEqual([r["exe"] for r in rows], ["Städte Test.exe", "Launcher.exe"])
        self.assertFalse(rows[1]["d3d11_devices"])
        self.assertIn("maps 4", subprocess.check_output(command, text=True))


if __name__ == "__main__":
    unittest.main()
