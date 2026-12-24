#!/usr/bin/python3
# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
"""Guesthouse: bidirectional desktop clipboard bridge for Linux guests.

Speaks the shared JSON-line protocol ({"hello":1}, {"text":"..."}) over
/dev/virtio-ports/com.ruxn.guesthouse.clipboard. A host that numbers a text ({"text":"...","id":I}) hears when
it's on the clipboard ({"took":I}), or that it can't be ({"refuse":{"id":I,"why":"..."}}).

Desktop backends, tried in order:
  1. GNOME / Mutter Wayland via org.gnome.Mutter.RemoteDesktop.Session
     (EnableClipboard, SetSelection/SelectionTransfer/SelectionWrite,
     SelectionOwnerChanged/SelectionRead) -- works without window focus.
  2. Wayland data-control (wl-copy / wl-paste --watch) with Plasma Klipper D-Bus
     watch fallback.
  3. X11 (xclip / xsel). Before 2. if no Wayland compositor answers.
"""

import argparse
import base64
import functools
import hashlib
import json
import os
import queue
import select
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time

PORT = "/dev/virtio-ports/com.ruxn.guesthouse.clipboard"
MOST_TEXT = 1 << 20
MOST_LINE = 6 * MOST_TEXT + 64
# How long after a text a desktop may still tell of it again without anybody having copied it again.
ECHO_SECONDS = 2.0
# How long after GNOME has refused a text it's asked once more.
AGAIN_MILLISECONDS = 300
REOPEN_MILLISECONDS = 1000
MOST_REOPEN_MILLISECONDS = 60_000
# GNOME takes the clipboard over itself just before it ends the session, a few milliseconds as measured.
TAKEOVER_SECONDS = 0.1
HELLO = b'{"hello":1,"kinds":["text","took"]}\n'
TEXT_MIMES = (
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "STRING",
    "TEXT",
)
RD = "org.gnome.Mutter.RemoteDesktop"
RD_PATH = "/org/gnome/Mutter/RemoteDesktop"
RD_SESSION = RD + ".Session"
KEPT = "application/x-kde-onlyReplaceEmpty"
# Password managers put this beside a password, for clipboard histories to leave it out.
SECRET = "x-kde-passwordManagerHint"
WL_REPORT = f"""types=$(wl-paste --list-types 2>/dev/null)
case $types in *{SECRET}*) printf '!' ;; '' | *{KEPT}*) printf -- - ;; esac
base64 -w0; echo"""
KLIPPER = """command -v qdbus6 >/dev/null && command -v dbus-monitor >/dev/null || exit 1
report() {
    text=$(qdbus6 org.kde.klipper /klipper getClipboardContents; echo x) || exit 1
    text=${text%x}; text=${text%?}
    [ -n "$text" ] || printf -- -
    printf %s "$text" | base64 -w0; echo
}
report
dbus-monitor --session "type='signal',path='/klipper',member='clipboardHistoryUpdated'" |
while read -r line; do case $line in signal*) report ;; esac; done"""


class Gone(Exception):
    """Host end closed or port disconnected."""


def passes(text):
    try:
        return isinstance(text, str) and 0 < len(text.encode("utf-8")) <= MOST_TEXT and "\0" not in text
    except UnicodeEncodeError:
        return False


def pick_text_mime(mimes, marked=False):
    """The best type to read the text as, if a password manager marked it or not as asked for."""
    # Mutter's SelectionOwnerChanged sends mime-types as GVariant '(as)' -> unpacked as ([...],).
    if isinstance(mimes, tuple) and len(mimes) == 1 and isinstance(mimes[0], (list, tuple)):
        mimes = mimes[0]
    if any(SECRET in mime for mime in mimes) != marked:
        return None
    for wanted in TEXT_MIMES:
        if wanted in mimes:
            return wanted
    return None


