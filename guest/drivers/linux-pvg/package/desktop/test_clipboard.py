# SPDX-License-Identifier: GPL-2.0-or-later
"""The clipboard's session helper (`clipboard`) against a Mac's end played here, with stand-ins for
wl-copy and wl-paste on PATH that keep the clipboard in a folder. Runs on any Unix with Python 3:

    PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s guest/drivers/linux-pvg/package/desktop -p 'test_*.py' -v
"""

import hashlib
import importlib.machinery
import importlib.util
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))

# The clipboard: FAKE_CLIP/clip (the bytes), /type, /serial (bumped at each copy).
WL_COPY = r'''#!PYTHON
import os, sys
state = os.environ["FAKE_CLIP"]
kind = sys.argv[sys.argv.index("--type") + 1] if "--type" in sys.argv else "text/plain"
data = sys.stdin.buffer.read()
with open(os.path.join(state, "log"), "a") as log:
    log.write("wl-copy %s %d\n" % (kind, len(data)))
for name, value in (("clip", data), ("type", kind.encode())):
    with open(os.path.join(state, name + ".new"), "wb") as f:
        f.write(value)
    os.replace(os.path.join(state, name + ".new"), os.path.join(state, name))
serial = os.path.join(state, "serial")
count = int(open(serial).read() or 0) + 1 if os.path.exists(serial) else 1
with open(serial + ".new", "w") as f:
    f.write(str(count))
os.replace(serial + ".new", serial)
'''

WL_PASTE = r'''#!PYTHON
import os, subprocess, sys, time
state = os.environ["FAKE_CLIP"]
def read(name):
    try:
        with open(os.path.join(state, name), "rb") as f:
            return f.read()
    except OSError:
        return b""
args = sys.argv[1:]
if "--list-types" in args:
    kind = read("type").decode()
    if kind:
        print(kind)
    sys.exit(0)
want = args[args.index("--type") + 1] if "--type" in args else "text"
def matches():
    kind = read("type").decode()
    return kind == want or (want == "text" and kind.startswith("text/"))
if "--watch" in args:
    command = args[args.index("--watch") + 1:]
    seen = None
    while True:
        serial = read("serial")
        if serial != seen:
            seen = serial
            # As wl-clipboard 2.3.0: a watcher with a type is not run for a copy without it.
            if "--type" in args and read("type") and not matches():
                continue
            data = read("clip") if matches() else b""
            subprocess.run(command, input=data)
        time.sleep(0.05)
time.sleep(float(os.environ.get("FAKE_PASTE_DELAY", "0")))
if not matches():
    sys.exit(1)
sys.stdout.buffer.write(read("clip"))
'''

# macOS's base64 has no -w0.
BASE64 = r'''#!PYTHON
import base64, sys
sys.stdout.write(base64.b64encode(sys.stdin.buffer.read()).decode())
'''


def load_helper():
    loader = importlib.machinery.SourceFileLoader("guesthouse_clipboard", os.path.join(HERE, "clipboard"))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


def png(fill, size):
    return (b"\x89PNG\r\n\x1a\n" + bytes([fill]) * size)[:max(size, 8)]


def header(ident, body, kind="image/png", sha=None):
    sha = sha or hashlib.sha256(body).hexdigest()
    return json.dumps({"data": {"id": ident, "kind": kind, "bytes": len(body), "sha256": sha}}).encode() + b"\n"


class Mac:
    """The Mac's end of the port: lines and bodies."""

    def __init__(self, sock):
        self.sock = sock
        self.sock.settimeout(10)
        self.buffer = b""

    def send(self, data):
        self.sock.sendall(data)

    def say(self, message):
        self.send(json.dumps(message).encode() + b"\n")

    def line(self):
        while b"\n" not in self.buffer:
            chunk = self.sock.recv(1 << 16)
            if not chunk:
                raise EOFError
            self.buffer += chunk
        line, self.buffer = self.buffer.split(b"\n", 1)
        return line

    def message(self):
        """The next line that says something (the helper's first is empty)."""
        while True:
            line = self.line()
            if line:
                return json.loads(line)

    def body(self, size):
        while len(self.buffer) < size:
            chunk = self.sock.recv(1 << 16)
            if not chunk:
                raise EOFError
            self.buffer += chunk
        body, self.buffer = self.buffer[:size], self.buffer[size:]
        return body

    def quiet(self, seconds=0.8):
        """Nothing more is said for a while."""
        self.sock.settimeout(seconds)
        try:
            data = self.sock.recv(1 << 16)
        except socket.timeout:
            data = b""
        finally:
            self.sock.settimeout(10)
        self.buffer += data
        return not self.buffer


