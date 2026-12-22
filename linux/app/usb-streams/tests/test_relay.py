# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
"""No physical inputs, network listeners or guest installation."""
from pathlib import Path
import socket
import struct
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import pad
import relay


class Controller(unittest.TestCase):
    def test_hid_controls_and_dpad(self):
        for hat, flags in enumerate((1, 9, 8, 10, 2, 6, 4, 5, 0)):
            frame = pad.XUSB.pack(0, 20, 0x1410 | flags, 71, 194, -5, -32768, 17, 2)
            packet = pad.hid_report(frame)
            self.assertEqual(len(packet), 13)
            self.assertEqual(pad.HID.unpack(packet), (0x481, hat, -5, 32767, 17, -2, 71, 194))

    def test_hid_releases_all_controls_on_stop(self):
        stop = threading.Event()
        stop.set()
        a, b = socket.socketpair()
        c, d = socket.socketpair()
        with a, b, c, d:
            b.settimeout(1)
            d.settimeout(1)
            relay.forward(None, a, c, stop, hid=True)
            self.assertEqual(b.recv(64), bytes([0, 0, 8]) + bytes(10))
            self.assertEqual(d.recv(512), bytes(pad.FULL.size))

    def test_generic_axes_hat_and_extra_controls(self):
        keys = {304, 311, 704, 743}
        axes = {0: (1023, 0, 1023), 1: (0, 0, 1023), 2: (15, 0, 15),
                16: (-1, -1, 1), 17: (1, -1, 1), 63: (-9876, -10000, 0)}
        main, raw = pad.encode(keys, axes, pad.button_map(keys))
        fields = pad.XUSB.unpack(main)
        self.assertEqual(fields[2] & 0x120f, 0x1206)
        self.assertEqual(fields[3:7], (255, 0, 32767, 32767))
        complete = pad.FULL.unpack(raw)
        self.assertEqual(pad.bits(complete[0]), keys)
        self.assertEqual(complete[-1], -9876)
        self.assertEqual((len(main), len(raw)), (20, 352))

    def test_layout_requires_every_control(self):
        layout = {"face": [305, 304, 308, 307], "axes": [0, 1, 3, 4, 2, 5]}
        keys = set(layout["face"])
        self.assertIsNone(pad.compatible(layout, keys, {0, 1}))
        self.assertEqual(pad.compatible(layout, keys, set(range(6))), layout)
        encoded, raw = pad.encode({305}, {}, pad.button_map(keys, layout["face"]), layout)
        self.assertEqual(pad.XUSB.unpack(encoded)[2], 0x1000)
        self.assertEqual(pad.bits(raw[:96]), {305})

    def test_keyboard_mouse_and_digital_triggers(self):
        for keys in ({30, 31}, {272, 273}):
            with self.assertRaises(ValueError):
                pad.button_map(keys)
        main, raw = pad.encode({30, 312, 313}, {}, pad.button_map({304, 312, 313}))
        self.assertEqual(pad.XUSB.unpack(main)[3:5], (255, 255))
        self.assertEqual(pad.bits(raw[:96]), {312, 313})

    def test_neutral_on_exit(self):
        class Source:
            def sample(self):
                flag.set()
                return pad.encode({304}, {}, pad.button_map({304}))
        flag = threading.Event()
        a, b = socket.socketpair()
        x, y = socket.socketpair()
        with a, b, x, y:
            relay.forward(Source(), a, x, flag)
            self.assertEqual(b.recv(40)[20:], bytes([0, 20]) + bytes(18))
            self.assertEqual(y.recv(704)[352:], bytes(352))


class Media(unittest.TestCase):
    def test_selection_and_ambiguity(self):
        with tempfile.TemporaryDirectory() as tmp:
            sysfs = Path(tmp)
            parent = sysfs / "usb"
            for folder, name in [("video4linux", "video2"), ("sound", "card7")]:
                (sysfs / folder).mkdir()
                (parent / name).mkdir(parents=True)
                (parent / name / "index").write_text("0")
                (sysfs / folder / name).symlink_to(parent / name)
            def node(props):
                return {"type": "PipeWire:Interface:Node", "info": {"props": props}}
            cam = node({"media.class": "Video/Source", "factory.name": "api.v4l2.source",
                        "api.v4l2.path": "/dev/video2", "object.serial": 7})
            mic = node({"media.class": "Audio/Source", "factory.name": "api.alsa.pcm.source",
                        "api.alsa.pcm.stream": "capture", "api.alsa.pcm.card": 7, "object.serial": 9})
            for kind, serial in [("camera", "7"), ("mic", "9")]:
                self.assertEqual(relay.source([cam, mic], parent, kind, sysfs)[0], serial)
                with self.assertRaises(ValueError):
                    relay.source([cam, cam, mic, mic], parent, kind, sysfs)
                with self.assertRaises(ValueError):
                    relay.source([cam, mic], sysfs / "other", kind, sysfs)

    def test_camera_and_pcm_framing(self):
        a, b = socket.socketpair()
        jpeg = b"\xff\xd8made up\xff\xd9"
        with a, b:
            relay.send_buffer("camera", jpeg, a)
            self.assertEqual(b.recv(100), struct.pack("<I", len(jpeg)) + jpeg)
            relay.send_buffer("mic", b"\x00\x01", a)
            self.assertEqual(b.recv(2), b"\x00\x01")
            for kind, data in [("mic", b"a"), ("camera", jpeg[:-1]),
                               ("camera", jpeg + bytes(relay.MAX_JPEG) + jpeg)]:
                with self.assertRaises(ValueError):
                    relay.send_buffer(kind, data, a)
            with self.assertRaises(ValueError):
                relay.pipeline("camera", "1 ! another")

    def test_gstreamer_on_demand(self):
        try:
            import gi
            gi.require_version("Gst", "1.0")
        except (ImportError, ValueError):
            self.skipTest("Requires GStreamer")
        def pipeline(kind, *args):
            if kind == "mic":
                return "audiotestsrc is-live=true ! audioconvert ! " + relay.MIC
            return "videotestsrc is-live=true ! video/x-raw,width=1280,height=720 ! jpegenc"
        with patch.object(relay, "pipeline", pipeline):
            for kind in ("camera", "mic"):
                stop = threading.Event()
                a, b = socket.socketpair()
                with a, b:
                    b.settimeout(4)
                    worker = threading.Thread(target=relay.capture, args=(kind, ("1",), a, stop), daemon=True)
                    worker.start()
                    try:
                        b.sendall(b"01")
                        if kind == "camera":
                            count, = struct.unpack("<I", b.recv(4, socket.MSG_WAITALL))
                            frame = b.recv(count, socket.MSG_WAITALL)
                            self.assertTrue(frame.startswith(b"\xff\xd8") and frame.endswith(b"\xff\xd9"))
                        else:
                            self.assertEqual(len(b.recv(96, socket.MSG_WAITALL)), 96)
                        b.sendall(b"0")
                    finally:
                        stop.set()
                        worker.join(2)
                        self.assertFalse(worker.is_alive())

    def test_camera_modes_keep_the_same_source(self):
        for mode in ("direct", "raw", "jpeg"):
            command = relay.pipeline("camera", "123", mode)
            self.assertIn("target-object=123 ", command)
            self.assertIn("node.dont-fallback=(string)true", command)
            self.assertIn("node.dont-move=(string)true", command)
            self.assertNotIn("videorate", command)
            self.assertNotIn("exposure", command)
        self.assertIn("jpegdec", relay.pipeline("camera", "123", "jpeg"))
        self.assertIn("audioresample", relay.pipeline("mic", "123"))
