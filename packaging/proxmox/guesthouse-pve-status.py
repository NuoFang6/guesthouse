"""Read-only status summary for Guesthouse on a Proxmox VE host."""

from datetime import datetime, timezone
from email.utils import parsedate_to_datetime
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(os.environ.get("GUESTHOUSE_PVE_ROOT") or "/")
HERE = Path(__file__).resolve().parent
SHARE = "/usr/share/guesthouse-pve"
PACKAGE_DAEMON = "/usr/libexec/guesthouse/guesthouse-daemon"
HOME_DAEMON = ".local/lib/guesthouse/current/guesthouse-daemon"
PIN_PATH = "/etc/apt/preferences.d/guesthouse-gpupv"
APT_HOOK_CONF = "/etc/apt/apt.conf.d/90guesthouse-pve"
PACKAGES = ("guesthouse", "guesthouse-pve", "pve-qemu-kvm")
APT = ("-o", "Dir::Cache::pkgcache=", "-o", "Dir::Cache::srcpkgcache=", "-o", "Debug::NoLocking=true")
VERSION = r"[0-9][A-Za-z0-9.+:~\-]*"
GPUPV_ARG = re.compile(r"(?:^|\s)-device\s+gpupv-[\w-]+(?:,|\s|$)")
NATIVE_CONTEXT_ARGS = re.compile(
    r"""(?:^|[\s'"])name=opt/guesthouse/amd-mode,string=native(?:[,\s'"]|$)"""
    r"""|(?:^|[.,\s'"])(?:drm_native_context|property=drm_native_context,value)=(?:on|yes|true|1)(?:[,\s'"]|$)"""
)
VIRGL_MARKER = re.compile(r"\+virgl130(?:~test.*)?$|\+virgl1(?:\+|~|$)")
PRE_WRAPPER = "f5fcc632e968e2b07e2ac3342f3ece315257bb39567fa3b3e80a48667c07038f"
KNOWN_WRAPPERS = frozenset((
    "44efc499988482699257790eb8f7251176c326a723b2941bc9814f84f4748070",
))
KNOWN_COPIES = frozenset((
    PRE_WRAPPER,
    "363a674672d7d3fb813965f598a4bb5793b48934f50636e80be0a4fbb713f961",
))
# Older hook copies (v0.7.6..v0.16.2 and #823) only looked in ~/.local/lib/guesthouse/current/.
KNOWN_HOME_ONLY_COPIES = frozenset((
    "3ff42d3d2ab6a1e676e1cba526535c334fe264bc0cfbf55a3c3623435c15391c",
    "1873b50ed05df4125565636a3372b24be570e2fb52c7cd913fbfac228a32c218",
    "392be7f01654568eb1cf086240ff0e9c21f0f56da5839d11932434c660338926",
))
EXPIRY_WARN_DAYS = 3.0


def host(path):
    return ROOT / str(path).lstrip("/")


def read_text(path):
    try:
        return path.read_text(errors="replace") if path.is_file() else ""
    except OSError:
        return ""


def read_bounded(path, limit=1024 * 1024):
    try:
        if path and path.is_file():
            with path.open("rb") as stream:
                data = stream.read(limit + 1)
            return data if len(data) <= limit else b""
    except OSError:
        pass
    return b""


def run(*words):
    try:
        return subprocess.run(words, stdin=subprocess.DEVNULL, capture_output=True, text=True,
                              errors="replace", check=False, env={**os.environ, "LC_ALL": "C"})
    except OSError:
        return subprocess.CompletedProcess(words, 127, "", "")


def version_lt(a, b):
    if a == b:
        return False
    res = run("dpkg", "--compare-versions", a, "lt", b)
    if res.returncode in (0, 1):
        return res.returncode == 0
    key = lambda v: [(0, int(t)) if t.isdigit() else (1, t) for t in re.split(r"([0-9]+)", v)]
    return key(a) < key(b)


