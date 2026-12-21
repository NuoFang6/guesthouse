# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
"""Usage: python3 -IB tools/kosm-cache/test_warm.py -v"""
import importlib.util
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
from types import SimpleNamespace
import zlib

spec = importlib.util.spec_from_file_location("warm", Path(__file__).with_name("warm.py"))
warm = importlib.util.module_from_spec(spec)
spec.loader.exec_module(warm)
KEY = b"%024x%016x" % (6, 42)
GPU = {"pipelineCacheUUID": "12" * 16, "deviceID": "0x0064", "vendorID": "0x1111"}
ELF = b"\x7fELF\x02\x01" + bytes(12) + b"\xb7\x00"
LOG = """Fossilize INFO:   vendorID: 0x1111
Fossilize INFO:   deviceID: 0x64
Fossilize INFO: Playing back 1 graphics pipelines took 0.1 s
Fossilize INFO: Playing back 0 compute pipelines took 0.0 s
Fossilize INFO: Playing back 0 raytracing pipelines took 0.0 s
Fossilize INFO: Replayed 2 objects in 1 ms:
MESA: info: disk shader cache:  hits = 1, misses = 0
"""


def entry(blob):
    return KEY + struct.pack("<4I", len(blob), 1, zlib.crc32(blob), len(blob)) + blob


class WarmTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.driver = self.root / "driver"
        self.driver.write_bytes(ELF)
        icd = self.root / "native.json"
        icd.write_text(json.dumps({"ICD": {"library_path": str(self.driver)}}))
        self.db = self.root / "pipelines.foz"
        self.db.write_bytes(warm.MAGIC + entry(b"source"))
        self.args = SimpleNamespace(threads=3, timeout=1, verbose=False, force=False, icd=icd,
                                    application=None, cache_size=None,
                                    db=self.db, replay="replay")
        self.target = self.root / "native"
        self.target.mkdir()
        self.data = self.target / "foz_cache.foz"
        self.idx = self.target / "foz_cache_idx.foz"
        self.gpu = GPU.copy()
        self.log = LOG
        self.key = KEY
        self.calls = 0
        mocks = patch.multiple(warm, invoke=self.invoke,
                               probe=lambda args: (self.gpu, Path("native")))
        mocks.start()
        self.addCleanup(mocks.stop)

    def invoke(self, command, root, timeout, args):
        self.calls += 1
        self.assertEqual(root, self.root)
        receipt = command[-1].parent / ("r." + "21" * 16 + ".1.foz")
        receipt.write_bytes(warm.MAGIC + self.key + struct.pack("<4I", 0, 1, 0, 0))
        if not self.data.exists():
            self.data.write_bytes(warm.MAGIC + entry(b"data"))
            self.idx.write_bytes(warm.MAGIC + KEY + struct.pack("<4IQ", 8, 1, 0, 8, 56))
            (self.target / "index").write_bytes(b"index")
            return LOG.replace("misses = 0", "misses = 1")
        return self.log

    def apply(self):
        report, keys = warm.archive(self.db)
        return warm.warm(self.args, report, keys, {self.db: warm.snapshot(self.db)}, self.root)

    def test_skip_revalidate_and_invalidate(self):
        self.assertEqual(len(self.apply()["runs"]), 2)
        self.assertEqual(self.apply()["status"], "unchanged")
        self.assertEqual(self.calls, 2)
        self.driver.write_bytes(ELF + b"new")
        self.assertEqual(self.apply()["status"], "verified")
        self.gpu["deviceUUID"] = "ab" * 16
        self.assertEqual(self.apply()["status"], "verified")
        before = self.db.stat()
        self.db.write_bytes(warm.MAGIC + entry(b"edited"))
        os.utime(self.db, ns=(before.st_atime_ns, before.st_mtime_ns))
        self.assertEqual(self.apply()["status"], "verified")
        self.assertEqual(self.calls, 5)
        self.data.unlink()
        self.idx.unlink()
        self.assertEqual(len(self.apply()["runs"]), 2)

    def test_failed_force_removes_previous_success(self):
        self.apply()
        self.args.force = True
        with patch.object(warm, "invoke", side_effect=subprocess.TimeoutExpired("replay", 1)):
            with self.assertRaises(subprocess.TimeoutExpired):
                self.apply()
        self.args.force = False
        self.assertEqual(self.apply()["status"], "verified")

    def test_reject_partial_or_wrong_architecture(self):
        for db in (warm.MAGIC, warm.MAGIC + entry(b""), self.db.read_bytes()[:-1],
                   warm.MAGIC + entry(b"x") + entry(b"x"), warm.MAGIC + entry(b"x")[:-1] + b"y"):
            self.db.write_bytes(db)
            with self.assertRaises(ValueError):
                warm.archive(self.db)
        self.driver.write_bytes(ELF[:-2] + b"\x3e\x00")
        with self.assertRaises(ValueError):
            warm.native_digest(self.driver)

    def test_no_false_success_even_with_exit_zero(self):
        self.apply()
        self.args.force = True
        for log in (LOG + "Fossilize ERROR: failed\n", LOG.replace("1 graphics", "0 graphics"),
                    LOG.replace("0x64", "0x65"), LOG.replace("hits = 1", "hits = 0"),
                    LOG.replace("misses = 0", "misses = 1"), LOG.split("MESA:")[0]):
            self.log = log
            with self.assertRaises(ValueError):
                self.apply()
        self.log = LOG
        self.key = b"0" * 40
        with self.assertRaisesRegex(ValueError, "unexpected replay key"):
            self.apply()
        self.key = KEY
        self.gpu["pipelineCacheUUID"] = "ff" * 16
        with self.assertRaisesRegex(ValueError, "pipelineCacheUUID"):
            self.apply()
        self.assertFalse(list((self.root / ".kosm-warm").glob("*.json")))

    def test_no_fallback_to_unrelated_cache(self):
        self.apply()
        self.idx.unlink()
        (self.root / "other").mkdir()
        (self.root / "other/foz_cache_idx.foz").write_bytes(warm.MAGIC)
        with self.assertRaisesRegex(ValueError, "incomplete"):
            self.apply()
        self.idx.symlink_to(self.root / "other/foz_cache_idx.foz")
        with self.assertRaisesRegex(ValueError, "unsafe"):
            self.apply()
        self.assertEqual(self.calls, 2)
        with patch.dict(os.environ, {"MESA_DISK_CACHE_READ_ONLY_FOZ_DBS": "unrelated",
                                     "VK_ICD_FILENAMES": "foreign", "MESA_SHADER_CACHE_DISABLE": "1"}):
            env = warm.environment(self.root, self.args)
        self.assertNotIn("MESA_DISK_CACHE_READ_ONLY_FOZ_DBS", env)
        self.assertNotIn("VK_ICD_FILENAMES", env)
        self.assertNotIn("MESA_SHADER_CACHE_DISABLE", env)
        self.assertNotIn("MESA_DRICONF_EXECUTABLE_OVERRIDE", env)
        self.assertEqual(env["VK_DRIVER_FILES"], str(self.args.icd))

    def test_application_cache_size_and_index_invalidate_receipt(self):
        self.apply()
        self.args.application = "demo"
        self.assertEqual(self.apply()["status"], "verified")
        self.args.cache_size = "2G"
        self.assertEqual(self.apply()["status"], "verified")
        (self.target / "index").write_bytes(b"new index")
        self.assertEqual(self.apply()["status"], "verified")
        self.assertEqual(self.apply()["status"], "unchanged")

    def test_relative_library_rejected_before_probe(self):
        self.args.icd.write_text(json.dumps({"ICD": {"library_path": "generic.so"}}))
        with self.assertRaisesRegex(ValueError, "absolute library_path"):
            self.apply()
        self.assertEqual(self.calls, 0)

    def test_refuse_symlinked_state_and_cache_directories(self):
        state = self.root / ".kosm-warm"
        state.symlink_to(self.target, target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "symlink in state"):
            self.apply()
        state.unlink()
        self.target.rmdir()
        self.target.symlink_to(self.root, target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "symlink in Mesa"):
            self.apply()
        self.assertEqual(self.calls, 0)

    def test_dry_run_needs_no_runtime_and_writes_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "in.foz"
            path.write_bytes(self.db.read_bytes())
            command = [sys.executable, "-IB", warm.__file__, str(path)]
            run = subprocess.run(command, capture_output=True, check=True, timeout=10)
            self.assertEqual(json.loads(run.stdout)["status"], "dry-run")
            run = subprocess.run(command + ["--apply"], capture_output=True, timeout=10)
            self.assertNotEqual(run.returncode, 0)
            self.assertIn(b"--apply requires", run.stderr)
            self.assertEqual(list(Path(tmp).iterdir()), [path])

    def test_deflate_stream_must_end_at_declared_size(self):
        blob = zlib.compress(b"shader")
        for size, data in [(6, blob), (5, blob), (6, blob + b"trailing"), (6, blob[:-1])]:
            self.db.write_bytes(warm.MAGIC + warm.HEADER.pack(KEY, len(data), 2, 0, size) + data)
            if size == 6 and data == blob:
                self.assertEqual(warm.archive(self.db)[1], {KEY})
            else:
                with self.assertRaises(ValueError):
                    warm.archive(self.db)


