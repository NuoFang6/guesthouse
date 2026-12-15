"""Offline checks for manual installation. Never run qm or read a real ISO."""
import base64
import importlib.util
import io
import subprocess
import tarfile
import tempfile
from types import SimpleNamespace
from pathlib import Path
import sys
import unittest
from unittest.mock import mock_open, patch


path = Path(__file__).resolve().parents[2] / "packaging/proxmox/guesthouse-pve-create.py"
spec = importlib.util.spec_from_file_location("create", path)
create = importlib.util.module_from_spec(spec)
spec.loader.exec_module(create)


class Profiles(unittest.TestCase):
    def invoke(self, *args, probe_result=None):
        argv = ["create", "--vmid", "301", "--storage", "ssd", "--iso", "local:iso/test.iso", *args]
        if probe_result is None:
            probe_result = subprocess.CompletedProcess([], 0, stdout="", stderr="")
        with (patch.object(sys, "argv", argv), patch.object(create, "check_target", return_value=("/test.iso", 1)),
              patch.object(create, "run") as run,
              patch.object(create.subprocess, "run", return_value=probe_result) as probe,
              patch.object(create.os, "cpu_count", return_value=4), patch("builtins.print")):
            create.main()
            return run, probe

    def test_preview(self):
        run, probe = self.invoke("--profile", "server", "--distro", "debian")
        run.assert_not_called()
        probe.assert_not_called()

    def test_linux(self):
        run, probe = self.invoke("--profile", "desktop", "--distro", "fedora", "--apply")
        run.assert_called_once()
        self.assertEqual(run.call_args.args[:3], ("qm", "create", "301"))
        self.assertIn("order=scsi0;ide2", run.call_args.args)
        self.assertNotIn("--net0", run.call_args.args)
        probe.assert_not_called()

    def test_windows(self):
        run, probe = self.invoke("--profile", "windows-server", "--apply")
        probe.assert_called_once()
        self.assertEqual(probe.call_args.args[0][-2:], ["--iso", "/test.iso"])
        run.assert_called_once()
        self.assertIn("order=sata0;ide2", run.call_args.args)
        self.assertNotIn("--args", run.call_args.args)

    def test_windows_without_7zip(self):
        missing = subprocess.CompletedProcess([], 3, stdout="", stderr="Error: 7-Zip missing\n")
        stdout = io.StringIO()
        argv = ["create", "--vmid", "301", "--storage", "ssd", "--iso", "local:iso/test.iso",
                "--profile", "windows-server", "--apply"]
        with (patch.object(sys, "argv", argv), patch.object(create, "check_target", return_value=("/test.iso", 1)),
              patch.object(create, "run") as run,
              patch.object(create.subprocess, "run", return_value=missing) as probe,
              patch.object(create.os, "cpu_count", return_value=4),
              patch.object(sys, "stdout", stdout)):
            create.main()
        probe.assert_called_once()
        run.assert_called_once()
        self.assertIn("skipping Windows Server ISO inspection", stdout.getvalue())
        self.assertIn("apt install 7zip", stdout.getvalue())

    def test_windows_probe_failure(self):
        failed = subprocess.CompletedProcess([], 1, stdout="", stderr="Error: invalid ISO\n")
        with self.assertRaisesRegex(ValueError, "Windows Server ISO inspection failed"):
            self.invoke("--profile", "windows-server", "--apply", probe_result=failed)

    def test_cancel(self):
        with patch("builtins.open", mock_open(read_data="no\n")):
            with self.assertRaises(SystemExit) as error:
                self.invoke("--profile", "server", "--distro", "other", "--confirm")
            self.assertEqual(error.exception.code, 2)


spec = importlib.util.spec_from_file_location("linux", path.with_name("guesthouse-pve-linux.py"))
linux = importlib.util.module_from_spec(spec)
spec.loader.exec_module(linux)