def inspect_package(name):
    state = run("dpkg-query", "-W", "-f=${db:Status-Abbrev}${Version}\\n", name)
    raw = state.stdout.rstrip("\n")
    installed, held, incomplete = None, False, None
    if state.returncode == 0 and re.fullmatch(r"[a-zA-Z?]{2}[ A-Z]?\s*(?:" + VERSION + r")?", raw):
        if raw[1] not in "nc":
            installed = raw[3:].strip() or None
            held = raw[0] == "h"
            if not (raw[1] == "i" and raw[2:3] == " " and installed):
                incomplete = raw[:3].strip()

    policy = run("apt-cache", *APT, "policy", name)
    candidate, table, cur = None, [], None
    if policy.returncode == 0:
        for line in policy.stdout.splitlines():
            if m := re.fullmatch(r"\s*Candidate:\s*(" + VERSION + r")", line):
                candidate = m[1]
            elif e := re.fullmatch(r"\s*(?:\*\*\*\s+)?(" + VERSION + r")\s+(-?\d+)\s*", line):
                cur = {"version": e[1], "priority": int(e[2]), "sources": []}
                table.append(cur)
            elif cur is not None and line.strip():
                parts = line.strip().split(None, 1)
                if len(parts) == 2 and re.fullmatch(r"-?\d+", parts[0]):
                    cur["sources"].append(parts[1])

    info = {"installed": installed, "held": held, "candidate": candidate, "incomplete_state": incomplete}
    if name == "pve-qemu-kvm":
        stock_entries = [
            e for e in table
            if "+gpupv" not in e["version"] and "+virgl" not in e["version"]
            and any(not s.endswith("/var/lib/dpkg/status") for s in e["sources"])
        ]
        stock_ver, stock_prio = None, None
        for e in stock_entries:
            if stock_ver is None or version_lt(stock_ver, e["version"]):
                stock_ver = e["version"]
            if stock_prio is None or e["priority"] > stock_prio:
                stock_prio = e["priority"]
        cand_entry = next((e for e in table if e["version"] == candidate), None)
        base_ver = re.sub(r"\+(?:virgl|gpupv).*", "", installed) if installed else None
        info.update({
            "has_gpupv": bool(installed and "+gpupv" in installed),
            "has_virgl": bool(installed and VIRGL_MARKER.search(installed)),
            "base_version": base_ver,
            "stock_proxmox_version": stock_ver,
            "behind_stock": bool(base_ver and stock_ver and version_lt(base_ver, stock_ver)),
            "_stock_priority": stock_prio,
            "_candidate_priority": cand_entry["priority"] if cand_entry else None,
        })
    return info


def parse_pin_file():
    path = host(PIN_PATH)
    if not path.is_file():
        return "missing"
    ruxn_prio, proxmox_prio, other = None, None, False
    for stanza in re.split(r"\n\s*\n", read_text(path).strip()):
        fields = {}
        for line in stanza.splitlines():
            s = line.strip()
            if s and not s.startswith("#") and ":" in s:
                k, v = s.split(":", 1)
                fields[k.strip().lower()] = v.strip()
        if not fields:
            continue
        pkg, pin, prio = fields.get("package", ""), fields.get("pin", ""), fields.get("pin-priority", "")
        if pkg == "pve-qemu-kvm" and "o=ruxn labs" in pin and re.fullmatch(r"-?\d+", prio):
            ruxn_prio = int(prio)
        elif pkg == "pve-qemu-kvm" and "o=Proxmox" in pin and re.fullmatch(r"-?\d+", prio):
            proxmox_prio = int(prio)
        else:
            other = True
    if not other and ruxn_prio is not None and ruxn_prio >= 1000 and proxmox_prio == -1:
        return "qemu"
    if not other and ruxn_prio == -1 and proxmox_prio is None:
        return "host-only"
    if not other and ruxn_prio == 100 and proxmox_prio is None:
        return "legacy-host"
    return "custom"


