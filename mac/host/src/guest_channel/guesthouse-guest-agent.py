#!/usr/bin/env python3
import base64, glob, json, mmap, os, pwd, shutil, struct, subprocess, sys, time

# 2: hello with clock answers clock_ms, adjust_clock. The driver package's install.sh reads this line.
HELPER_VERSION = 2
PORT = "/dev/virtio-ports/com.ruxn.guesthouse.agent"
STAGING = "/run/guesthouse-drop"
drops = {}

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

def handle(req):
    op = req.get("op", "")
    if op == "hello":
        if req.get("clock"):
            return {"ok": True, "guest": "linux", "version": HELPER_VERSION,
                    "clock_ms": time.time_ns() // 1_000_000}
        reply = {"ok": True, "guest": "linux", "version": HELPER_VERSION}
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
    if op == "drop_begin":
        tid = str(req.get("id", ""))
        name = os.path.basename(str(req.get("name", "")))
        if not tid or not name:
            return {"ok": False, "error": "Missing file name."}
        tmp = os.path.join(STAGING, tid + ".part")
        drops[tid] = (open(tmp, "wb"), tmp, name)
        return {"ok": True}
    if op == "drop_chunk":
        tid = str(req.get("id", ""))
        item = drops.get(tid)
        if not item:
            return {"ok": False, "error": "Unknown transfer."}
        item[0].write(base64.b64decode(req.get("data", "")))
        return {"ok": True}
    if op == "drop_end":
        tid = str(req.get("id", ""))
        item = drops.pop(tid, None)
        if not item:
            return {"ok": False, "error": "Unknown transfer."}
        f, tmp, name = item
        f.close()
        dest_dir, uid, gid = desktop_dir()
        dest = os.path.join(dest_dir, name)
        shutil.move(tmp, dest)
        os.chown(dest, uid, gid)
        return {"ok": True, "path": dest}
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

if sys.argv[1:] == ["--gpu-busy"]:
    gpu = gpu_percent()
    if gpu is None:
        sys.exit("No GPU utilization counter available.")
    print(f"{gpu:.2f}%")
    sys.exit(0)

os.makedirs(STAGING, exist_ok=True)
while True:
    try:
        with open(PORT, "r+b", buffering=0) as port:
            buf = b""
            while True:
                chunk = port.read(4096)
                if not chunk:
                    # An idle host disconnects between requests. Keep the port open
                    # so QEMU can deliver the first bytes of the next connection.
                    if not os.path.exists(PORT):
                        break
                    buf = b""
                    time.sleep(0.25)
                    continue
                buf += chunk
                while b"\n" in buf:
                    line, buf = buf.split(b"\n", 1)
                    s = line.decode("utf-8", errors="replace").strip()
                    if not s:
                        continue
                    try:
                        resp = handle(json.loads(s))
                    except Exception as exc:
                        resp = {"ok": False, "error": str(exc)}
                    port.write((json.dumps(resp) + "\n").encode("utf-8"))
    except OSError:
        time.sleep(2)