class GuestAgent(unittest.TestCase):
    def test_guest_payload_and_confirmation(self):
        data = linux.payload()
        with tarfile.open(fileobj=io.BytesIO(base64.b64decode(data))) as archive:
            for name in ("guesthouse-pve-guest.sh", "setup/setup-own.sh", "setup/amd/mesa-build.sh"):
                self.assertTrue(archive.getmember(name).isfile())
        options = SimpleNamespace(vmid="301", profile="server", distro="debian", confirm=False, apply=False)
        current = dict(args=linux.ARGS, vga="virtio-gl", agent="enabled=1", digest="a" * 40)
        with (patch.object(linux, "config", return_value=current), patch.object(linux, "check_host"),
              patch.object(linux, "payload", return_value=data), patch.object(linux.os, "geteuid", return_value=0),
              patch.object(linux.subprocess, "check_output") as qga, patch("builtins.print")):
            linux.guest_setup(options)
            qga.assert_not_called()
            options.apply = True
            qga.return_value = b'{"exited":true,"exitcode":0,"out-data":"guesthouse-pve-job-accepted"}'
            linux.guest_setup(options)
            command = qga.call_args.args[0]
            self.assertEqual(command[:6], ["qm", "guest", "exec", "301", "--pass-stdin", "1"])
            self.assertEqual(command[command.index("--") + 1:],
                             ["/bin/bash", "-c", linux.LAUNCH, "guesthouse", "server", "debian"])
            self.assertEqual(qga.call_args.kwargs["input"], data)
            qga.return_value = b'{"pid":105}'
            with self.assertRaisesRegex(RuntimeError, "pending"):
                linux.guest_setup(options)
            for reply in (b'{"exited":1,"exitcode":0,"out-data":"no guesthouse-pve-job-accepted"}',
                          b'{"exited":1,"exitcode":1,"out-data":"guesthouse-pve-job-accepted"}',
                          b'{"exited":1,"exitcode":0,"out-truncated":true,"out-data":"guesthouse-pve-job-accepted"}',
                          b'invalid json'):
                qga.return_value = reply
                with self.subTest(reply=reply), self.assertRaises(RuntimeError):
                    linux.guest_setup(options)

    def test_guest_requires_agent_and_unchanged_config(self):
        opts = SimpleNamespace(vmid="301", profile="desktop", distro="fedora", confirm=False, apply=True)
        current = dict(args=linux.ARGS, vga="virtio-gl", agent="1", digest="a" * 40)
        with (patch.object(linux, "config") as config, patch.object(linux, "check_host"),
              patch.object(linux, "payload", return_value=b"data"), patch.object(linux, "approved", return_value=True),
              patch.object(linux.subprocess, "check_output") as qga, patch("builtins.print")):
            config.return_value = dict(current, agent="enabled=0,fstrim_cloned_disks=1")
            with self.assertRaisesRegex(RuntimeError, "Guest Agent"):
                linux.guest_setup(opts)
            config.side_effect = [current, dict(current, digest="b" * 40)]
            with self.assertRaisesRegex(RuntimeError, "configuration changed"):
                linux.guest_setup(opts)
            qga.assert_not_called()

    def test_staging_and_cleanup(self):
        # Exercise both shell argument lists and stdin. Only the staged script
        # and systemd-run are stand-ins, so no guest checks run on the test host.
        helper = b'echo "$@" >&2\n[ "$4" = debian ]\n'
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w") as archive:
            member = tarfile.TarInfo("guesthouse-pve-guest.sh")
            member.size = len(helper)
            archive.addfile(member, io.BytesIO(helper))
        stubs = """
            mktemp() { command mktemp -d './stage dir.XXXXXXXX'; }
            systemd-run() {
                while [[ $1 == --* ]]; do shift; done
                "$@"
            }
        """
        with tempfile.TemporaryDirectory() as work:
            for distro in ("debian", "fedora"):
                result = subprocess.run(["/bin/bash", "-c", stubs + linux.LAUNCH, "guesthouse", "server", distro],
                                        input=base64.b64encode(buf.getvalue()), cwd=work, capture_output=True)
                expected = f"--profile server --distro {distro} --preflight\n"
                if distro == "debian":
                    self.assertEqual(result.returncode, 0)
                    self.assertEqual(result.stdout, b"guesthouse-pve-job-accepted\n")
                    expected += "--profile server --distro debian --apply\n"
                else:
                    self.assertNotEqual(result.returncode, 0)
                    self.assertEqual(result.stdout, b"")
                self.assertEqual(result.stderr.decode(), expected)
                self.assertFalse(list(Path(work).iterdir()))


if __name__ == "__main__":
    unittest.main()