def inspect_apt_hook():
    conf = host(APT_HOOK_CONF)
    if not conf.is_file():
        return "inactive", None
    text = "\n".join(
        s for line in read_text(conf).splitlines()
        if (s := line.strip()) and not s.startswith("//") and not s.startswith("#")
    )
    m = re.search(r'DPkg::Pre-Install-Pkgs\s*\{\s*"([^"]*guesthouse-pve-apt-hook\.sh[^"]*)"', text)
    if not m:
        return "inactive", None
    script_path = m[1].split()[0]
    script = host(script_path)
    return ("active" if script.is_file() and os.access(script, os.X_OK) else "broken"), script_path


def inspect_protection(qemu_pkg):
    pin_mode = parse_pin_file()
    apt_hook, hook_script = inspect_apt_hook()
    stock_prio = qemu_pkg.pop("_stock_priority")
    cand_prio = qemu_pkg.pop("_candidate_priority")
    cand = qemu_pkg.get("candidate") or ""
    if qemu_pkg.get("held"):
        kept_by = "hold"
    elif stock_prio is not None:
        kept_by = "pin" if ("+gpupv" in cand and cand_prio is not None and cand_prio > stock_prio) else "none"
    else:
        kept_by = "pin" if pin_mode == "qemu" else "none"
    return {
        "pin_file": PIN_PATH, "pin_mode": pin_mode, "apt_hook_file": APT_HOOK_CONF,
        "apt_hook": apt_hook, "apt_hook_script": hook_script,
        "qemu_kept_by": kept_by, "qemu_protected": kept_by in ("hold", "pin"),
    }


def inspect_kernel():
    modules = [m for m in read_text(host("/sys/kernel/security/lsm")).strip().split(",") if m]
    release = read_text(host("/proc/sys/kernel/osrelease")).strip() or None
    return {"release": release, "lsm": modules, "landlock": "landlock" in modules}


def inspect_repository(sources_arg):
    suites = sorted({tok for line in sources_arg.splitlines() for tok in line.split()[1:] if tok})
    lists_dir = host("/var/lib/apt/lists")
    all_files = sorted(lists_dir.glob("*pkg.ruxn.com_proxmox*_InRelease")) if lists_dir.is_dir() else []
    selected = [f for f in all_files if any(f"_dists_{s}_InRelease" in f.name for s in suites)] if suites else all_files
    override = os.environ.get("GUESTHOUSE_PVE_NOW", "").strip()
    now = float(override) if override else datetime.now(timezone.utc).timestamp()
    entries, worst = [], "unknown"
    rank = {"unknown": 0, "valid": 1, "expiring_soon": 2, "expired": 3}
    for path in selected:
        head = read_text(path).split("-----BEGIN PGP SIGNATURE-----", 1)[0]
        m = re.search(r"(?im)^Valid-Until:\s*(.+)$", head)
        if not m:
            continue
        try:
            dt = parsedate_to_datetime(m[1].strip())
        except (TypeError, ValueError):
            continue
        dt_utc = (dt.replace(tzinfo=timezone.utc) if dt.tzinfo is None else dt).astimezone(timezone.utc)
        rem = dt_utc.timestamp() - now
        st = "expired" if rem <= 0 else ("expiring_soon" if rem < EXPIRY_WARN_DAYS * 86400.0 else "valid")
        if rank[st] > rank[worst]:
            worst = st
        entries.append({
            "file": path.name, "valid_until": dt_utc.strftime("%Y-%m-%dT%H:%M:%SZ"),
            "days_remaining": round(rem / 86400.0, 2), "status": st,
        })
    return {"suites": suites, "signature_status": worst, "inrelease": entries}


def vm_settings(text):
    current, pending, section = {}, {}, None
    section = current
    for line in text.splitlines():
        if line.startswith("["):
            section = pending if line.rstrip().upper() in ("[PENDING]", "[PVE:PENDING]") else None
        elif section is not None and ": " in line:
            key, val = line.split(": ", 1)
            if key in ("args", "hookscript", "delete"):
                section[key] = val
    original = current.copy()
    for key in pending.pop("delete", "").split(","):
        current.pop(key.strip(), None)
    return original, current | pending


