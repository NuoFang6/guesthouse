# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
"""One app-owned group. All device and PipeWire identities are local and ephemeral."""
import array
import contextlib
from functools import partial
import json
import os
from pathlib import Path
import re
import select
import socket
import struct
import subprocess
import sys
import threading
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from pad import Pad, FULL, XUSB, hid_report

USB = Path("/sys/bus/usb/devices")
MAX_JPEG = 600 * 1024
CAMERA = "image/jpeg,width=1280,height=720,framerate=30/1"
MIC = "audio/x-raw,format=S16LE,rate=48000,channels=1,layout=interleaved"


def endpoint(item):
    def number(root, key):
        return int((root / key).read_text().strip())
    root, = [d.resolve(strict=True) for d in USB.iterdir()
             if ":" not in d.name and d.stat().st_ino == item["instance"]]
    model = ":".join((root / k).read_text().strip() for k in ("idVendor", "idProduct"))
    if (number(root, "busnum"), number(root, "devnum"), model) != (
            item["bus"], item["address"], item["model"]):
        raise ValueError("USB device changed")
    return root


def graph():
    return json.loads(subprocess.check_output(["pw-dump"], timeout=2))


def source(nodes, root, kind, sysfs=Path("/sys/class")):
    """Only unique physical endpoints on the selected USB parent are eligible."""
    found = []
    for node in nodes:
        if node.get("type") != "PipeWire:Interface:Node":
            continue
        p = (node.get("info") or {}).get("props", {})
        if p.get("node.virtual") or p.get("stream.monitor"):
            continue
        if kind == "camera":
            path = str(p.get("api.v4l2.path", ""))
            if (p.get("media.class") != "Video/Source" or
                    p.get("factory.name") != "api.v4l2.source" or not re.fullmatch(r"/dev/video[0-9]+", path)):
                continue
            link = sysfs / "video4linux" / Path(path).name
            if not link.exists() or (link / "index").read_text().strip() != "0":
                continue
        else:
            card = str(p.get("api.alsa.pcm.card", ""))
            if (p.get("media.class") != "Audio/Source" or
                    p.get("api.alsa.pcm.stream") != "capture" or
                    p.get("factory.name") != "api.alsa.pcm.source" or not card.isdecimal()):
                continue
            link = sysfs / "sound" / ("card" + card)
        serial = str(p.get("object.serial", ""))
        if root in link.resolve().parents and re.fullmatch("[1-9][0-9]{0,18}", serial):
            found.append((serial, link.resolve(strict=True)))
    match, = found
    return match


class PortUnavailable(ValueError):
    pass