@unittest.skipUnless(os.name == "posix", "process groups require POSIX")
class ProcessTest(unittest.TestCase):
    def test_probe_output_is_bounded(self):
        args = SimpleNamespace(icd="test.json", application=None, cache_size=None, verbose=False)
        command = [sys.executable, "-I", "-c", "print('x' * 256)"]
        with tempfile.TemporaryDirectory() as root:
            self.assertEqual(len(warm.invoke(command, root, 5, args)), 257)
            with patch.object(warm, "MAX_LOG_BYTES", 128):
                with self.assertRaisesRegex(ValueError, "excessive command output"):
                    warm.invoke(command, root, 5, args)

    def test_silent_process_times_out(self):
        args = SimpleNamespace(icd="test.json", application=None, cache_size=None, verbose=False)
        command = [sys.executable, "-I", "-c", "import time; time.sleep(10)"]
        with tempfile.TemporaryDirectory() as root:
            with self.assertRaises(subprocess.TimeoutExpired):
                warm.invoke(command, root, 0.1, args)

    def test_probe_matches_driver_and_cache_uuid(self):
        uuid = GPU["pipelineCacheUUID"]
        fields = dict(GPU, driverID="DRIVER_ID_MESA_KOSMICKRISP", deviceName="Test",
                      driverUUID=uuid, deviceUUID=uuid)
        output = "GPU0:\n" + "".join(f"  {k} = {v}\n" for k, v in fields.items())

        def fake_probe(command, root, timeout, args):
            (Path(root) / "mesa_shader_cache_sf" / (uuid * 2) / "kosmickrisp").mkdir(parents=True)
            return output

        args = SimpleNamespace(vulkaninfo="test-probe")
        with patch.object(warm, "invoke", fake_probe):
            self.assertEqual(warm.probe(args)[0], fields)
            output = output.replace("pipelineCacheUUID = " + uuid, "pipelineCacheUUID = " + "ff" * 16)
            with self.assertRaisesRegex(ValueError, "UUID and Mesa cache directory disagree"):
                warm.probe(args)


if __name__ == "__main__":
    unittest.main()