def resolve_snippet(volume):
    if not volume or not re.fullmatch(r"[A-Za-z][A-Za-z0-9_.-]*:snippets/[A-Za-z0-9_.-]+", volume):
        return None
    loc = run("pvesm", "path", volume)
    absolute = loc.stdout.strip()
    if loc.returncode == 0 and absolute.startswith("/") and "\n" not in absolute:
        p = Path(absolute)
        return p if p.is_relative_to(ROOT) else host(absolute)
    return host("/var/lib/vz/snippets/" + volume.split("/", 1)[1]) if volume.startswith("local:snippets/") else None


def classify_hook(volume):
    if not volume:
        return "none", True
    path = resolve_snippet(volume)
    data = read_bounded(path)
    data_sha = hashlib.sha256(data).hexdigest() if data else ""
    wrapper, full = read_bounded(HERE / "hookscript-snippet.sh"), read_bounded(HERE / "hookscript.sh")
    if data and ((wrapper and data == wrapper) or data_sha in KNOWN_WRAPPERS):
        return "package", True
    if data and ((full and data == full) or data_sha in KNOWN_COPIES):
        kind = "package" if path and path.resolve() == host(SHARE + "/hookscript.sh").resolve() else "copy"
        return kind, True
    if data and data_sha in KNOWN_HOME_ONLY_COPIES:
        return "copy", False
    return "custom", True


def classify_daemon(vmid, hook_kind, allow_package_fallback=True):
    if hook_kind not in ("package", "copy"):
        return "unknown" if hook_kind == "custom" else "none"
    fields = dict(l.split("=", 1) for l in read_text(host(f"/etc/guesthouse/proxmox/{vmid}.conf")).splitlines() if "=" in l)
    user = fields.get("user", "")
    if not re.fullmatch(r"[A-Za-z0-9_.][A-Za-z0-9_.-]*", user) or not fields.get("slot") or not fields.get("ram"):
        return "unknown"
    path = fields.get("daemon", "").strip()
    if not path:
        passwd = read_text(host("/etc/passwd")) if ROOT != Path("/") else run("getent", "passwd", user).stdout
        home = next((f[5] for row in passwd.splitlines() if len(f := row.split(":")) == 7 and f[0] == user), "")
        if not home.startswith("/"):
            return "unknown"
        path = f"{home}/{HOME_DAEMON}"
        if allow_package_fallback and not os.access(host(path), os.X_OK) and os.access(host(PACKAGE_DAEMON), os.X_OK):
            path = PACKAGE_DAEMON
    if not re.fullmatch(r"/[A-Za-z0-9_./:-]+", path):
        return "unknown"
    exe = host(path)
    if not exe.is_file() or not os.access(exe, os.X_OK):
        return "unknown"
    resolved, root_res = exe.resolve(), ROOT.resolve()
    if not resolved.is_relative_to(root_res):
        return "unknown"
    target = "/" + str(resolved.relative_to(root_res))
    if target == PACKAGE_DAEMON:
        return "package"
    return "home" if re.search(r"/\.local/lib/guesthouse/[^/]+/guesthouse-daemon$", target) else "custom"


def exe_is_deleted(pid, suffix=None):
    try:
        target = os.readlink(host(f"/proc/{pid}/exe"))
    except OSError:
        return False
    if not target.endswith(" (deleted)"):
        return False
    return suffix is None or target.removesuffix(" (deleted)").endswith(suffix)