class Monitor:
    def __init__(self, config):
        self.path = config["socket"]
        self.pid = config["pid"]
        # The app sends the controller's port count: XHCI_PORTS in linux/app-core/src/vm_args/arguments.rs.
        self.ports = int(config["ports"])
        if not 1 <= self.ports <= 15:
            raise ValueError("Unusable xHCI port count")

    def call(self, commands):
        with socket.socket(socket.AF_UNIX) as s:
            s.settimeout(2)
            s.connect(self.path)
            pid, _, _ = struct.unpack("3i", s.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
            if pid != self.pid:
                raise ValueError("VM changed")
            with s.makefile("rb") as stream:
                def read():
                    return json.loads(stream.readline(1 << 20))
                if "QMP" not in read():
                    raise ValueError("No monitor")
                for op, args, fd in [("qmp_capabilities", {}, None), *commands]:
                    message = json.dumps({"execute": op, "arguments": args}).encode() + b"\n"
                    rights = [] if fd is None else [
                        (socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array("i", [fd]))]
                    if s.sendmsg([message], rights) != len(message):
                        raise OSError("Short monitor request")
                    while "event" in (answer := read()):
                        pass
                    if "return" not in answer:
                        desc = answer.get("error", {}).get("desc", "")
                        if op == "device_add" and desc.startswith(
                                f"usb port {args.get('port')} (bus xhci.0) not found"):
                            raise PortUnavailable("USB port already in use")
                        raise ValueError("VM declined the virtual device")
                return answer["return"]

    def ask(self, op, **args):
        return self.call([(op, args, None)])

    def check(self, items):
        rows = self.ask("qom-list", path="/machine/peripheral")
        attached = {row["name"] for row in rows if row["type"] == "child<usb-host>"}
        if any("usb-{bus}-{address}".format(**item) in attached for item in items):
            raise ValueError("Device physically attached")
        if self.ask("query-status")["status"] != "running":
            raise ValueError("Guest stopped")

    @contextlib.contextmanager
    def plug(self, kind):
        # An unguessable per-run QMP id keeps cleanup scoped to our own devices.
        dev = "gh-" + kind + "-" + os.urandom(6).hex()
        ch = dev + "-in"
        data = {"addr": {"type": "fd", "data": {"str": ch}}, "server": False}
        model = "pad" if kind == "extended" else kind
        options = {"extended": True} if kind == "extended" else {}
        host, remote = socket.socketpair()
        host.settimeout(1)
        try:
            with remote:
                self.call([("getfd", {"fdname": ch}, remote.fileno()),
                           ("chardev-add", {"id": ch, "backend": {"type": "socket", "data": data}}, None)])
            # Both launchers configure the same xHCI port count. Without an explicit
            # port QEMU can put a full-speed hub on the last free one. It
            # cannot carry the camera or the extended controller reports.
            for port in range(self.ports, 0, -1):
                try:
                    self.ask("device_add", driver="guesthouse-usb-" + model, id=dev,
                             bus="xhci.0", port=str(port), chardev=ch, serial="GH-" + kind, **options)
                    break
                except PortUnavailable:
                    continue
            else:
                raise ValueError("No free xHCI port for the selected input")
            yield host
        finally:
            host.close()
            with contextlib.suppress(OSError, ValueError):
                self.ask("device_del", id=dev)
            for _ in range(20):
                try:
                    self.ask("chardev-remove", id=ch)
                    break
                except ValueError:
                    time.sleep(.05)
                except OSError:
                    break


def pipeline(kind, serial, conversion="direct"):
    if not re.fullmatch("[1-9][0-9]{0,18}", serial):
        raise ValueError("Bad PipeWire serial")
    prefix = ("pipewiresrc target-object=" + serial +
              " on-disconnect=error use-bufferpool=false resend-last=false "
              "stream-properties=props,node.dont-fallback=(string)true,"
              "node.dont-reconnect=(string)true,node.dont-move=(string)true,"
              "node.follow-default-target=(string)false ! ")
    if kind == "mic":
        return prefix + "audio/x-raw ! audioconvert ! audioresample ! " + MIC
    if conversion == "direct":
        return prefix + CAMERA
    # A raw-only source or a JPEG camera without the target mode can still
    # supply frames. Do not synthesize frames to meet the advertised rate.
    decode = "image/jpeg ! jpegdec ! " if conversion == "jpeg" else "video/x-raw ! "
    return prefix + decode + ("videoscale ! videoconvert ! "
                              "video/x-raw,width=1280,height=720,pixel-aspect-ratio=1/1 ! jpegenc quality=85")


def send_buffer(kind, data, stream):
    if kind == "camera":
        if len(data) > MAX_JPEG or not data.startswith(b"\xff\xd8") or not data.endswith(b"\xff\xd9"):
            raise ValueError("Incomplete or oversized JPEG")
        stream.sendall(struct.pack("<I", len(data)) + data)
    elif kind == "mic" and data and len(data) % 2 == 0:
        stream.sendall(data)
    else:
        raise ValueError("Invalid capture packet")


def capture(kind, target, stream, stop):
    import gi
    gi.require_version("Gst", "1.0")
    gi.require_version("GstApp", "1.0")
    from gi.repository import Gst, GstApp
    Gst.init(None)
    # QEMU reports guest demand. Never start an idle source.
    active = False
    while not stop.is_set():
        if not active:
            if not select.select([stream], [], [], .1)[0]:
                continue
            active = demand(stream)
            continue
        for conversion in (["direct", "raw", "jpeg"] if kind == "camera" else ["pcm"]):
            pipe = Gst.parse_launch(pipeline(kind, target[0], conversion) +
                                    " ! appsink name=out sync=false max-buffers=2 drop=true")
            sink = pipe.get_by_name("out")
            if not isinstance(sink, GstApp.AppSink):
                raise ValueError("Missing capture sink")
            try:
                pipe.set_state(Gst.State.PLAYING)
                deadline = time.monotonic() + 4
                sent = False
                while active and not stop.is_set():
                    sample = sink.try_pull_sample(40 * Gst.MSECOND)
                    if select.select([stream], [], [], 0)[0]:
                        active = demand(stream)
                        if not active:
                            break
                    if sample is None:
                        if time.monotonic() > deadline or sink.is_eos():
                            if not sent and conversion in ("direct", "raw"):
                                break
                            raise ValueError("Capture stalled")
                        continue
                    buf = sample.get_buffer()
                    send_buffer(kind, buf.extract_dup(0, buf.get_size()), stream)
                    sent = True
                    deadline = time.monotonic() + 3
            finally:
                pipe.set_state(Gst.State.NULL)
            if not active or stop.is_set():
                break


def demand(stream):
    event = stream.recv(1)
    if event not in (b"0", b"1"):
        raise ValueError("Stream ended")
    return event == b"1"


def forward(pad, main, extra, stop, *, hid=False):
    def send(frame):
        main.sendall(hid_report(frame) if hid else frame)

    try:
        last = None
        deadline = 0
        while not stop.is_set():
            state = pad.sample()
            if state != last or time.monotonic() >= deadline:
                send(state[0])
                extra.sendall(state[1])
                last = state
                deadline = time.monotonic() + .2
            stop.wait(.004)
    finally:
        with contextlib.suppress(OSError):
            send(XUSB.pack(0, 20, 0, 0, 0, 0, 0, 0, 0))
        with contextlib.suppress(OSError):
            extra.sendall(bytes(FULL.size))


def run(config, control):
    monitor = Monitor(config)
    items = config["items"]
    stop = threading.Event()
    workers, media = [], []
    def start(fn, *args):
        def guarded():
            try:
                fn(*args, stop)
            finally:
                stop.set()
        workers.append(threading.Thread(target=guarded, daemon=True))
    monitor.check(items)
    with contextlib.ExitStack() as stack:
        def plug(kind):
            return stack.enter_context(monitor.plug(kind))
        for item in items:
            root = endpoint(item)
            kind = item["kind"]
            if kind in ("pad", "hid-pad"):
                pad = Pad(root, item["model"], item.get("layout"))
                stack.callback(pad.close)
                start(partial(forward, hid=kind == "hid-pad"), pad, plug(kind), plug("extended"))
            elif kind in ("mic", "camera"):
                target = source(graph(), root, kind)
                media.append((item, root, target))
                start(capture, kind, target, plug(kind))
            else:
                raise ValueError("Unsupported input")
        monitor.check(items)
        for item in items:
            endpoint(item)
        if select.select([control], [], [], 0)[0]:
            return
        try:
            for thread in workers:
                thread.start()
            while not stop.is_set():
                if select.select([control], [], [], .35)[0]:
                    return
                monitor.check(items)
                for item in items:
                    endpoint(item)
                if media:
                    nodes = graph()
                    for item, root, target in media:
                        if source(nodes, root, item["kind"]) != target:
                            raise ValueError("Source changed")
            raise ValueError("Source ended")
        finally:
            stop.set()
            for thread in workers:
                if thread.ident is not None:
                    thread.join(1.5)


if __name__ == "__main__":
    run(json.loads(sys.stdin.buffer.readline(16384)), sys.stdin.buffer)
