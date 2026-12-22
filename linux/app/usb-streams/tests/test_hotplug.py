# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
"""Optional integration test using a local QEMU built with the virtual models."""
import contextlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import pad
import relay


@unittest.skipUnless(os.getenv("USB_TEST_QEMU") and os.getenv("USB_TEST_BIOS"), "No test QEMU configured")
class Hotplug(unittest.TestCase):
    def test_plug_and_unplug_twice(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "qmp"
            args = [os.environ["USB_TEST_QEMU"], "-L", os.environ["USB_TEST_BIOS"],
                    "-nodefaults", "-display", "none", "-nic", "none", "-audio", "none",
                    "-accel", "qtest", "-machine", "pc,pit=off", "-device",
                    "qemu-xhci,id=xhci,p2=7,p3=7",
                    "-device", "usb-kbd,bus=xhci.0", "-device", "usb-tablet,bus=xhci.0",
                    "-device", "usb-mouse,bus=xhci.0", "-qmp", f"unix:{path},server=on,wait=off"]
            with subprocess.Popen(args) as process:
                try:
                    for _ in range(100):
                        if path.exists():
                            break
                        time.sleep(.02)
                    monitor = relay.Monitor(dict(pid=process.pid, socket=str(path), ports=7))
                    monitor.check([])
                    models = monitor.ask("qom-list-types", implements="usb-device", abstract=False)
                    self.assertIn("guesthouse-usb-hid-pad", {m["name"] for m in models})
                    # Leave exactly four free ports. An implicit low/full-speed hub
                    # on the last one cannot carry the extended high-speed reports.
                    for primary in ("hid-pad", "pad") * 2:
                        with contextlib.ExitStack() as stack:
                            streams = {k: stack.enter_context(monitor.plug(k))
                                       for k in ("camera", "mic", primary, "extended")}
                            for kind in ("camera", "mic"):
                                self.assertFalse(relay.demand(streams[kind]))
                            a, b = pad.encode({304, 704}, {0: (123, 0, 255)}, pad.button_map({304, 704}))
                            streams[primary].sendall(pad.hid_report(a) if primary == "hid-pad" else a)
                            streams["extended"].sendall(b)
                            with self.assertRaisesRegex(ValueError, "No free xHCI port"):
                                with monitor.plug("mic"):
                                    self.fail("Unexpected extra input on a full controller")
                        devices = monitor.ask("qom-list", path="/machine/peripheral")
                        self.assertFalse(any(d["name"].startswith("gh-") for d in devices))
                        self.assertFalse(any(d["label"].startswith("gh-") for d in monitor.ask("query-chardev")))
                finally:
                    process.terminate()
                    process.wait(timeout=4)