def stale_processes(vmid, is_gpupv):
    stale_daemon = False
    if is_gpupv:
        procs = read_text(host(f"/sys/fs/cgroup/system.slice/guesthouse-daemon-{vmid}.service/cgroup.procs"))
        stale_daemon = any(
            re.fullmatch(r"[0-9]+", p) and exe_is_deleted(p, "/guesthouse-daemon")
            for p in procs.split()
        )
    pid_tokens = read_text(host(f"/run/qemu-server/{vmid}.pid")).strip().split()
    stale_qemu = bool(pid_tokens and re.fullmatch(r"[0-9]+", pid_tokens[0]) and exe_is_deleted(pid_tokens[0]))
    return stale_daemon, stale_qemu


def inspect_vms():
    vms, existing = [], set()
    qemu_dir = host("/etc/pve/qemu-server")
    pmxcfs_available = host("/etc/pve/.version").exists() and qemu_dir.is_dir()
    if not pmxcfs_available:
        return [], [], False
    confs = [p for p in qemu_dir.iterdir() if re.fullmatch(r"[0-9]+\.conf", p.name)]
    for conf in sorted(confs, key=lambda p: int(p.stem)):
        vmid = conf.stem
        existing.add(vmid)
        cur, eff = vm_settings(read_text(conf))
        gpupv = bool(GPUPV_ARG.search(eff.get("args", "")) or GPUPV_ARG.search(cur.get("args", "")))
        native = bool(NATIVE_CONTEXT_ARGS.search(eff.get("args", "")) or NATIVE_CONTEXT_ARGS.search(cur.get("args", "")))
        if not (gpupv or native):
            continue
        qms = run("qm", "status", vmid)
        st = qms.stdout.strip().removeprefix("status: ")
        state = st if qms.returncode == 0 and st in ("running", "stopped", "paused") else "unknown"
        hook, allow_package_fallback = classify_hook(eff.get("hookscript"))
        daemon = classify_daemon(vmid, hook, allow_package_fallback=allow_package_fallback) if gpupv else None
        sd, sq = stale_processes(vmid, gpupv) if state in ("running", "paused") else (False, False)
        vms.append({
            "vmid": vmid, "gpu_pv": gpupv, "native_context": native, "state": state,
            "hook": hook, "daemon": daemon, "stale_daemon": sd, "stale_qemu": sq,
        })
    orphans = []
    gh_dir = host("/etc/guesthouse/proxmox")
    if gh_dir.is_dir():
        for conf in sorted((p for p in gh_dir.iterdir() if re.fullmatch(r"[0-9]+\.conf", p.name)),
                           key=lambda p: int(p.stem)):
            if conf.stem not in existing and not host(f"/etc/pve/qemu-server/{conf.stem}.conf").exists():
                orphans.append({"vmid": conf.stem, "path": f"/etc/guesthouse/proxmox/{conf.name}"})
    return vms, orphans, True


