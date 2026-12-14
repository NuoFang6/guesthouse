#!/usr/bin/env python3
import base64, glob, hashlib, json, mmap, os, pwd, secrets, signal, struct, subprocess, sys, time

# 2: hello with clock answers clock_ms, adjust_clock. 3: sync, before a snapshot of the running
# machine. 4: persistent file drops. The driver package's install.sh reads the next line.
HELPER_VERSION = 4
PORT = "/dev/virtio-ports/com.ruxn.guesthouse.agent"
MAX_FILE_BYTES = 256 * 1024 * 1024
MAX_REQUEST_BYTES = 512 * 1024
MAX_ACTIVE_DROPS = 100
DROP_IDLE_SECONDS = 120

# Kosmodrom's read-only device page is shared by every render context in a VM.
# The Metal helper publishes one aligned 64-bit GPU1 sample per second.
kosm_sequences = {}

def kosm_gpu_sample(page):
    header = struct.unpack_from("<4I", page, 0)
    magic, version, epoch, state = header
    if magic != 0x31524b4b or version >> 16 != 1 or state != 1:
        return None
    word, = struct.unpack_from("<Q", page, 272)
    basis_points = word & 0xffff
    if word >> 32 != 0x31555047 or basis_points > 10000:
        return None
    if header != struct.unpack_from("<4I", page, 0):
        return None
    return epoch, (word >> 16) & 0xffff, basis_points / 100.0

def gpu_percent():
    busy = []
    for path in glob.glob("/sys/class/drm/card[0-9]*/device/gpu_busy_percent"):
        try:
            with open(path) as f:
                value = int(f.read().strip())
            if 0 <= value <= 100:
                busy.append(value)
        except (OSError, ValueError):
            continue
    for node in glob.glob("/sys/class/drm/renderD[0-9]*"):
        if os.path.basename(os.path.realpath(os.path.join(node, "device/driver"))) != "pvg":
            continue
        try:
            with open("/dev/dri/" + os.path.basename(node), "rb", buffering=0) as f:
                with mmap.mmap(f.fileno(), 4096, flags=mmap.MAP_SHARED,
                               prot=mmap.PROT_READ, offset=1 << 44) as page:
                    sample = kosm_gpu_sample(page)
        except (OSError, ValueError, OverflowError):
            sample = None
        if sample is None:
            kosm_sequences.pop(node, None)
            continue
        epoch, seq, percent = sample
        now = time.monotonic()
        previous = kosm_sequences.get(node)
        if previous is None or previous[:2] != (epoch, seq):
            kosm_sequences[node] = (epoch, seq, now)
        elif now - previous[2] > 3:
            continue
        busy.append(percent)
    return max(busy, default=None)

def desktop_dir():
    for entry in pwd.getpwall():
        if entry.pw_uid >= 1000 and os.path.isdir(os.path.join(entry.pw_dir, "Desktop")):
            return os.path.join(entry.pw_dir, "Desktop"), entry.pw_uid, entry.pw_gid
    return "/tmp", 0, 0