class HelperTest(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="gh-clip-test-")
        self.state = os.path.join(self.root, "clip")
        bin_dir = os.path.join(self.root, "bin")
        os.makedirs(self.state)
        os.makedirs(bin_dir)
        for name, text in (("wl-copy", WL_COPY), ("wl-paste", WL_PASTE), ("base64", BASE64)):
            path = os.path.join(bin_dir, name)
            with open(path, "w") as f:
                f.write(text.replace("PYTHON", sys.executable, 1))
            os.chmod(path, 0o755)
        self.saved = {key: os.environ.get(key) for key in ("PATH", "FAKE_CLIP", "XDG_CACHE_HOME", "FAKE_PASTE_DELAY")}
        os.environ["PATH"] = bin_dir + os.pathsep + os.environ["PATH"]
        os.environ["FAKE_CLIP"] = self.state
        os.environ["XDG_CACHE_HOME"] = os.path.join(self.root, "cache")
        self.helper = load_helper()
        # Shorter waits than a desktop needs, so the tests are quick.
        self.helper.SETTLE_SECONDS = 0.2
        self.thread = None

    def tearDown(self):
        if self.thread:
            self.mac.sock.close()
            self.thread.join(10)
        for key, value in self.saved.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value
        shutil.rmtree(self.root, ignore_errors=True)

    def start(self, mac_version=2):
        """Starts the helper on one end of a socket pair; returns its hello."""
        mac_end, guest_end = socket.socketpair()
        self.errors = []

        def run():
            try:
                self.helper.serve(guest_end.fileno())
            except self.helper.Gone:
                pass
            except Exception as error:  # noqa: BLE001 - the test reports it
                self.errors.append(error)
            finally:
                guest_end.close()
        self.thread = threading.Thread(target=run, daemon=True)
        self.thread.start()
        self.mac = Mac(mac_end)
        hello = self.mac.message()
        if mac_version >= 2:
            self.mac.say({"hello": 2, "kinds": ["text", "image/png", "mac-offer"]})
        return hello

    def clip(self):
        with open(os.path.join(self.state, "clip"), "rb") as f, open(os.path.join(self.state, "type")) as k:
            return k.read(), f.read()

    def copy_here(self, kind, data):
        """A program in the guest copies."""
        subprocess.run(["wl-copy", "--type", kind], input=data, check=True)

    def until_clip(self, kind, data):
        until = time.monotonic() + 10
        while time.monotonic() < until:
            try:
                if self.clip() == (kind, data):
                    return
            except OSError:
                pass
            time.sleep(0.02)
        self.fail("the clipboard never held %s" % kind)

    def test_hello_is_version_2_and_names_its_kinds_with_start(self):
        self.assertEqual(
            self.start(),
            {"hello": 2, "start": True, "kinds": ["text", "image/png", "mac-offer"]},
        )

    def test_mac_offer_requests_text_first_and_image_png_when_image_only(self):
        self.start()
        # Text + image offer prefers text.
        self.mac.say({"offer": {"id": 11, "kinds": ["text", "image/png"]}})
        self.assertEqual(self.mac.message(), {"want": {"id": 11, "kind": "text"}})
        # Stale reply ID is ignored.
        self.mac.say({"text": "stale", "reply": 10})
        self.mac.say({"text": "fresh", "reply": 11})
        self.until_clip("text/plain;charset=utf-8", b"fresh")

        # Image-only offer requests image/png and accepts the resulting data body.
        self.mac.say({"offer": {"id": 12, "kinds": ["image/png"]}})
        self.assertEqual(self.mac.message(), {"want": {"id": 12, "kind": "image/png"}})
        img = png(9, 4096)
        self.mac.send(header(12, img) + img)
        self.assertEqual(self.mac.message(), {"took": 12})
        self.assertEqual(self.clip(), ("image/png", img))

    def test_an_image_from_the_mac_goes_on_the_clipboard_small_and_large(self):
        self.start()
        for ident, image in ((1, png(1, 5000)), (2, png(2, 3 << 20))):
            self.mac.send(header(ident, image) + image)
            self.assertEqual(self.mac.message(), {"took": ident})
            self.assertEqual(self.clip(), ("image/png", image))
        # Its echo on the watcher is no copy of the guest's: nothing is offered.
        self.assertTrue(self.mac.quiet())
        # Text after it still goes.
        self.mac.say({"text": "after"})
        self.until_clip("text/plain;charset=utf-8", b"after")

    def test_a_wrong_checksum_or_no_png_is_refused_and_the_clipboard_keeps_its_text(self):
        self.start()
        self.mac.say({"text": "kept"})
        self.until_clip("text/plain;charset=utf-8", b"kept")
        image = png(3, 1000)
        self.mac.send(header(5, image, sha="0" * 64) + image)
        self.assertEqual(self.mac.message(), {"refuse": {"id": 5, "why": "checksum"}})
        gif = b"GIF89a" + b"x" * 100
        self.mac.send(header(6, gif) + gif)
        self.assertEqual(self.mac.message(), {"refuse": {"id": 6, "why": "not png"}})
        self.assertEqual(self.clip(), ("text/plain;charset=utf-8", b"kept"))
        self.mac.say({"text": "next"})
        self.until_clip("text/plain;charset=utf-8", b"next")

    def test_an_image_above_the_cap_is_read_past_and_refused(self):
        self.helper.MOST_DATA = 1 << 20
        self.start()
        self.mac.say({"text": "kept"})
        self.until_clip("text/plain;charset=utf-8", b"kept")
        big = png(4, (1 << 20) + 1)
        self.mac.send(header(7, big) + big)
        self.assertEqual(self.mac.message(), {"refuse": {"id": 7, "why": "too large"}})
        self.assertEqual(self.clip(), ("text/plain;charset=utf-8", b"kept"))
        cache = os.path.join(self.root, "cache", "guesthouse")
        self.assertEqual(os.listdir(cache) if os.path.exists(cache) else [], [], "nothing kept")
        self.mac.say({"text": "port still in step"})
        self.until_clip("text/plain;charset=utf-8", b"port still in step")

    def test_a_header_without_a_length_is_a_line_of_no_meaning(self):
        self.start()
        self.mac.send(b'{"data":{"id":1}}\n{"text":"x"}\n')
        self.until_clip("text/plain;charset=utf-8", b"x")

    def test_a_body_that_stops_in_the_middle_ends_the_connection_after_its_time(self):
        self.helper.BODY_SECONDS = 1
        self.start()
        image = png(1, 10000)
        self.mac.send(header(1, image) + image[:5000])
        self.thread.join(5)
        self.assertFalse(self.thread.is_alive(), "the helper gave the connection up")
        self.assertEqual(self.errors, [])

    def test_an_image_copied_here_is_offered_and_sent_when_wanted(self):
        self.start()
        time.sleep(0.3)
        image = png(5, 2 << 20)
        self.copy_here("image/png", image)
        offer = self.mac.message()["offer"]
        self.assertEqual(offer["kind"], "image/png")
        self.assertNotIn("bytes", offer, "no bytes before they are wanted")
        self.mac.say({"want": {"id": offer["id"], "kind": "image/png"}})
        data = self.mac.message()["data"]
        body = self.mac.body(data["bytes"])
        self.assertEqual((data["id"], body), (offer["id"], image))
        self.assertEqual(data["sha256"], hashlib.sha256(image).hexdigest())
        # A want of another number, or once text was copied since, is refused.
        self.mac.say({"want": {"id": offer["id"] + 1, "kind": "image/png"}})
        self.assertEqual(self.mac.message(), {"refuse": {"id": offer["id"] + 1, "why": "gone"}})
        self.copy_here("text/plain;charset=utf-8", b"words")
        self.assertEqual(self.mac.message(), {"text": "words"})
        self.mac.say({"want": {"id": offer["id"], "kind": "image/png"}})
        self.assertEqual(self.mac.message(), {"refuse": {"id": offer["id"], "why": "gone"}})

    def test_an_image_here_above_the_cap_or_too_slow_is_refused(self):
        self.helper.MOST_DATA = 1 << 20
        self.helper.WANT_SECONDS = 0.5
        self.start()
        time.sleep(0.3)
        self.copy_here("image/png", png(6, (1 << 20) + 10))
        offer = self.mac.message()["offer"]
        self.mac.say({"want": {"id": offer["id"], "kind": "image/png"}})
        self.assertEqual(self.mac.message(), {"refuse": {"id": offer["id"], "why": "too large"}})
        os.environ["FAKE_PASTE_DELAY"] = "2"
        self.mac.say({"want": {"id": offer["id"], "kind": "image/png"}})
        self.assertEqual(self.mac.message(), {"refuse": {"id": offer["id"], "why": "too slow"}})
        del os.environ["FAKE_PASTE_DELAY"]
        self.mac.say({"text": "still"})
        self.until_clip("text/plain;charset=utf-8", b"still")

    def test_with_an_old_mac_only_text_goes_and_nothing_of_version_2_is_said(self):
        self.assertEqual(self.start(mac_version=1)["hello"], 2)
        self.mac.say({"text": "from an old mac"})
        self.until_clip("text/plain;charset=utf-8", b"from an old mac")
        time.sleep(0.3)
        self.copy_here("image/png", png(7, 100))
        self.assertTrue(self.mac.quiet(), "no offer to a Mac that did not say version 2")
        self.copy_here("text/plain;charset=utf-8", b"from here")
        self.assertEqual(self.mac.message(), {"text": "from here"})
        # Even a want from it is not served.
        self.mac.say({"want": {"id": 1, "kind": "image/png"}})
        self.assertTrue(self.mac.quiet())


if __name__ == "__main__":
    unittest.main()
