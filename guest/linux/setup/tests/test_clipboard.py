import contextlib
import importlib.util
import json
import os
import queue
import socket
import subprocess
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
        backend._there_until = float("-inf")
        backend._on_guest_text = None
        return backend

    def test_mutter_is_asked_twice_and_what_became_of_a_text_is_told(self):
        for before, refusals, told, pause in [(0, 0, [True], None), (0, 1, [True], None), (0, 2, [False], 2), (6, 2, [False], 60)]:
            with self.subTest((before, refusals)):
                backend, later, said = self.mutter(), [], []
                backend._lock, backend._held, backend._session, backend._subs = threading.Lock(), None, "session", []
                backend._refusals, backend._is_waiting = before, False
                backend._bus = mock.Mock()
                backend._bus.call_sync.side_effect = [RuntimeError("no")] * refusals + [None, None]
                backend._Gio, backend._GLib = mock.Mock(), mock.Mock()
                backend._GLib.idle_add = lambda *call: later.append(call)
                backend._GLib.timeout_add = lambda _after, *call: later.append(call)
                with mock.patch.object(clip.sys, "stderr"), mock.patch.object(backend, "_open_later") as open_later:
                    backend.set_text("a text", said.append)
                    while later:
                        what, *given = later.pop(0)
                        self.assertFalse(what(*given), "it would run for ever")
                self.assertEqual([call.args for call in open_later.call_args_list], [(pause * 1000,)] if pause else [])
                self.assertEqual(backend._refusals, before + 1 if pause else 0)
                # A later text is the one to offer by now.
                calls = backend._bus.call_sync.call_count
                backend._held = b"a later text"
                backend._apply_selection(b"a text", said.append, True)
                self.assertEqual(backend._bus.call_sync.call_count, calls)
                backend._out.put(None)
                backend._send()
                self.assertEqual(said, told)

    def test_a_host_that_numbers_a_text_hears_of_it_and_a_new_session_says_hello(self):
        ours, host = socket.socketpair()
        anew = []

        def set_text(text, was_set):
            was_set(text != "refused")
            if text == "the last one":
                anew[0](None)
                host.shutdown(socket.SHUT_WR)

        def open_backend(_on_guest_text, _last, on_anew):
            anew.append(on_anew)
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
                clip.serve_once("", "", clip.LastText())
            said = b"".join(iter(lambda: host.recv(4096), b"")).splitlines()
        hello, refused, took, again = map(json.loads, said)
        self.assertEqual((hello["hello"], hello["kinds"]), (1, ["text", "took"]))
        self.assertEqual((refused["refuse"]["id"], took), (7, {"took": 8}))
        self.assertEqual(again, hello)
        backend.close.assert_called_once()

    def test_no_other_way_is_taken_while_gnome_is_locked(self):
        for refusal, opened in [(clip.Locked(), None), (RuntimeError("no such interface"), "the tools")]:
            with (
                self.subTest(refusal),
                mock.patch.object(clip, "MutterBackend", side_effect=refusal),
                mock.patch.object(clip, "WaylandToolsBackend", return_value="the tools"),
                mock.patch.object(clip, "has_wayland", return_value=True),
            ):
                self.assertEqual(clip.open_backend(None, None, None), opened)

    def test_the_tools_are_those_of_the_session_that_runs(self):
        with tempfile.TemporaryDirectory() as tmp, socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as compositor:
            answers = os.path.join(tmp, "wayland-0")
            compositor.bind(answers)
            compositor.listen()
            left_over = os.path.join(tmp, "wayland-7")
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as gone:
                gone.bind(left_over)
            for display, x11, opened in [
                ("", "x11", "wayland"),
                (answers, "x11", "wayland"),
                ("wayland-7", "x11", "x11"),
                ("wayland-8", "x11", "x11"),
                ("wayland-8", RuntimeError("neither xclip nor xsel available"), "wayland"),
            ]:
                with (
                    self.subTest((display, x11)),
                    mock.patch.dict(os.environ, {"XDG_RUNTIME_DIR": tmp, "WAYLAND_DISPLAY": display}),
                    mock.patch.object(clip, "MutterBackend", side_effect=RuntimeError("no GNOME")),
                    mock.patch.object(clip, "WaylandToolsBackend", return_value="wayland"),
                    mock.patch.object(clip, "X11ToolsBackend", side_effect=[x11]),
                ):
                    self.assertEqual(clip.open_backend(None, None, None), opened)

    @staticmethod
    def changes(backend, opts):
        """What the clipboard's new owner has read for it, if it has: the reading's arguments."""
        with mock.patch.object(clip.threading, "Thread") as thread:
            backend._on_owner_changed(None, "mutter", None, None, None, mock.Mock(unpack=lambda: (opts,)))
        return thread.call_args.kwargs["args"] if thread.called else None

    @contextlib.contextmanager
    def on_x11(self):
        """The X11 way, what is there as (text, types), what the host got, and what stands in for running xclip."""
        there, got = [("at the start", "STRING")], []
        with (
            mock.patch.dict(os.environ, {"DISPLAY": ":0"}),
            mock.patch.object(clip.shutil, "which", return_value="xclip"),
            mock.patch.object(clip.threading, "Thread"),
            mock.patch.object(clip.subprocess, "run") as run,
        ):

            def xclip(command, input=None, **_):
                if "-i" in command:
                    there[0] = (input.decode(), "STRING")
                    return mock.Mock(returncode=0)
                said = there[0]["TARGETS" in command]
                return mock.Mock(returncode=int(said is None), stdout=(said or "").encode())

            run.side_effect = xclip
            yield clip.X11ToolsBackend(got.append, clip.LastText(), None), there, got, run

    def test_x11_passes_on_a_text_that_is_copied_again_after_one_of_the_hosts(self):
        with self.on_x11() as (backend, there, got, _):
            backend._look()
            for text, types in [("a", "STRING"), ("a password", clip.SECRET)]:
                there[0] = (text, types)
                backend._look()
            backend.set_text("from the host", mock.Mock())
            backend._look()
            for text, types in [("a password", clip.SECRET), ("a", "STRING")]:
                there[0] = (text, types)
                backend._look()
        self.assertEqual(got, ["a", "a"])

    def test_x11_does_not_pass_on_what_nobody_copied(self):
        with self.on_x11() as (backend, there, got, _):
            for said in [("put back", "STRING " + clip.KEPT), ("its program has ended", None), ("its program has ended", "STRING")]:
                there[0] = said
                backend._look()
            self.assertEqual(got, [])
            there[0] = ("a copy", "STRING")
            backend._look()
        self.assertEqual(got, ["a copy"])

    def test_x11_does_not_take_what_was_there_before_the_hosts_text_for_a_copy(self):
        for when in ["-o", "TARGETS", "-i"]:
            with self.subTest(when), self.on_x11() as (backend, there, got, run):
                there[0] = ("old", "STRING")
                xclip, is_first = run.side_effect, [True]

                def meanwhile(command, **options):
                    said = xclip(command, **options) if when != "-i" else None
                    if when in command and is_first[0]:
                        is_first[0] = False
                        if when == "-i":
                            backend._look()
                        else:
                            backend.set_text("from the host", mock.Mock())
                    return said or xclip(command, **options)

                run.side_effect = meanwhile
                if when == "-i":
                    backend.set_text("from the host", mock.Mock())
                else:
                    backend._look()
                self.assertFalse(is_first[0])
                for _ in range(2):
                    backend._look()
                self.assertEqual((got, there[0][0]), ([], "from the host"))

    def test_x11_offers_the_hosts_text_once_more_if_the_old_one_is_put_back_over_it(self):
        kept = "STRING " + clip.KEPT
        for between, back, later, left in [
            ([], "old", 0, "from the host"),
            ([], "old", clip.ECHO_SECONDS, "old"),
            ([], "copied and gone between two looks", 0, "copied and gone between two looks"),
            ([("a copy", "STRING")], "old", 0, "old"),
        ]:
            with (
                self.subTest((between, back, later)),
                self.on_x11() as (backend, there, got, _),
                mock.patch.object(clip.time, "monotonic", return_value=100.0) as now,
            ):
                there[0] = ("old", "STRING")
                backend._look()
                backend.set_text("from the host", mock.Mock())
                for there[0] in between:
                    backend._look()
                now.return_value += later
                there[0] = (back, kept)
                backend._look()
                self.assertEqual(there[0][0], left)
                there[0] = (back, kept)
                backend._look()
                self.assertEqual(there[0][0], back)
                self.assertEqual(got, ["old"] + [text for text, _ in between])

    def test_x11_knows_what_is_there_when_the_hosts_text_was_refused(self):
        with self.on_x11() as (backend, there, got, run):
            there[0] = ("old", "STRING")
            backend._look()
            xclip = run.side_effect
            run.side_effect = lambda command, **options: mock.Mock(returncode=1) if "-i" in command else xclip(command, **options)
            was_set = mock.Mock()
            backend.set_text("from the host", was_set)
            backend._look()
        was_set.assert_called_once_with(False)
        self.assertEqual(got, ["old"])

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

    def test_mutters_session_is_opened_again_after_the_lock_screen(self):
        calls, signals, later, passed_on, told = [], {}, [], [], queue.SimpleQueue()
        is_locked, refused, owner = True, "Start", "mutter"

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
        glib.MainContext.default.return_value.iteration.return_value = False
        glib.idle_add.side_effect = lambda what, *given: what(*given)
        glib.timeout_add.side_effect = lambda _after, what: later.append(what)
        with mock.patch.dict(sys.modules, {"gi": mock.Mock(), "gi.repository": repository}):
            with self.assertRaises(clip.Locked):
                clip.MutterBackend(passed_on.append, clip.LastText(), None)
            is_locked = False
            calls.clear()
            with self.assertRaises(RuntimeError):
                clip.MutterBackend(passed_on.append, clip.LastText(), lambda _: told.put("anew"))
            self.assertEqual((calls[-1], signals), (("Stop", "/session/1"), {}), "nothing stays of a failed start")
            refused = None
            backend = clip.MutterBackend(passed_on.append, clip.LastText(), lambda _: told.put("anew"))
        self.assertIn(("Closed", "/session/2"), signals)
        signals["Closed", "/session/2"](None, "somebody else", None, None, None, None)
        self.assertEqual(later, [])

        is_locked = True
        signals["Closed", "/session/2"](None, "mutter", None, None, None, None)
        self.assertEqual(signals, {})
        self.assertFalse(later.pop()())
        reopen = later.pop()  # it's tried again until the screen is unlocked
        backend.set_text("copied on the host meanwhile", told.put)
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
        self.assertEqual(told.get(timeout=10), False)

        # The host hears of it if that's what lay there, but not if something else was copied since.
        host, guest, nothing = {"session-is-owner": True}, {"mime-types": (["image/png"],)}, {}
        for what, owners, lost in [
            ("the host's", [(0, host)], True),
            ("GNOME takes over", [(0, host), (5, guest)], True),
            ("the guest's", [(0, host), (3, guest)], False),
            ("the guest's, as GNOME takes over", [(0, host), (3, guest), (5, guest)], False),
            ("emptied", [(0, host), (3, nothing)], False),
            ("the host's again", [(0, guest), (3, host)], True),
        ]:
            with self.subTest(what), mock.patch.object(clip.time, "monotonic") as now:
                session = calls[-1][1]
                for at, opts in owners:
                    now.return_value = 100.0 + at
                    signals["SelectionOwnerChanged", session](
                        None, owner, None, None, None, mock.Mock(unpack=lambda opts=opts: (opts,))
                    )
                now.return_value = 105.005
                signals["Closed", session](None, owner, None, None, None, None)
                self.assertFalse(later.pop()())
                backend._out.put((told.put, "next"))
                self.assertEqual(told.get(timeout=10), "anew" if lost else "next")
                if lost:
                    self.assertEqual(told.get(timeout=10), "next")
        session = calls[-1][1]

        backend.close()
        self.assertEqual((calls[-1], signals), (("Stop", session), {}))
        self.assertFalse(reopen())
        self.assertEqual(calls[-1], ("Stop", session))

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