class DropFile:
    def __init__(self, destination, name, expected):
        path, self.uid, self.gid = destination
        self.path = path
        self.name = name
        self.expected = expected
        self.size = 0
        self.digest = hashlib.sha256() if expected is not None else None
        self.expires = time.monotonic() + DROP_IDLE_SECONDS
        self.temp = ".guesthouse-drop-" + secrets.token_hex(16) + ".part"
        self.directory = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
        try:
            self.fd = os.open(self.temp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600,
                              dir_fd=self.directory)
        except OSError:
            os.close(self.directory)
            raise

    def append(self, data):
        raw = base64.b64decode(data, validate=True)
        limit = MAX_FILE_BYTES if self.expected is None else self.expected
        if self.size + len(raw) > limit:
            raise ValueError("Dropped file exceeds its byte limit.")
        pending = memoryview(raw)
        while pending:
            pending = pending[os.write(self.fd, pending):]
        if self.digest is not None:
            self.digest.update(raw)
        self.size += len(raw)
        self.expires = time.monotonic() + DROP_IDLE_SECONDS

    def publish(self, checksum):
        if self.digest is not None:
            if self.size != self.expected or self.digest.hexdigest() != checksum:
                raise ValueError("Dropped file size or SHA-256 did not match.")
        os.fchown(self.fd, self.uid, self.gid)
        stem, suffix = os.path.splitext(self.name)
        name = self.name
        index = 2
        while True:
            try:
                # A hard link publishes the complete file atomically and fails if
                # any entry (including a dangling symlink) already owns the name.
                os.link(self.temp, name, src_dir_fd=self.directory, dst_dir_fd=self.directory,
                        follow_symlinks=False)
                return {"ok": True, "path": os.path.join(self.path, name), "name": name}
            except FileExistsError:
                name = f"{stem} ({index}){suffix}"
                index += 1

    def close(self):
        try:
            os.unlink(self.temp, dir_fd=self.directory)
        except FileNotFoundError:
            pass
        finally:
            os.close(self.fd)
            os.close(self.directory)


class Drops:
    def __init__(self):
        self.active = {}

    def discard(self, tid):
        self.active.pop(tid).close()

    def prune(self, disconnected=False):
        now = time.monotonic()
        for tid, item in list(self.active.items()):
            if now >= item.expires or (disconnected and item.expected is not None):
                self.discard(tid)

    def close(self):
        for tid in list(self.active):
            self.discard(tid)

    def handle(self, op, req):
        tid = str(req.get("id", ""))
        if op == "drop_begin":
            name = req.get("name")
            if not isinstance(name, str) or not name or name in (".", "..") or "/" in name or "\0" in name:
                raise ValueError("Invalid dropped file name.")
            expected = req.get("bytes")
            if expected is not None and (type(expected) is not int or not 0 <= expected <= MAX_FILE_BYTES):
                raise ValueError("Invalid dropped file size.")
            if tid in self.active and expected is None and self.active[tid].expected is None:
                # Old senders may restart their transfer ID counter after a failure.
                self.discard(tid)
            if not tid or tid in self.active or len(self.active) >= MAX_ACTIVE_DROPS:
                raise ValueError("Invalid or busy file transfer.")
            self.active[tid] = DropFile(desktop_dir(), name, expected)
            return {"ok": True}
        item = self.active.get(tid)
        if item is None:
            raise ValueError("Unknown transfer.")
        if op == "drop_chunk":
            try:
                item.append(req.get("data", ""))
            except Exception:
                self.discard(tid)
                raise
            return {"ok": True}
        try:
            return item.publish(req.get("sha256"))
        finally:
            self.discard(tid)