def evaluate(packages, protection, kernel, repository, vms, orphans, pmxcfs_available=True):
    urgent, warnings = [], []
    gpupv_vms = [v for v in vms if v["gpu_pv"]]
    native_vms = [v for v in vms if v["native_context"]]
    qemu = packages["pve-qemu-kvm"]

    if not pmxcfs_available:
        urgent.append("/etc/pve is unavailable (pve-cluster not running); VM status cannot be verified.")

    for name, info in packages.items():
        if info["incomplete_state"]:
            warnings.append(f"{name} has incomplete dpkg state {info['incomplete_state']}; run 'dpkg --configure -a'.")

    if gpupv_vms:
        ids = ", ".join(v["vmid"] for v in gpupv_vms)
        if not qemu["has_gpupv"]:
            urgent.append(f"pve-qemu-kvm ({qemu['installed'] or 'not installed'}) lacks +gpupv while GPU-PV VMs ({ids}) are configured.")
        elif not protection["qemu_protected"]:
            urgent.append(f"pve-qemu-kvm ({qemu['installed']}) is neither pinned nor held against stock Proxmox overwrites while GPU-PV VMs ({ids}) are configured.")
        if not kernel["landlock"]:
            urgent.append(f"Landlock LSM is inactive while GPU-PV VMs ({ids}) are configured.")
    elif not kernel["landlock"]:
        warnings.append("Landlock LSM is inactive; GPU-PV VMs require Landlock.")

    if native_vms:
        ids = ", ".join(v["vmid"] for v in native_vms)
        if not qemu["has_virgl"]:
            warnings.append(f"pve-qemu-kvm ({qemu['installed'] or 'not installed'}) lacks AMD native context virgl marker (+virgl1/+virgl130) for VMs ({ids}).")
        elif not qemu["held"] and qemu["candidate"] and qemu["candidate"] != qemu["installed"] and not VIRGL_MARKER.search(qemu["candidate"]):
            warnings.append(
                f"pve-qemu-kvm ({qemu['installed']}) is not held and APT candidate {qemu['candidate']} lacks AMD native context virgl support; "
                f"an upgrade would replace AMD native context support for VMs ({ids}). Run 'apt-mark hold pve-qemu-kvm'."
            )
    if qemu["behind_stock"]:
        warnings.append(f"pve-qemu-kvm base {qemu['base_version']} is behind Proxmox repository {qemu['stock_proxmox_version']}.")
    if protection["pin_mode"] == "legacy-host":
        warnings.append(f"Legacy priority-100 pin in {PIN_PATH}; re-run 'guesthouse-pve host' or 'guesthouse-pve qemu'.")
    if protection["apt_hook"] == "broken":
        warnings.append(f"{APT_HOOK_CONF} references missing hook script {protection['apt_hook_script']} (guard is inactive); remove {APT_HOOK_CONF} or reinstall guesthouse-pve.")
    elif (gpupv_vms or native_vms) and protection["apt_hook"] == "inactive":
        warnings.append(f"APT pre-install guard ({APT_HOOK_CONF}) is inactive; run 'guesthouse-pve guard enable'.")

    for e in repository["inrelease"]:
        if e["status"] == "expired":
            urgent.append(f"Repository signature expired ({e['file']}, Valid-Until {e['valid_until']}). Run 'apt-get update' to refresh.")
        elif e["status"] == "expiring_soon":
            warnings.append(f"Repository signature expires in {e['days_remaining']} days ({e['file']}, Valid-Until {e['valid_until']}). Run 'apt-get update'.")

    for v in vms:
        stale = [label for flag, label in ((v["stale_daemon"], "daemon"), (v["stale_qemu"], "QEMU")) if flag]
        if stale:
            warnings.append(f"VM {v['vmid']} has a stale running {' and '.join(stale)} binary; run 'qm shutdown {v['vmid']}' then 'qm start {v['vmid']}'.")
    for o in orphans:
        warnings.append(f"Orphaned VM config {o['path']} (VM {o['vmid']} not found); remove it to free its slot.")
    return urgent, warnings


