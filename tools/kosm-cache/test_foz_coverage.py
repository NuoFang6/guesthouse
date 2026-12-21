#!/usr/bin/env python3
# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
# Usage: python3 -IB tools/kosm-cache/test_foz_coverage.py

import base64
import csv
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib


TOOL = Path(__file__).with_name("foz-coverage")
MAGIC = b"\x81FOSSILIZEDB\0\0\0\x06"
HEADER = struct.Struct("<40s4I")


def h(value):
    return f"{value:016x}"


def blob(section, number, **state):
    return json.dumps({"version": 6, section: {h(number): state}}).encode()


def record(tag, number, data=b"", compressed=False, bad_crc=False):
    stored = zlib.compress(data) if compressed else data
    crc = zlib.crc32(stored) ^ int(bad_crc)
    return HEADER.pack(f"{tag:024x}{h(number)}".encode(), len(stored),
                       2 if compressed else 1, crc, len(data)) + stored


def shader(number):
    code = struct.pack("<5I", 0x07230203, 0x00010000, 0, 1, 0)
    return record(4, number, blob("shaderModules", number, codeSize=len(code),
                                  code=base64.b64encode(code).decode()), compressed=True)


def graphics(number, layout=0, render_pass=0, base=0, modules=(), libraries=()):
    return record(6, number, blob("graphicsPipelines", number,
                                  layout=h(layout), renderPass=h(render_pass), basePipelineHandle=h(base),
                                  stages=[{"module": h(module), "name": h(11)} for module in modules],
                                  pNext=[{"sType": 1000290000, "libraries": [h(lib) for lib in libraries]}]))


def raytracing(number, libraries=()):
    return record(9, number, blob("raytracingPipelines", number,
                                  layout=h(0), basePipelineHandle=h(0),
                                  libraryInfo={"libraries": [h(lib) for lib in libraries]}))


class CoverageTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.directory = Path(directory.name)

    def write(self, name, *records):
        path = self.directory / name
        path.write_bytes(MAGIC + b"".join(records))
        return path

    def call(self, *args, check=True):
        return subprocess.run([sys.executable, "-IB", TOOL, *args], text=True,
                              capture_output=True, check=check, timeout=10)

    def test_typed_union_and_pipeline_dependencies(self):
        whitelist = self.write("list.foz", record(6, 7), record(9, 7), record(7, 7),
                               record(4, 4), record(4, 12))
        g = graphics(7, layout=4, render_pass=5, base=10, modules=(4,), libraries=(6,))
        r = raytracing(7, libraries=(6,))
        c = record(7, 7, blob("computePipelines", 7, layout=h(4), basePipelineHandle=h(0),
                              stage={"module": h(40)}))
        source_a = self.write("a.foz", g, r, c, record(4, 4), record(4, 12))
        sampler = record(1, 2, blob("samplers", 2))
        descriptor = record(2, 3, blob("setLayouts", 3, bindings=[{"immutableSamplers": [h(2)]}]))
        layout = record(3, 4, blob("pipelineLayouts", 4, setLayouts=[h(3), h(0)]))
        render_pass = record(5, 5, blob("renderPasses2", 5))
        module = shader(4)
        library = graphics(6)
        base = graphics(10)
        ray_library = raytracing(6)
        source_b = self.write("b.foz", sampler, descriptor, layout, render_pass, module, library,
                              base, ray_library, shader(11), record(1, 40, blob("samplers", 40)))
        details = self.directory / "details.tsv"
        out = self.directory / "out.foz"
        report = json.loads(self.call(whitelist, source_a, source_b, "--details", details,
                                      "--subset", out).stdout)
        self.assertEqual(report["union"]["shader_module"],
                         {"whitelist": 2, "payload": 1, "identifier_only": 1, "missing": 0})
        self.assertEqual(report["subset"]["complete_roots"], {"graphics_pipeline": 1, "raytracing_pipeline": 1})
        self.assertEqual(report["subset"]["blocked_roots"], {"compute_pipeline": 1})
        self.assertIn(f"shader_module {h(40)}", report["subset"]["issues"])
        with details.open() as stream:
            rows = {(row["tag"], row["hash"]): row for row in csv.DictReader(stream, delimiter="\t")}
        self.assertEqual(rows["4", h(12)]["coverage"], "identifier_only")
        self.assertEqual(rows["7", h(7)]["in_subset"], "0")

        payload = out.read_bytes()[16:]
        entries = []
        while payload:
            _, size, _, _, _ = HEADER.unpack_from(payload)
            end = HEADER.size + size
            entries.append(payload[:end])
            payload = payload[end:]
        self.assertCountEqual(entries, [sampler, descriptor, layout, render_pass, module,
                                        library, base, ray_library, g, r])
        self.assertLess(entries.index(sampler), entries.index(descriptor))
        self.assertLess(entries.index(library), entries.index(g))

    def test_recover_duplicate_and_report_cycle_and_truncation(self):
        whitelist = self.write("list.foz", *(record(6, n) for n in (1, 2, 3, 4)))
        good = graphics(1)
        source = self.write("source.foz", record(6, 1, b"wrong", bad_crc=True), good,
                            graphics(2, base=3), graphics(3, base=2), graphics(4)[:-1])
        out = self.directory / "out.foz"
        report = json.loads(self.call(whitelist, source, "--subset", out).stdout)
        self.assertEqual(report["union"]["graphics_pipeline"]["missing"], 1)
        self.assertEqual(report["subset"]["complete_roots"], {"graphics_pipeline": 1})
        self.assertEqual(report["subset"]["blocked_roots"], {"graphics_pipeline": 2})
        self.assertEqual(report["sources"][0]["truncated_at"], source.stat().st_size - len(graphics(4)) + 1)
        self.assertEqual(out.read_bytes(), MAGIC + good)

    def test_bad_input_and_existing_output(self):
        whitelist = self.write("list.foz", record(6, 1))
        source = self.write("source.foz", graphics(1))
        result = self.call(whitelist, source, "--subset", source, check=False)
        self.assertEqual(result.returncode, 1)
        self.assertIn("output already exists", result.stderr)
        self.assertEqual(source.read_bytes(), MAGIC + graphics(1))
        source.write_bytes(b"not a database")
        result = self.call(whitelist, source, check=False)
        self.assertEqual(result.returncode, 1)
        self.assertIn("expected a Fossilize StreamArchive", result.stderr)

    def test_v5_keys_are_compared_without_exporting_files(self):
        wanted = self.write("wanted.foz", record(6, 9))
        source = self.write("v5.foz")
        source.write_bytes(MAGIC[:-1] + b"\x05" + graphics(9))
        before = set(self.directory.iterdir())
        report = json.loads(self.call(wanted, source).stdout)
        self.assertEqual(report["union"]["graphics_pipeline"]["payload"], 1)
        self.assertEqual(set(self.directory.iterdir()), before)

    def test_subset_can_be_inspected_by_the_warmer(self):
        wanted = self.write("wanted.foz", record(6, 9))
        source = self.write("source.foz", graphics(9, modules=(5,)), shader(5))
        subset = self.directory / "result.foz"
        self.call(wanted, source, "--subset", subset)
        command = [sys.executable, "-IB", TOOL.with_name("warm.py"), subset]
        result = subprocess.run(command, capture_output=True, check=True, timeout=10)
        report = json.loads(result.stdout)
        self.assertEqual(report["status"], "dry-run")
        self.assertEqual(report["pipelines"], {"graphics": 1, "compute": 0, "raytracing": 0})

    def test_truncated_request_never_publishes_output(self):
        wanted = self.write("wanted.foz", record(6, 1), record(6, 2)[:-1])
        source = self.write("source.foz", graphics(1))
        out = self.directory / "result.foz"
        result = self.call(wanted, source, "--subset", out, check=False)
        self.assertIn("truncated whitelist", result.stderr)
        self.assertFalse(out.exists())

    def test_bad_compressed_size_blocks_only_invalid_pipeline(self):
        wanted = self.write("wanted.foz", record(6, 1), record(6, 2))
        compressed = zlib.compress(b"z" * 8192)
        broken = HEADER.pack(f"{6:024x}{1:016x}".encode(), len(compressed), 2, 0, 4)
        source = self.write("source.foz", broken + compressed, graphics(2))
        out = self.directory / "result.foz"
        report = json.loads(self.call(wanted, source, "--subset", out).stdout)
        self.assertEqual(report["subset"]["blocked_roots"], {"graphics_pipeline": 1})
        self.assertEqual(out.read_bytes(), MAGIC + graphics(2))


if __name__ == "__main__":
    unittest.main()