def parse_host_line(raw):
    """The text, if the line has one, and its number, if the host wants to hear of it."""
    try:
        msg = json.loads(raw)
    except (ValueError, UnicodeDecodeError):
        return None, None
    if not isinstance(msg, dict) or not passes(msg.get("text")):
        return None, None
    number = msg.get("id")
    return msg["text"], number if type(number) is int and number >= 0 else None


def encode_answer(number, is_there):
    said = {"took": number} if is_there else {"refuse": {"id": number, "why": "the desktop didn't take it"}}
    return (json.dumps(said, separators=(",", ":")) + "\n").encode("utf-8")


def encode_text_line(text):
    return (json.dumps({"text": text}, ensure_ascii=False, separators=(",", ":")) + "\n").encode("utf-8")


def write_all_fd(fd, data):
    until = time.monotonic() + 10.0
    view = memoryview(data)
    while view:
        try:
            n = os.write(fd, view)
            if n <= 0:
                raise Gone
            view = view[n:]
        except BlockingIOError:
            p = select.poll()
            p.register(fd, select.POLLOUT)
            events = p.poll(1000)
            if any(ev & (select.POLLHUP | select.POLLERR) for _, ev in events) or time.monotonic() > until:
                raise Gone from None


class PortLink:
    """Thread-safe JSON-line link over a virtio-serial fd or Unix socket."""

    def __init__(self, fd, sock=None, path=None):
        self.fd = fd
        self._sock = sock
        self._path = path
        self._write_lock = threading.Lock()
        self._buf = bytearray()
        self.closed = False

    def check(self):
        """Raises Gone once this user may not open the port any more, as after a switch to another one."""
        if self._path is not None and not os.access(self._path, os.R_OK | os.W_OK):
            raise Gone

    def send_raw(self, data):
        with self._write_lock:
            if self.closed:
                return
            self.check()
            write_all_fd(self.fd, data)

    def send_text(self, text):
        if passes(text):
            self.send_raw(encode_text_line(text))

    def read_lines(self):
        while not self.closed:
            r, _, _ = select.select([self.fd], [], [], 1.0)
            self.check()
            if not r:
                continue
            try:
                chunk = os.read(self.fd, 65536)
            except BlockingIOError:
                continue
            except OSError as exc:
                raise Gone from exc
            if not chunk:
                raise Gone
            self._buf += chunk
            while True:
                nl = self._buf.find(b"\n")
                if nl < 0:
                    break
                line = bytes(self._buf[:nl])
                del self._buf[: nl + 1]
                yield line
            if len(self._buf) > MOST_LINE:
                raise Gone

    def close(self):
        if self.closed:
            return
        self.closed = True
        if self._sock is not None:
            try:
                self._sock.close()
            except OSError:
                pass
        else:
            try:
                os.close(self.fd)
            except OSError:
                pass


class LastText:
    """The text that last went either way, so that the desktop's echo of it isn't taken for a new copy.

    And those that a password manager marked. A desktop may keep a text once its program has ended, and then
    offers it without the mark (GNOME does). They aren't passed on until something else has been copied. There is
    one of these for as long as the helper runs, whoever is at the port's other end."""

    def __init__(self):
        self._lock = threading.Lock()
        self._text = None
        self._at = 0.0
        self._secrets = set()
        self._hides_next = False

    def set(self, text):
        with self._lock:
            self._text = text
            self._at = time.monotonic()

    def hide_next(self):
        """A marked text is there and is yet to be read. If that fails, the next text is taken for it."""
        with self._lock:
            self._hides_next = True

    def hide(self, text, is_last=True):
        """This text is a marked one. If it isn't the last of them, another is yet to be read."""
        with self._lock:
            self._secrets.add(self._digest(text))
            if is_last:
                self._hides_next = False

    @staticmethod
    def _digest(text):
        return hashlib.sha256(text.encode("utf-8")).digest()

    def is_new(self, text):
        """Whether text was copied, and isn't an echo. If so, it's the last one from here on."""
        now = time.monotonic()
        digest = self._digest(text)
        with self._lock:
            if self._hides_next:
                self._secrets.add(digest)
                self._hides_next = False
            if digest in self._secrets:
                return False
            self._secrets.clear()
            if text == self._text and now - self._at < ECHO_SECONDS:
                return False
            self._text = text
            self._at = now
            return True


