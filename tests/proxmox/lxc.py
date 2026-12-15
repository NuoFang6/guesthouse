"""Offline checks for guesthouse-pve lxc. No real CT, GPU or Proxmox tools."""

from contextlib import redirect_stderr, redirect_stdout
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import shlex
import socket
import stat
import subprocess
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import mock_open, patch


path = Path(__file__).resolve().parents[2] / "packaging/proxmox/guesthouse-pve-lxc.py"
spec = importlib.util.spec_from_file_location("lxc", path)
lxc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lxc)

DEVICE = "/dev/dri/renderD128"
MAPPING = f"path={DEVICE},uid=0,gid=104,mode=0660"
SNAPSHOT = b"\n[old]\ndev1: /dev/dri/card0\n"


def node(major, minor, mode=stat.S_IFCHR):
    return SimpleNamespace(st_mode=mode, st_rdev=os.makedev(major, minor))


class Lxc(unittest.TestCase):
    def setUp(self):
        self.current = {"unprivileged": 1, "dev0": "/dev/null"}
        self.status = "stopped"
        self.warning = ""
        self.digest_override = None
        self.writes = []
        self.enterContext(patch.dict(os.environ, GUESTHOUSE_PVE_ROOT=""))
        self.enterContext(patch.object(os, "geteuid", return_value=0))
        self.enterContext(patch.object(socket, "gethostname", return_value="pve.local"))
        self.enterContext(patch.object(Path, "exists", return_value=False))
        self.raw = self.enterContext(patch.object(Path, "read_bytes", side_effect=lambda: self.config()))
        self.sysfs = self.enterContext(patch.object(Path, "read_text", return_value="226:128\n"))
        self.device = self.enterContext(patch.object(Path, "lstat", return_value=node(226, 128)))
        self.link = self.enterContext(patch.object(Path, "is_symlink", return_value=False))
        self.other = self.enterContext(patch.object(Path, "stat", return_value=node(1, 3)))
        self.enterContext(patch.object(subprocess, "run", side_effect=self.command))

    def config(self):
        comments = "".join(f"#{line}\n" for line in str(self.current.get("description", "")).splitlines())
        body = json.dumps(self.current, sort_keys=True)
        return (comments + body).encode() + SNAPSHOT

    def digest(self):
        return hashlib.sha1(self.config(), usedforsecurity=False).hexdigest()

    def command(self, args, **kwargs):
        if args == ("pveversion",):
            return subprocess.CompletedProcess(args, 0, "pve-manager/9.3\n", "")
        if args == ("pvesh", "get", "/nodes/pve/lxc/303/config", "--current", "1", "--output-format", "json"):
            payload = dict(self.current)
            if self.digest_override is None:
                payload["digest"] = self.digest()
            elif self.digest_override != "":
                payload["digest"] = self.digest_override
            return subprocess.CompletedProcess(args, 0, json.dumps(payload) + "\n", self.warning)
        if args == ("pct", "status", "303"):
            return subprocess.CompletedProcess(args, 0, f"status: {self.status}\n", "")
        self.assertEqual(args[:3], ("pct", "set", "303"))
        self.writes.append(args)
        if args[4] != self.digest():
            return subprocess.CompletedProcess(args, 1, "", "configuration modified")
        self.current[args[5][2:]] = args[6]
        return subprocess.CompletedProcess(args, 0, "", "")

    def invoke(self, *options, device=DEVICE):
        argv = ["lxc", "--ctid", "303", "--device", device, "--gid", "104", *options]
        with patch.object(sys, "argv", argv), redirect_stdout(io.StringIO()) as output:
            lxc.main()
        return output.getvalue()

    def test_preview_and_apply_use_the_full_digest_and_first_free_slot(self):
        digest = self.digest()
        expected = ("pct", "set", "303", "--digest", digest, "--dev1", MAPPING)
        for options in ((), ("--dry-run",)):
            preview = self.invoke(*options)
            self.assertIn(shlex.join(expected), preview)
            self.assertIn("pct set 303 --delete dev1", preview)
            self.assertEqual(self.writes, [])
        self.assertIn("Added dev1", self.invoke("--apply"))
        self.assertIn("already configured on dev1", self.invoke("--apply"))
        self.assertEqual(self.writes, [expected])

    def test_first_device_uses_dev0(self):
        self.current = {"unprivileged": 1}
        self.assertIn("Added dev0", self.invoke("--apply"))
        self.assertEqual(self.writes[0][-2:], ("--dev0", MAPPING))
        self.assertEqual(self.current, {"unprivileged": 1, "dev0": MAPPING})

    def test_multiline_description_with_colons_is_accepted(self):
        self.current["description"] = (
            "GPU render container\n"
            "owner: media:team\n"
            "url: https://example.invalid:8443/path\n"
            "[PENDING]\n"
        )
        self.assertIn("Added dev1", self.invoke("--apply"))
        self.assertEqual(self.writes[0][-2:], ("--dev1", MAPPING))
        self.assertEqual(self.current["dev1"], MAPPING)

    def test_changed_device_is_refused_before_set(self):
        self.device.side_effect = [node(226, 128), node(226, 0)]
        with self.assertRaisesRegex(ValueError, "DRM"):
            self.invoke("--apply")
        self.assertEqual(self.writes, [])

    def test_digest_rejection_does_not_retry(self):
        def changed():
            self.current["memory"] = 1024
            return "yes\n"

        tty = mock_open()
        tty.return_value.readline.side_effect = changed
        with patch("builtins.open", tty), redirect_stderr(io.StringIO()), self.assertRaisesRegex(ValueError, "pct"):
            self.invoke("--confirm")
        self.assertEqual(len(self.writes), 1)
        self.assertNotIn("dev1", self.current)

    def test_invalid_or_missing_digest_is_refused(self):
        for bad in ("", "not-a-digest"):
            self.digest_override = bad
            with self.subTest(digest=bad), self.assertRaisesRegex(ValueError, "digest"):
                self.invoke("--apply")
        self.assertEqual(self.writes, [])

    def test_mixed_config_revisions_are_refused(self):
        self.raw.side_effect = [self.config(), self.config() + b"\n"]
        with self.assertRaisesRegex(ValueError, "changed"):
            self.invoke("--apply")
        self.assertEqual(self.writes, [])

    def test_pending_changes(self):
        for section in ("[PENDING]", "[pve:pending]", "  [PENDING]  "):
            self.raw.side_effect = [self.config() + section.encode() + b"\nmemory: 512\n"]
            with self.subTest(section=section), self.assertRaisesRegex(ValueError, "pending"):
                self.invoke("--apply")
        self.assertEqual(self.writes, [])

    def test_running_at_preview_or_just_before_set(self):
        self.status = "running"
        with self.assertRaisesRegex(ValueError, "stopped"):
            self.invoke("--apply")
        self.status = "stopped"

        def started():
            self.status = "running"
            return "yes\n"

        tty = mock_open()
        tty.return_value.readline.side_effect = started
        with patch("builtins.open", tty), redirect_stderr(io.StringIO()), self.assertRaisesRegex(ValueError, "stopped"):
            self.invoke("--confirm")
        self.assertEqual(self.writes, [])

    def test_only_unlocked_unprivileged_containers(self):
        for settings in ({"unprivileged": 0}, {"unprivileged": "0"}, {"hostname": "example"},
                         {"unprivileged": 1, "lock": "backup"},
                         {"unprivileged": 1, "template": 1}, {"unprivileged": 1, "template": "1"}):
            self.current = dict(settings)
            with self.subTest(settings=settings), self.assertRaisesRegex(ValueError, "unprivileged"):
                self.invoke("--apply")
        self.assertEqual(self.writes, [])

    def test_wrong_device_or_alias(self):
        for device in ("/dev/dri/card0", "/dev/null", "/dev/dri/../dri/renderD128"):
            with self.subTest(device=device), redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                self.invoke("--apply", device=device)
        for info in (node(1, 128), node(226, 0), node(226, 128, stat.S_IFREG), node(226, 128, stat.S_IFLNK)):
            self.device.return_value = info
            with self.subTest(info=info), self.assertRaisesRegex(ValueError, "DRM"):
                self.invoke("--apply")
        self.device.return_value = node(226, 128)
        self.link.return_value = True
        with self.assertRaisesRegex(ValueError, "DRM"):
            self.invoke("--apply")
        self.link.return_value = False
        self.sysfs.return_value = "226:129\n"
        with self.assertRaisesRegex(ValueError, "DRM"):
            self.invoke("--apply")
        self.assertEqual(self.writes, [])

    def test_conflicting_devices_and_mounts_are_left_alone(self):
        for extra in ({"dev1": f"{DEVICE},gid=105"}, {"dev1": f"{DEVICE},gid=104,mode=0666"},
                      {"dev1": f"{MAPPING},gid=104"}, {"dev1": MAPPING, "dev2": MAPPING},
                      {"lxc": [["lxc.mount.entry", "example"]]}, {"lxc.mount.entry": "example"},
                      {"mp0": "/dev/dri,mp=/mnt"}, {"mp0": "/mnt,mp=/dev"}):
            self.current = {"unprivileged": 1, **extra}
            with self.subTest(extra=extra), self.assertRaises(ValueError):
                self.invoke("--apply")
        self.current = {"unprivileged": 1, "dev0": "/dev/alias"}
        self.other.return_value = node(226, 0)
        with self.assertRaisesRegex(ValueError, "DRM"):
            self.invoke("--apply")
        self.assertEqual(self.writes, [])

    def test_pvesh_warning_blocks_changes(self):
        self.warning = "ignoring invalid line"
        with self.assertRaisesRegex(ValueError, "warning"):
            self.invoke("--apply")
        self.assertEqual(self.writes, [])


if __name__ == "__main__":
    unittest.main()
