import importlib.util
import json
import os
import queue
import socket
import subprocess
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

    def test_pick_text_mime_leaves_out_what_a_password_manager_marked(self):
        self.assertIsNone(clip.pick_text_mime(["text/plain", "x-kde-passwordManagerHint"]))
        self.assertIsNone(clip.pick_text_mime((["x-kde-passwordManagerHint", "UTF8_STRING"],)))
        self.assertEqual(clip.pick_text_mime((["x-kde-passwordManagerHint", "UTF8_STRING"],), marked=True), "UTF8_STRING")
        self.assertIsNone(clip.pick_text_mime(["text/plain"], marked=True))

    def test_wayland_report_marks_what_is_not_to_be_passed_on(self):
        with tempfile.TemporaryDirectory() as tmp:
            paste = Path(tmp) / "wl-paste"
            paste.write_text('#!/bin/sh\nprintf "%s\\n" $TYPES\n')
            paste.chmod(0o755)
            path = f"{tmp}{os.pathsep}{os.environ['PATH']}"
            for types, start in [
                ("text/plain", b"dGV4dA=="),
                ("text/plain x-kde-passwordManagerHint", b"!"),
                ("text/plain application/x-kde-onlyReplaceEmpty", b"-"),
                ("application/x-kde-onlyReplaceEmpty x-kde-passwordManagerHint", b"!"),
                ("", b"-"),
            ]:
                env = {**os.environ, "PATH": path, "TYPES": types}
                said = subprocess.run(["sh", "-c", clip.WL_REPORT], input=b"text", stdout=subprocess.PIPE, env=env, check=True)
                self.assertTrue(said.stdout.startswith(start), (types, said.stdout))

    def test_a_text_that_is_copied_again_later_is_new_and_its_echo_is_not(self):
        last = clip.LastText()
        with mock.patch.object(clip.time, "monotonic") as now:
            now.return_value = 100.0
            last.set("from the host")
            now.return_value += clip.ECHO_SECONDS / 2
            self.assertFalse(last.is_new("from the host"))
            self.assertTrue(last.is_new("another"))
            self.assertFalse(last.is_new("another"))
            now.return_value += clip.ECHO_SECONDS
            self.assertTrue(last.is_new("another"))

    def test_a_marked_text_that_the_desktop_keeps_without_the_mark_is_not_passed_on(self):
        last = clip.LastText()
        with mock.patch.object(clip.time, "monotonic") as now:
            now.return_value = 100.0
            last.hide_next()
            last.hide("a password")
            now.return_value += 60 * clip.ECHO_SECONDS
            self.assertFalse(last.is_new("a password"))
            self.assertFalse(last.is_new("a password"))
            self.assertTrue(last.is_new("no password"))
            self.assertTrue(last.is_new("a password"))
            # Its program ended before it could be read.
            last.hide_next()
            self.assertFalse(last.is_new("another password"))
            self.assertFalse(last.is_new("another password"))
            self.assertTrue(last.is_new("no password"))
            last.hide("one")
            last.hide("two")
            last.set("from the host")
            self.assertFalse(last.is_new("one"))
            self.assertFalse(last.is_new("two"))

    def test_mutters_texts_are_judged_by_what_was_copied_last(self):
        def text(what):
            return what, {"mime-types": (["text/plain"],)}

        def secret(what):
            return what, {"mime-types": (["x-kde-passwordManagerHint", "text/plain"],)}

        # A number is when the reading of that copy ends.
        for what, steps, passed in [
            ("one after the other", [text("a"), 0, secret("P"), 1, text("P"), 2, text("b"), 3], ["a", "b"]),
            ("two passwords", [secret("P"), secret("Q"), 1, 0, text("Q"), 2], []),
            ("the first of them again", [secret("P"), secret("Q"), 1, 0, text("P"), 2], []),
            ("the kept one is read after a later copy", [secret("P"), 0, text("P"), text("b"), 2, 1], ["b"]),
            ("a reading brings what was copied after its own", [text("P"), secret("P"), 0, 1], []),
            ("a password is gone before it's read", [secret("P"), text("P"), 1, text("b"), 2], ["b"]),
            ("it's read as nothing is there any more", [secret("P"), (None, {}), 0, text("b"), 2], ["b"]),
            ("this PC's text is there by then", [text("a"), (None, {"session-is-owner": True}), 0], []),
        ]:
            with self.subTest(what):
                backend, copies, passed_on = self.mutter(), [], []
                for step in steps:
                    if isinstance(step, int):
                        copied, reading = copies[step]
                        backend._was_read(copied, *reading[1:])
                    else:
                        copies.append((step[0], self.changes(backend, step[1])))
                while not backend._out.empty():
                    passed_on.append(backend._out.get()[1])
                self.assertEqual(passed_on, passed)

    def test_mutter_does_not_pass_on_what_was_there_before(self):
        backend = self.mutter()
        backend._is_starting = True
        self.assertIsNone(self.changes(backend, {"mime-types": (["text/plain"],)}))
        self.assertIsNotNone(self.changes(backend, {"mime-types": (["text/plain", "x-kde-passwordManagerHint"],)}))

    @staticmethod
    def mutter():
        backend = clip.MutterBackend.__new__(clip.MutterBackend)
        backend._owner, backend._last, backend._out = "mutter", clip.LastText(), queue.SimpleQueue()
        backend._changes, backend._last_marked, backend._is_starting = 0, 0, False
        backend._on_guest_text = None
        return backend

    def test_mutter_is_asked_twice_and_what_became_of_a_text_is_told(self):
        for refusals, told in [(0, [True]), (1, [True]), (2, [False, "over"])]:
            with self.subTest(refusals):
                backend, later, said = self.mutter(), [], []
                backend._lock, backend._held, backend._session = threading.Lock(), None, "session"
                backend._on_over = lambda is_refusal: said.append("over" if is_refusal else "closed")
                backend._bus = mock.Mock()
                backend._bus.call_sync.side_effect = [RuntimeError("no")] * refusals + [None]
                backend._Gio, backend._GLib = mock.Mock(), mock.Mock()
                backend._GLib.idle_add = lambda *call: later.append(call)
                backend._GLib.timeout_add = lambda _after, *call: later.append(call)
                with mock.patch.object(clip.sys, "stderr"):
                    backend.set_text("a text", said.append)
                    while later:
                        what, *given = later.pop(0)
                        self.assertFalse(what(*given), "it would run for ever")
                backend._out.put(None)
                backend._send()
                self.assertEqual(said, told)
                # A later text is the one to offer by now.
                calls = backend._bus.call_sync.call_count
                backend._held = b"a later text"
                backend._apply_selection(b"a text", said.append, True)
                self.assertEqual(backend._bus.call_sync.call_count, calls)
                backend._on_closed(None, "somebody else", None, None, None, None)
                self.assertEqual(said, told)
                backend._on_closed(None, "mutter", None, None, None, None)
                self.assertEqual(said, [*told, "closed"])

    def test_a_host_that_numbers_a_text_hears_of_it_and_the_link_ends_with_the_desktops_session(self):
        ours, host = socket.socketpair()
        pauses, over = clip.Pauses(), []

        def set_text(text, was_set):
            was_set(text != "refused")
            if text == "the last one":
                over[0](True)

        def open_backend(_on_guest_text, _last, on_over):
            over.append(on_over)
            return backend

        with host:
            host.settimeout(10)
            backend = mock.Mock(set_text=set_text)
            lines = [b'{"text":"by an older host"}', b'{"text":"refused","id":7}', b'{"text":"the last one","id":8}']
            host.sendall(b"\n".join([b'{"hello":1}', *lines, b""]))
            link = clip.PortLink(ours.fileno(), sock=ours)
            with (
                mock.patch.object(clip, "open_link", return_value=link),
                mock.patch.object(clip, "open_backend", open_backend),
                self.assertRaises(clip.Gone),
            ):
                clip.serve_once("", "", clip.LastText(), pauses)
            said = b"".join(iter(lambda: host.recv(4096), b"")).splitlines()
        hello, refused, took = map(json.loads, said)
        self.assertEqual((hello["hello"], hello["kinds"]), (1, ["text", "took"]))
        self.assertEqual((refused["refuse"]["id"], took), (7, {"took": 8}))
        backend.close.assert_called_once()

    def test_the_next_link_waits_longer_each_time_in_a_row_that_a_text_was_refused(self):
        pauses, waited = clip.Pauses(), []
        for _ in range(7):
            pauses.refused()
            waited.append(pauses.next())
        self.assertEqual(waited, [2, 4, 8, 16, 32, 60, 60])
        self.assertEqual(pauses.next(), 2, "this one ended by itself")
        pauses.took()
        for seconds in [2, 4]:
            pauses.refused()
            self.assertEqual(pauses.next(), seconds)
        self.assertEqual(pauses.next(), 2)
        pauses.refused()
        self.assertEqual(pauses.next(), 8)

    @staticmethod
    def changes(backend, opts):
        """What the clipboard's new owner has read for it, if it has: the reading's arguments."""
        with mock.patch.object(clip.threading, "Thread") as thread:
            backend._on_owner_changed(None, "mutter", None, None, None, mock.Mock(unpack=lambda: (opts,)))
        return thread.call_args.kwargs["args"] if thread.called else None

    def test_x11_passes_on_a_text_that_is_copied_again_after_one_of_the_hosts(self):
        there, got = ["at the start"], []
        with (
            mock.patch.dict(os.environ, {"DISPLAY": ":0"}),
            mock.patch.object(clip.shutil, "which", return_value="xclip"),
            mock.patch.object(clip.threading, "Thread"),
            mock.patch.object(clip.subprocess, "run"),
            mock.patch.object(clip.X11ToolsBackend, "_read_now", lambda _: there[0]),
            mock.patch.object(clip.X11ToolsBackend, "_is_secret", lambda _: there[0] == "a password"),
        ):
            backend = clip.X11ToolsBackend(got.append, clip.LastText(), None)

            def looks():
                backend._stop = mock.Mock(wait=mock.Mock(side_effect=[False, True]))
                backend._poll_loop()

            looks()
            for text in ["a", "a password"]:
                there[0] = text
                looks()
            backend.set_text("from the host", mock.Mock())
            there[0] = "from the host"
            looks()
            for text in ["a password", "a"]:
                there[0] = text
                looks()
        self.assertEqual(got, ["a", "a"])

    def test_port_link_ends_once_the_port_is_not_this_users(self):
        with tempfile.TemporaryDirectory() as tmp:
            # Stands for the port's name: what matters is whether it may be opened.
            port = Path(tmp) / "port"
            port.touch()
            ours, host = socket.socketpair()
            with host:
                link = clip.PortLink(ours.fileno(), sock=ours, path=str(port))
                lines = link.read_lines()
                host.sendall(clip.encode_text_line("first"))
                self.assertEqual(clip.parse_host_line(next(lines)), ("first", None))
                host.sendall(clip.encode_text_line("for the next user"))
                port.unlink()
                with self.assertRaises(clip.Gone):
                    next(lines)
                with self.assertRaises(clip.Gone):
                    link.send_text("from the last user")
                link.close()

    def test_parse_and_encode_round_trip(self):
        line = clip.encode_text_line("line1\nline2")
        self.assertTrue(line.endswith(b"\n"))
        self.assertEqual(clip.parse_host_line(line), ("line1\nline2", None))
        for number, known in [("7", 7), ("-1", None), ("true", None), ('"7"', None), ("7.5", None)]:
            line = b'{"text":"a","id":%s}' % number.encode()
            self.assertEqual(clip.parse_host_line(line), ("a", known))
        for line in [b'{"hello":1}\n', b'not json\n', b'[1]\n', b'{"text":7,"id":1}\n']:
            self.assertEqual(clip.parse_host_line(line), (None, None))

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
            self.assertEqual(clip.parse_host_line(first)[0], "from-host")
            link.send_text("from-guest")
            link.close()
            t.join(timeout=3)
            self.assertEqual(clip.parse_host_line(received_by_host[0])[0], "from-guest")


if __name__ == "__main__":
    unittest.main()