class Locked(Exception):
    """GNOME allows no session now, but will."""


class MutterBackend:
    """GNOME / Mutter Wayland backend using org.gnome.Mutter.RemoteDesktop.Session."""

    def __init__(self, on_guest_text, last, on_anew):
        """on_anew is told when there is a new session, and the host's text went with the last one."""
        import gi

        gi.require_version("Gio", "2.0")
        from gi.repository import Gio, GLib

        self._Gio = Gio
        self._GLib = GLib
        self._on_guest_text = on_guest_text
        self._on_anew = on_anew
        self._bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        self._owner = None
        self._session = None
        self._subs = []
        self._lock = threading.Lock()
        self._held = None
        self._last = last
        # How often the clipboard's owner has changed, and which of them last brought a marked text.
        self._changes = self._last_marked = 0
        self._is_starting = True
        # Whether the host copied something while there was no session.
        self._is_waiting = False
        # Until when the host's text was what lay on the clipboard, and whether a session's end took it away.
        self._there_until = float("-inf")
        self._is_lost = False
        # How many sessions in a row ended as they refused a text.
        self._refusals = 0
        self._is_over = False
        self._out = queue.SimpleQueue()
        try:
            self._open_session()
        except Exception:
            self._end_session()
            raise
        threading.Thread(target=self._send, daemon=True).start()
        self._loop = GLib.MainLoop()
        self._thread = threading.Thread(target=self._loop.run, daemon=True)
        self._thread.start()

    def _open_session(self):
        GLib = self._GLib
        Gio = self._Gio
        owner = self._bus.call_sync(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetNameOwner",
            GLib.Variant("(s)", (RD,)),
            None,
            Gio.DBusCallFlags.NONE,
            5000,
            None,
        )
        self._owner = owner.unpack()[0]
        try:
            res = self._bus.call_sync(RD, RD_PATH, RD, "CreateSession", None, None, Gio.DBusCallFlags.NONE, 5000, None)
        except Exception as exc:
            if "inhibited" in str(exc):
                raise Locked from exc
            raise
        self._session = res.unpack()[0]
        self._subs = [
            self._bus.signal_subscribe(
                self._owner, RD_SESSION, "SelectionTransfer", self._session, None, 0, self._on_transfer
            ),
            self._bus.signal_subscribe(
                self._owner, RD_SESSION, "SelectionOwnerChanged", self._session, None, 0, self._on_owner_changed
            ),
            self._bus.signal_subscribe(self._owner, RD_SESSION, "Closed", self._session, None, 0, self._on_closed),
        ]
        self._is_starting = True
        self._bus.call_sync(RD, self._session, RD_SESSION, "Start", None, None, Gio.DBusCallFlags.NONE, 5000, None)
        self._bus.call_sync(
            RD,
            self._session,
            RD_SESSION,
            "EnableClipboard",
            GLib.Variant("(a{sv})", ({},)),
            None,
            Gio.DBusCallFlags.NONE,
            5000,
            None,
        )
        # Mutter tells what is there already, which nobody copied just now.
        while GLib.MainContext.default().iteration(False):
            pass
        self._is_starting = False

    def _on_closed(self, _conn, sender, *_):
        """GNOME ends the session when the screen is locked, and allows none until it's unlocked."""
        if sender == self._owner:
            if time.monotonic() - self._there_until < TAKEOVER_SECONDS:
                self._is_lost = True
            self._there_until = float("-inf")
            self._open_later(REOPEN_MILLISECONDS)

    def _open_later(self, milliseconds):
        self._end_session()
        self._GLib.timeout_add(milliseconds, self._reopen)

    def _reopen(self):
        if self._is_over:
            return False
        try:
            self._open_session()
        except Exception:
            self._open_later(REOPEN_MILLISECONDS)
            return False
        if self._is_over:
            self._end_session()
        # It may have ended again by now.
        if self._session is None:
            return False
        if self._is_lost:
            self._is_lost = False
            self._out.put((self._on_anew, None))
        if self._is_waiting:
            self._is_waiting = False
            self._apply_selection(self._held, lambda _: None, False)
        return False

    def _end_session(self):
        for sub in self._subs:
            try:
                self._bus.signal_unsubscribe(sub)
            except Exception:
                pass
        self._subs = []
        if self._session is None:
            return
        try:
            self._bus.call_sync(RD, self._session, RD_SESSION, "Stop", None, None, self._Gio.DBusCallFlags.NONE, 2000, None)
        except Exception:
            pass
        self._session = None

    def set_text(self, text, was_set):
        data = text.encode("utf-8")
        with self._lock:
            self._held = data
        self._last.set(text)
        self._GLib.idle_add(self._apply_selection, data, was_set, False)

    def _apply_selection(self, data, was_set, is_again):
        """Offers the text to the desktop, and tells was_set whether it's there. A later one has its own turn."""
        with self._lock:
            if self._held is not data:
                return False
        if self._session is None:
            self._is_waiting = True
            self._out.put((was_set, False))
            return False
        GLib = self._GLib
        Gio = self._Gio
        opts = {"mime-types": GLib.Variant("as", list(TEXT_MIMES))}
        try:
            self._bus.call_sync(
                RD,
                self._session,
                RD_SESSION,
                "SetSelection",
                GLib.Variant("(a{sv})", (opts,)),
                None,
                Gio.DBusCallFlags.NONE,
                5000,
                None,
            )
        except Exception as exc:
            print(f"guesthouse-clipboard: SetSelection failed: {exc}", file=sys.stderr, flush=True)
            if is_again:
                self._out.put((was_set, False))
                # Another session may do better.
                self._refusals += 1
                self._open_later(min(REOPEN_MILLISECONDS << min(self._refusals, 6), MOST_REOPEN_MILLISECONDS))
            else:
                GLib.timeout_add(AGAIN_MILLISECONDS, self._apply_selection, data, was_set, True)
        else:
            self._refusals = 0
            self._out.put((was_set, True))
        return False

    def _on_transfer(self, _conn, sender, _path, _iface, _sig, params):
        if sender != self._owner:
            return
        _mime, serial = params.unpack()
        threading.Thread(target=self._write_transfer, args=(serial,), daemon=True).start()

    def _write_transfer(self, serial):
        GLib = self._GLib
        Gio = self._Gio
        with self._lock:
            data = self._held
        ok = False
        if data is not None:
            try:
                res, fd_list = self._bus.call_with_unix_fd_list_sync(
                    RD,
                    self._session,
                    RD_SESSION,
                    "SelectionWrite",
                    GLib.Variant("(u)", (serial,)),
                    GLib.VariantType("(h)"),
                    Gio.DBusCallFlags.NONE,
                    5000,
                    None,
                    None,
                )
                idx = res.unpack()[0]
                fd = fd_list.get(idx)
                try:
                    write_all_fd(fd, data)
                    ok = True
                except Gone:
                    ok = False
                finally:
                    os.close(fd)
            except Exception:
                ok = False
        try:
            self._bus.call(
                RD,
                self._session,
                RD_SESSION,
                "SelectionWriteDone",
                GLib.Variant("(ub)", (serial, ok)),
                None,
                Gio.DBusCallFlags.NONE,
                -1,
                None,
                None,
            )
        except Exception:
            pass

    def _on_owner_changed(self, _conn, sender, _path, _iface, _sig, params):
        if sender != self._owner:
            return
        self._changes += 1
        opts = params.unpack()[0]
        if opts.get("session-is-owner", False):
            self._there_until = float("inf")
            return
        self._there_until = min(self._there_until, time.monotonic())
        mimes = opts.get("mime-types", [])
        mime, marked = pick_text_mime(mimes), False
        if mime is None:
            mime, marked = pick_text_mime(mimes, marked=True), True
            if mime is None:
                return
            self._last_marked = self._changes
            self._last.hide_next()
        elif self._is_starting:
            return
        threading.Thread(target=self._read_selection, args=(mime, self._changes, marked), daemon=True).start()

    def _was_read(self, text, change, marked):
        """Runs where the signals arrive, after those that Mutter sent before the text. So if the clipboard has
        another owner by now, that is known, and the text may be the other's."""
        if marked:
            self._last.hide(text, is_last=change == self._last_marked)
        elif change == self._changes and self._last.is_new(text):
            self._out.put((self._on_guest_text, text))
        return False

    def _send(self):
        for tell, what in iter(self._out.get, None):
            tell(what)

    def _read_selection(self, mime, change, marked):
        GLib = self._GLib
        Gio = self._Gio
        try:
            res, fd_list = self._bus.call_with_unix_fd_list_sync(
                RD,
                self._session,
                RD_SESSION,
                "SelectionRead",
                GLib.Variant("(s)", (mime,)),
                GLib.VariantType("(h)"),
                Gio.DBusCallFlags.NONE,
                5000,
                None,
                None,
            )
            idx = res.unpack()[0]
            fd = fd_list.get(idx)
            chunks = []
            total = 0
            try:
                until = time.monotonic() + 5.0
                while total <= MOST_TEXT:
                    rem = until - time.monotonic()
                    if rem <= 0:
                        return
                    r, _, _ = select.select([fd], [], [], rem)
                    if not r:
                        return
                    try:
                        chunk = os.read(fd, 65536)
                    except BlockingIOError:
                        continue
                    if not chunk:
                        break
                    chunks.append(chunk)
                    total += len(chunk)
            finally:
                os.close(fd)
            if total > MOST_TEXT:
                return
            text = b"".join(chunks).decode("utf-8")
        except Exception:
            return
        if passes(text):
            GLib.idle_add(self._was_read, text, change, marked)

    def close(self):
        self._is_over = True
        # From here it could come before the loop runs, and be lost.
        self._GLib.idle_add(self._loop.quit)
        self._thread.join(timeout=10)
        self._end_session()
        self._out.put(None)