def print_summary(data):
    print("Guesthouse on Proxmox VE — status\n\nPackages:")
    for name in PACKAGES:
        p = data["packages"][name]
        extra = ["held"] if p["held"] else []
        if name == "pve-qemu-kvm":
            if not p["held"] and data["protection"]["qemu_kept_by"] == "pin":
                extra.append("pinned")
            if p["candidate"] and p["candidate"] != p["installed"]:
                extra.append(f"candidate {p['candidate']}")
            if p["stock_proxmox_version"]:
                tag = "behind Proxmox stock" if p["behind_stock"] else "Proxmox stock"
                extra.append(f"{tag} {p['stock_proxmox_version']}")
        elif p["candidate"] and p["candidate"] != p["installed"]:
            extra.append(f"candidate {p['candidate']}")
        suffix = f" ({'; '.join(extra)})" if extra else ""
        print(f"  {name + ':':16s} {p['installed'] or 'not installed'}{suffix}")

    repo = data["repository"]
    sig = repo["signature_status"]
    if repo["inrelease"]:
        soonest = min(repo["inrelease"], key=lambda e: e["days_remaining"])
        sig = f"EXPIRED ({soonest['valid_until']})" if soonest["status"] == "expired" else f"{soonest['status']} ({soonest['days_remaining']}d remaining)"
    print(f"Repository:        pkg.ruxn.com/proxmox ({', '.join(repo['suites']) or 'none configured'}); signature {sig}")

    prot = data["protection"]
    pin_desc = {"qemu": "qemu (1001/-1)", "host-only": "host-only (-1)", "legacy-host": "legacy-host (100)"}.get(prot["pin_mode"], prot["pin_mode"])
    print(f"Protection:        pin={pin_desc}, apt-hook={prot['apt_hook']}")

    kern = data["kernel"]
    rel = f" ({kern['release']})" if kern["release"] else ""
    print(f"Kernel:            landlock {'active' if kern['landlock'] else 'INACTIVE'}{rel}\n")

    if not data["pmxcfs_available"]:
        print("GPU VMs:           unavailable (pve-cluster not running)")
    elif data["vms"]:
        print("GPU VMs:")
        for v in data["vms"]:
            modes = [m for f, m in ((v["gpu_pv"], "gpu-pv"), (v["native_context"], "native-context")) if f]
            parts = [f"hook={v['hook']}"] + ([f"daemon={v['daemon']}"] if v["daemon"] is not None else [])
            stale = [s for f, s in ((v["stale_daemon"], "stale daemon"), (v["stale_qemu"], "stale QEMU")) if f]
            note = f" [{', '.join(stale)}]" if stale else ""
            print(f"  VM {v['vmid']} ({'+'.join(modes)}, {v['state']}): {', '.join(parts)}{note}")
    else:
        print("GPU VMs:           none")
    if data["orphaned_configs"]:
        print(f"Orphaned configs:  {', '.join(o['vmid'] for o in data['orphaned_configs'])} (remove unused files under /etc/guesthouse/proxmox/)")
    for title, items in (("Urgent:", data["urgent_issues"]), ("Warnings:", data["warnings"])):
        if items:
            print(f"\n{title}")
            for msg in items:
                print(f"  - {msg}")


def parse_args(argv):
    if len(argv) < 2:
        print("Usage: guesthouse-pve status [--urgent-only | --json]", file=sys.stderr)
        return None, 2
    mode = "summary"
    for arg in argv[2:]:
        if arg in ("-h", "--help"):
            print("Usage: guesthouse-pve status [--urgent-only | --json]")
            return None, 0
        if arg in ("--urgent-only", "--json"):
            if mode != "summary":
                print("guesthouse-pve status: --urgent-only and --json cannot be combined.", file=sys.stderr)
                return None, 2
            mode = "urgent" if arg == "--urgent-only" else "json"
        else:
            print(f"guesthouse-pve status: unknown option {arg}.", file=sys.stderr)
            return None, 2
    return mode, None


def main():
    mode, early = parse_args(sys.argv)
    if early is not None:
        return early
    packages = {name: inspect_package(name) for name in PACKAGES}
    protection = inspect_protection(packages["pve-qemu-kvm"])
    kernel, repository = inspect_kernel(), inspect_repository(sys.argv[1])
    vms, orphans, pmxcfs_available = inspect_vms()
    urgent, warnings = evaluate(packages, protection, kernel, repository, vms, orphans, pmxcfs_available)
    data = {
        "packages": packages, "protection": protection, "kernel": kernel, "repository": repository,
        "pmxcfs_available": pmxcfs_available, "vms": vms, "orphaned_configs": orphans,
        "urgent_issues": urgent, "warnings": warnings,
    }
    if mode == "json":
        print(json.dumps(data, indent=2))
    elif mode == "urgent":
        for msg in urgent:
            print(f"URGENT: {msg}")
    else:
        print_summary(data)
    return 1 if urgent else 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError) as error:
        print(f"guesthouse-pve status: local inventory unavailable ({type(error).__name__}).", file=sys.stderr)
        sys.exit(1)