def handle(req, drops):
    op = req.get("op", "")
    if op in ("drop_begin", "drop_chunk", "drop_end"):
        return drops.handle(op, req)
    if op == "hello":
        # A new client can reconnect before the virtio port exposes the old EOF.
        drops.prune(disconnected=True)
        if req.get("clock"):
            return {"ok": True, "guest": "linux", "version": HELPER_VERSION,
                    "clock_ms": time.time_ns() // 1_000_000}
        reply = {"ok": True, "guest": "linux", "version": HELPER_VERSION, "drop_stream": 1}
        try:
            with open("/var/lib/guesthouse/driver-version", encoding="ascii") as f:
                reply["driver_version"] = f.read(64).strip()
        except (OSError, UnicodeError):
            pass
        return reply
    if op == "adjust_clock":
        # Skip a stale sample, including a clock already stepped by chrony.
        now = time.time_ns()
        if 0 <= now // 1_000_000 - req["sample_ms"] <= 500:
            time.clock_settime_ns(time.CLOCK_REALTIME, now + req["delta_ms"] * 1_000_000)
        return {"ok": True}
    if op == "sync":
        # The Mac is about to clone the disks of the running machine: what the guest holds in
        # memory goes to them first. sync(2) returns once it is written.
        os.sync()
        return {"ok": True}
    if op == "resources":
        with open("/proc/stat") as f:
            # guest and guest_nice already contribute to user and nice.
            ticks = [int(n) for n in f.readline().split()[1:9]]
        with open("/proc/meminfo") as f:
            mem = {key: int(rest.split()[0]) * 1024
                   for key, rest in (line.split(":", 1) for line in f)}
        sample = {"ok": True, "cpu_total_ticks": sum(ticks),
                  "cpu_busy_ticks": sum(ticks) - ticks[3] - ticks[4],
                  "memory_total_bytes": mem["MemTotal"]}
        if "MemAvailable" in mem:
            sample["memory_used_bytes"] = mem["MemTotal"] - mem["MemAvailable"]
        gpu = gpu_percent()
        if gpu is not None:
            sample["gpu_percent"] = gpu
        return sample
    if op == "logs":
        out = []
        for path in ("/var/log/guesthouse/setup.log", "/var/log/syslog"):
            if os.path.isfile(path):
                with open(path, "r", errors="replace") as f:
                    out.append({"name": os.path.basename(path), "text": f.read()[-65536:]})
        return {"ok": True, "logs": out}
    if op == "idle":
        return {"ok": True, "nobody_logged_in": False}
    if op == "set_remote_access":
        if "ssh" in req:
            on = bool(req["ssh"])
            subprocess.run(["systemctl", "enable" if on else "disable", "--now", "ssh"], check=False)
            subprocess.run(["systemctl", "enable" if on else "disable", "--now", "sshd"], check=False)
        return {"ok": True}
    if op == "set_account":
        user = str(req.get("account", ""))
        pw = str(req.get("password", ""))
        act = str(req.get("action", "password"))
        if act == "create":
            subprocess.run(["useradd", "-m", "-s", "/bin/bash", user], check=True)
        subprocess.run(["chpasswd"], input=f"{user}:{pw}\n".encode(), check=True)
        return {"ok": True}
    return {"ok": False, "error": f"Unknown operation: {op}"}

def serve(port, drops):
    buf = bytearray()
    while True:
        chunk = port.read(65536)
        if not chunk:
            drops.prune(disconnected=True)
            if not os.path.exists(PORT):
                return
            # Keep the virtio-serial port open for the next client. Only idle
            # disconnects sleep; a streaming client sends all chunks on one socket.
            buf.clear()
            time.sleep(0.25)
            continue
        at = len(buf)
        buf.extend(chunk)
        while (end := buf.find(b"\n", at)) != -1:
            if end > MAX_REQUEST_BYTES:
                raise OSError("Guest agent request line too long")
            line = bytes(buf[:end]).strip()
            del buf[:end + 1]
            at = 0
            if line:
                req = None
                try:
                    drops.prune()
                    req = json.loads(line)
                    resp = handle(req, drops)
                except (json.JSONDecodeError, UnicodeDecodeError) as exc:
                    drops.prune(disconnected=True)
                    resp = {"ok": False, "error": str(exc)}
                except Exception as exc:
                    resp = {"ok": False, "error": str(exc)}
                if isinstance(req, dict) and "sync_id" in req:
                    resp["sync_id"] = req["sync_id"]
                port.write((json.dumps(resp) + "\n").encode("utf-8"))
        if len(buf) > MAX_REQUEST_BYTES:
            raise OSError("Guest agent request line too long")


def stop(_signum, _frame):
    raise SystemExit(0)


def main():
    if sys.argv[1:] == ["--gpu-busy"]:
        gpu = gpu_percent()
        if gpu is None:
            sys.exit("No GPU utilization counter available.")
        print(f"{gpu:.2f}%")
        return

    signal.signal(signal.SIGTERM, stop)
    drops = Drops()
    try:
        while True:
            try:
                with open(PORT, "r+b", buffering=0) as port:
                    serve(port, drops)
            except OSError:
                drops.prune(disconnected=True)
                time.sleep(2)
    finally:
        drops.close()


if __name__ == "__main__":
    main()