class WaylandToolsBackend:
    """Fallback for wlroots / KDE Plasma using wl-copy + wl-paste --watch or Klipper D-Bus."""

    def __init__(self, on_guest_text, last, _on_anew):
        if not shutil.which("wl-copy"):
            raise RuntimeError("wl-copy not available")
        self._on_guest_text = on_guest_text
        self._last = last
        self._stop = threading.Event()
        self._watcher = self._start_watcher()
        if self._watcher is not None:
            threading.Thread(target=self._watch_loop, daemon=True).start()

    def _start_watcher(self):
        for cmd in (["wl-paste", "--type", "text", "--watch", "sh", "-c", WL_REPORT], ["sh", "-c", KLIPPER]):
            try:
                proc = subprocess.Popen(
                    cmd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, start_new_session=True
                )
            except OSError:
                continue
            until = time.monotonic() + 2.0
            while time.monotonic() < until and select.select([proc.stdout], [], [], 0.3)[0]:
                if not os.read(proc.stdout.fileno(), 65536):
                    proc.wait()
                    proc = None
                    break
            if proc is not None and proc.poll() is None:
                return proc
        return None

    def set_text(self, text, was_set):
        self._last.set(text)
        try:
            ran = subprocess.run(
                ["wl-copy", "--type", TEXT_MIMES[0]],
                input=text.encode("utf-8"),
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=10,
                check=False,
            )
            was_set(ran.returncode == 0)
        except (OSError, subprocess.TimeoutExpired):
            was_set(False)

    def _watch_loop(self):
        buf = bytearray()
        fd = self._watcher.stdout.fileno()
        while not self._stop.is_set():
            r, _, _ = select.select([fd], [], [], 0.5)
            if not r:
                continue
            chunk = os.read(fd, 65536)
            if not chunk:
                break
            buf += chunk
            while True:
                nl = buf.find(b"\n")
                if nl < 0:
                    break
                line = bytes(buf[:nl])
                del buf[: nl + 1]
                if not line or line[:1] == b"-":
                    continue
                marked = line[:1] == b"!"
                try:
                    text = base64.b64decode(line[marked:], validate=True).decode("utf-8")
                except ValueError:
                    continue
                if not passes(text):
                    continue
                if marked:
                    self._last.hide(text)
                elif self._last.is_new(text):
                    self._on_guest_text(text)

    def close(self):
        self._stop.set()
        if self._watcher is not None:
            try:
                os.killpg(self._watcher.pid, signal.SIGTERM)
            except OSError:
                pass
            try:
                self._watcher.wait(timeout=2)
            except subprocess.TimeoutExpired:
                pass


