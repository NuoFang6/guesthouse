import importlib.util
import json
import os
import socket
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

MODULE_PATH = Path(__file__).resolve().parents[1] / "guest" / "clipboard.py"
SPEC = importlib.util.spec_from_file_location("gh_clipboard", MODULE_PATH)
clip = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(clip)


class ClipboardHelpersTest(unittest.TestCase):
    def test_passes_filters_empty_nul_and_oversized(self):
        self.assertTrue(clip.passes("hello"))
        self.assertTrue(clip.passes("zażółć 日本語"))
        self.assertFalse(clip.passes(""))
        self.assertFalse(clip.passes("a\0b"))
        self.assertFalse(clip.passes("x" * (clip.MOST_TEXT + 1)))

    def test_pick_text_mime_prefers_utf8(self):
        self.assertEqual(clip.pick_text_mime(["image/png", "text/plain", "text/plain;charset=utf-8"]), "text/plain;charset=utf-8")
        self.assertEqual(clip.pick_text_mime(["UTF8_STRING"]), "UTF8_STRING")
        self.assertEqual(clip.pick_text_mime((["text/plain;charset=utf-8", "UTF8_STRING"],)), "text/plain;charset=utf-8")
        self.assertIsNone(clip.pick_text_mime(["image/png"]))

    def test_mutters_session_is_opened_again_after_the_lock_screen(self):
        calls, signals, later, passed_on = [], {}, [], []
        is_locked, refused, owner = False, "Start", "mutter"

        def call(_name, path, _interface, method, *_):
            calls.append((method, path))
            if method == "CreateSession" and is_locked:
                raise RuntimeError("Session creation inhibited")
            if method == refused:
                raise RuntimeError("no")
            sessions = sum(name == "CreateSession" for name, _ in calls)
            return mock.Mock(unpack=lambda: (owner if method == "GetNameOwner" else f"/session/{sessions}",))

        def subscribe(sender, _interface, signal, path, _arg, _flags, told):
            self.assertEqual(sender, owner)
            signals[signal, path] = told
            return signal, path

        repository = mock.Mock()
        glib, bus = repository.GLib, repository.Gio.bus_get_sync.return_value
        bus.call_sync.side_effect = call
        bus.signal_subscribe.side_effect = subscribe
        bus.signal_unsubscribe.side_effect = signals.pop
        glib.idle_add.side_effect = lambda what, *given: what(*given)
        glib.timeout_add.side_effect = lambda _after, what: later.append(what)
        with mock.patch.dict(sys.modules, {"gi": mock.Mock(), "gi.repository": repository}):
            with self.assertRaises(RuntimeError):
                clip.MutterBackend(passed_on.append)
            self.assertEqual((calls[-1], signals), (("Stop", "/session/1"), {}), "nothing stays of a failed start")
            refused = None
            backend = clip.MutterBackend(passed_on.append)
        self.assertIn(("Closed", "/session/2"), signals)
        signals["Closed", "/session/2"](None, "somebody else", None, None, None, None)
        self.assertEqual(later, [])

        is_locked = True
        signals["Closed", "/session/2"](None, "mutter", None, None, None, None)
        self.assertEqual(signals, {})
        reopen = later.pop()
        self.assertTrue(reopen(), "it's tried again until the screen is unlocked")
        backend.set_text("copied on the host meanwhile")
        self.assertNotIn("SetSelection", dict(calls))

        is_locked, owner = False, "another mutter"
        self.assertFalse(reopen())
        self.assertEqual(calls[-1][0], "SetSelection")
        session = calls[-1][1]
        self.assertIn(("EnableClipboard", session), calls)
        self.assertIn(("SelectionOwnerChanged", session), signals)
        self.assertIn(("SelectionTransfer", session), signals)

        # What it took before the screen was locked isn't offered again: somebody may have emptied the clipboard.
        signals["Closed", session](None, owner, None, None, None, None)
        self.assertFalse(later.pop()())
        self.assertEqual(calls[-1][0], "EnableClipboard")
        session = calls[-1][1]

        backend.close()
        self.assertEqual((calls[-1], signals), (("Stop", session), {}))
        self.assertFalse(reopen())
        self.assertEqual(calls[-1], ("Stop", session))

    def test_parse_and_encode_round_trip(self):
        line = clip.encode_text_line("line1\nline2")
        self.assertTrue(line.endswith(b"\n"))
        self.assertEqual(clip.parse_host_line(line), "line1\nline2")
        self.assertIsNone(clip.parse_host_line(b'{"hello":1}\n'))
        self.assertIsNone(clip.parse_host_line(b'not json\n'))

    def test_port_link_round_trip_over_unix_socket(self):
        with tempfile.TemporaryDirectory() as tmp:
            sock_path = os.path.join(tmp, "clipboard.sock")
            srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            srv.bind(sock_path)
            srv.listen(1)

            received_by_host = []

            def host_side():
                conn, _ = srv.accept()
                conn.sendall(clip.encode_text_line("from-host"))
                data = conn.recv(4096)
                received_by_host.append(data)
                conn.close()
                srv.close()

            t = threading.Thread(target=host_side)
            t.start()

            link = clip.open_link("", sock_path)
            lines = iter(link.read_lines())
            first = next(lines)
            self.assertEqual(clip.parse_host_line(first), "from-host")
            link.send_text("from-guest")
            link.close()
            t.join(timeout=3)
            self.assertEqual(clip.parse_host_line(received_by_host[0]), "from-guest")


if __name__ == "__main__":
    unittest.main()