class X11ToolsBackend:
    """Fallback for X11 sessions using xclip or xsel."""

    def __init__(self, on_guest_text, last, _on_anew):
        if not os.environ.get("DISPLAY"):
            raise RuntimeError("no DISPLAY")
        self._types_cmd = None
        if shutil.which("xclip"):
            self._types_cmd = ["xclip", "-selection", "clipboard", "-t", "TARGETS", "-o"]
            self._read_cmd = ["xclip", "-selection", "clipboard", "-o"]
            self._write_cmd = ["xclip", "-selection", "clipboard", "-i"]
        elif shutil.which("xsel"):
            self._read_cmd = ["xsel", "--clipboard", "--output"]
            self._write_cmd = ["xsel", "--clipboard", "--input"]
        else:
            raise RuntimeError("neither xclip nor xsel available")
        self._on_guest_text = on_guest_text
        self._last = last
        self._lock = threading.Lock()
        self._writing = threading.Lock()
        # Odd while a text of the host's is being put there. What was read before or meanwhile is an old one.
        self._changes = 0
        # The host's text, what was there before it, and until when it's offered again if that comes back.
        self._again = None
        self._last_text = self._read_now()
        self._stop = threading.Event()
        threading.Thread(target=self._poll_loop, daemon=True).start()

    def _read_now(self):
        try:
            r = subprocess.run(self._read_cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=2, check=False)
            if r.returncode != 0:
                return None
            text = r.stdout.decode("utf-8")
            return text if passes(text) else None
        except (OSError, subprocess.TimeoutExpired, UnicodeDecodeError):
            return None

    def _types(self):
        """The types of what is there, or None if they can't be told."""
        if self._types_cmd is None:
            return ""
        try:
            r = subprocess.run(self._types_cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=2, check=False)
        except (OSError, subprocess.TimeoutExpired):
            return None
        return r.stdout.decode("utf-8", "replace") if r.returncode == 0 else None

    def set_text(self, text, was_set):
        with self._writing:
            is_there = self._write(text, (text, self._last_text, time.monotonic() + ECHO_SECONDS))
        was_set(is_there)

    def _write(self, text, again):
        with self._lock:
            before, self._last_text = self._last_text, text
            self._changes += 1
            self._last.set(text)
        try:
            ran = subprocess.run(
                self._write_cmd,
                input=text.encode("utf-8"),
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=3,
                check=False,
            )
            is_there = ran.returncode == 0
        except (OSError, subprocess.TimeoutExpired):
            is_there = False
        with self._lock:
            self._changes += 1
            self._again = again if is_there else None
            if not is_there:
                self._last_text = before
        return is_there

    def _poll_loop(self):
        while not self._stop.wait(0.5):
            self._look()

    def _look(self):
        with self._lock:
            changes = self._changes
        text = None if changes % 2 else self._read_now()
        if text is None or text == self._last_text:
            return
        types = self._types()
        again, is_copy = None, False
        with self._lock:
            if self._changes != changes:
                return
            self._last_text = text
            if types is None or SECRET in types:
                self._last.hide(text)
            elif KEPT in types:
                # Klipper put it back, as the program that had copied has ended. Nobody copied it.
                again = self._again
            else:
                is_copy = self._last.is_new(text)
            self._again = None
        if is_copy:
            self._on_guest_text(text)
        elif again is not None and text == again[1] and time.monotonic() < again[2]:
            with self._writing:
                if self._changes == changes:
                    self._write(again[0], None)

    def close(self):
        self._stop.set()


def has_wayland():
    """Whether a compositor answers where wl-copy looks for one."""
    folder, name = os.environ.get("XDG_RUNTIME_DIR", ""), os.environ.get("WAYLAND_DISPLAY") or "wayland-0"
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as display:
        display.settimeout(2.0)
        try:
            display.connect(os.path.join(folder, name))
        except OSError:
            return False
    return True


def open_backend(on_guest_text, last, on_anew):
    # wl-copy may be installed and yet be of no use, as in Plasma on X11.
    tools = (WaylandToolsBackend, X11ToolsBackend) if has_wayland() else (X11ToolsBackend, WaylandToolsBackend)
    for cls in (MutterBackend, *tools):
        try:
            return cls(on_guest_text, last, on_anew)
        except Locked:
            # The others would do less, and for as long as the link lasts.
            return None
        except Exception:
            continue
    return None


def open_link(port_path, socket_path):
    if socket_path:
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.connect(socket_path)
        sock.setblocking(False)
        return PortLink(sock.fileno(), sock=sock)
    fd = os.open(port_path, os.O_RDWR)
    os.write(fd, b"\n")
    os.set_blocking(fd, False)
    return PortLink(fd, path=port_path)


def serve_once(port_path, socket_path, last):
    link = open_link(port_path, socket_path)
    backend = None
    greeted = threading.Event()
    try:
        def on_guest_text(text):
            # The other end tells by the hello whose text it is.
            greeted.wait()
            try:
                link.send_text(text)
            except (Gone, OSError):
                pass

        def on_anew(_):
            # To the host that's another helper, which has none of its texts yet.
            greeted.wait()
            try:
                link.send_raw(HELLO)
            except (Gone, OSError):
                pass

        for _ in range(30):
            backend = open_backend(on_guest_text, last, on_anew)
            if backend is not None:
                break
            time.sleep(1.0)
            link.check()
        if backend is None:
            print("guesthouse-clipboard: no desktop clipboard backend available", file=sys.stderr, flush=True)
            link.close()
            time.sleep(10.0)
            return

        def was_set(number, is_there):
            try:
                if number is not None:
                    link.send_raw(encode_answer(number, is_there))
            except (Gone, OSError):
                pass

        link.send_raw(HELLO)
        greeted.set()
        for line in link.read_lines():
            text, number = parse_host_line(line)
            if text is not None:
                link.check()
                backend.set_text(text, functools.partial(was_set, number))
    finally:
        if backend is not None:
            backend.close()
        link.close()
        greeted.set()


def main():
    parser = argparse.ArgumentParser(description="Guesthouse Linux guest clipboard bridge")
    parser.add_argument("--port", default=os.environ.get("GUESTHOUSE_CLIPBOARD_PORT", PORT))
    parser.add_argument("--socket", default=os.environ.get("GUESTHOUSE_CLIPBOARD_SOCKET", ""))
    parser.add_argument("--once", action="store_true", help="Serve one connection and exit")
    args = parser.parse_args()

    last = LastText()
    while True:
        try:
            serve_once(args.port, args.socket, last)
        except (Gone, OSError):
            pass
        if args.once:
            break
        time.sleep(2.0)


if __name__ == "__main__":
    main()
