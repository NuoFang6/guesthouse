"""Read the local APT index, preview updates, or apply guarded Proxmox updates."""

from dataclasses import dataclass
import hashlib
import importlib.util
import os
from pathlib import Path
import re
import subprocess
import sys
from urllib.parse import urlsplit


ROOT = Path(os.environ.get("GUESTHOUSE_PVE_ROOT") or "/")
HERE = Path(__file__).resolve().parent
SHARE = "/usr/share/guesthouse-pve"
PACKAGE_DAEMON = "/usr/libexec/guesthouse/guesthouse-daemon"
HOME_DAEMON = ".local/lib/guesthouse/current/guesthouse-daemon"
SET = ("guesthouse", "guesthouse-pve", "pve-qemu-kvm")
VIRGL = "libvirglrenderer1"
# Match the native-context arguments and build suffixes recognized by guesthouse-pve-native.sh.
NATIVE_CONTEXT_ARGS = re.compile(
    r"""(?:^|[\s'"])name=opt/guesthouse/amd-mode,string=native(?:[,\s'"]|$)"""
    r"""|(?:^|[.,\s'"])(?:drm_native_context|property=drm_native_context,value)=(?:on|yes|true|1)(?:[,\s'"]|$)"""
)
PRIVATE_VIRGL = re.compile(r"\+virgl130(?:~test.*)?$")
SYSTEM_AMD_VIRGL = re.compile(r"\+virgl1(?:\+|$)")
APT = ("-o", "Dir::Cache::pkgcache=", "-o", "Dir::Cache::srcpkgcache=",
       "-o", "Debug::NoLocking=true")
VERSION = r"[0-9][A-Za-z0-9.+:~\-]*"
PKG = r"[a-z0-9][a-z0-9.+\-]*(?::[a-z0-9-]+)?"
# Prior official hook files (pre-#954 and #954..0.22.0) kept recognized across guesthouse-pve updates.
PRE_WRAPPER = "f5fcc632e968e2b07e2ac3342f3ece315257bb39567fa3b3e80a48667c07038f"
KNOWN_WRAPPERS = frozenset((
    "44efc499988482699257790eb8f7251176c326a723b2941bc9814f84f4748070",
))
KNOWN_COPIES = frozenset((
    PRE_WRAPPER,
    "363a674672d7d3fb813965f598a4bb5793b48934f50636e80be0a4fbb713f961",
))
KNOWN_HOME_ONLY_COPIES = frozenset((
    "3ff42d3d2ab6a1e676e1cba526535c334fe264bc0cfbf55a3c3623435c15391c",  # v0.13.0-v0.16.2
    "1873b50ed05df4125565636a3372b24be570e2fb52c7cd913fbfac228a32c218",  # v0.7.6-v0.12.0
    "392be7f01654568eb1cf086240ff0e9c21f0f56da5839d11932434c660338926",  # #823
))


def host(path):
    return ROOT / str(path).lstrip("/")


def hook_bytes(path):
    # A volume ID can point at an arbitrary snippet. Compare only regular, bounded files.
    try:
        if path and path.is_file():
            with path.open("rb") as stream:
                data = stream.read(1024 * 1024 + 1)
            if len(data) <= 1024 * 1024:
                return data
    except OSError:
        pass
    return b""


def read(path):
    try:
        if path.is_file():
            return path.read_text(errors="replace")
    except OSError:
        pass
    return ""


def run(*words):
    # Programs may include credentials, QEMU arguments or private paths in diagnostics.
    env = dict(os.environ, LC_ALL="C")
    return subprocess.run(words, stdin=subprocess.DEVNULL, capture_output=True,
                          text=True, errors="replace", env=env, check=False)


def source_label(uri):
    try:
        address = urlsplit(uri)
        if address.hostname == "pkg.ruxn.com" and address.path.rstrip("/") in ("/proxmox", "/guesthouse/apt"):
            return address.hostname + address.path.rstrip("/")
        if address.scheme in ("https", "http") and re.fullmatch(r"[a-zA-Z0-9.-]+", address.hostname or ""):
            return address.hostname
    except ValueError:
        pass
    return "other repository"


USAGE = (
    "Usage: guesthouse-pve update [--suite stable|testing] [--refresh] "
    "[--migrate-sources] [--unhold-qemu] [--yes] [--dry-run]"
)


@dataclass
class Options:
    dry_run: bool
    refresh: bool
    migrate_sources: bool
    unhold_qemu: bool
    yes: bool
    suite: str | None


@dataclass
class Package:
    version: str | None
    held: bool
    candidate: str | None
    complete: bool
    abbrev: str = ""
    in_repo: bool = False
    candidate_in_repo: bool = False


@dataclass
class VmInfo:
    vmid: str
    state: str
    current_gpupv: bool
    current_native: bool
    next_gpupv: bool
    next_native: bool
    hook: str
    hook_volume: str
    daemon: str
    daemon_user: str


def package(name, quiet=False):
    def out(text):
        if not quiet:
            print(text)

    state = run("dpkg-query", "-W", "-f=${db:Status-Abbrev}${Version}\\n", name)
    status = state.stdout.rstrip("\n")
    version = None
    held = False
    complete = True
    abbrev = ""
    if state.returncode == 1 and not status:
        installed = "not installed"
    elif state.returncode or not re.fullmatch(r"[a-zA-Z?]{2}[ A-Z]?\s*(?:" + VERSION + r")?", status):
        installed = "dpkg status unknown"
        complete = False
    elif status[1] in "nc":
        installed = "not installed"
        abbrev = status[:3].strip()
    else:
        abbrev = status[:3].strip()
        version = status[3:].strip()
        held = status[0] == "h"
        complete = status[1] == "i" and status[2:3] == " " and bool(version)
        installed = version if complete else f"incomplete dpkg state {abbrev} ({version or 'unknown version'})"

    policy = run("apt-cache", *APT, "policy", name)
    out(f"{name}: {installed}" + (" (held; excluded from update requests)" if held else ""))
    if policy.returncode:
        out("  APT could not read the local policy.")
        return Package(version, held, None, False, abbrev, False, False)
    candidate = None
    selected = None
    offered = set()
    seen_sources = set()
    priority = None
    for line in policy.stdout.splitlines():
        match = re.fullmatch(r"\s*Candidate:\s*(" + VERSION + ")", line)
        if match:
            candidate = match[1]
        entry = re.fullmatch(r"\s*(?:\*\*\*\s+)?(" + VERSION + r")\s+(-?\d+)\s*", line)
        if entry:
            selected = entry[1]
            priority = entry[2]
            continue
        index = re.fullmatch(r"\s*-?\d+\s+(\S+)\s+([\w./+-]+)(?:\s+\S+)?\s+Packages\s*", line, re.ASCII)
        if index and selected:
            offered.add(selected)
            source = (source_label(index[1]), index[2], priority)
            # Versions are in descending order. Also show the installed and candidate entries
            # if a newer version is available at the same source and priority.
            if source not in seen_sources or selected in (version, candidate):
                out(f"  {selected} from {source[0]} {source[1]} (APT pin priority {priority})")
            seen_sources.add(source)
        elif selected == version and line.strip().endswith(" /var/lib/dpkg/status"):
            out(f"  installed version priority {priority}")
    if candidate:
        where = "" if candidate in offered else " (no repository entry in the local index)"
        out(f"  APT candidate {candidate}{where}")
    else:
        out("  No APT candidate in the local index.")
    if name == "pve-qemu-kvm" and version and ("+virgl" in version or version not in offered):
        out("  Possible local/custom QEMU build. Check its GPU devices and virglrenderer support before replacing it.")
    return Package(version, held, candidate, complete and (not version or bool(candidate)),
                   abbrev, bool(version and version in offered), bool(candidate and candidate in offered))


def simulate_detailed(packages, targets=None, extra_args=(), allow_held=frozenset(), quiet=False):
    def out(text):
        if not quiet:
            print(text)

    if targets is None:
        targets = [name for name in SET if packages[name].version and not packages[name].held]
    if not targets:
        out("APT simulation: no installed, unheld packages to request.")
        return {}, [], False
    out("APT simulation (--no-remove --no-install-recommends), requested: " + ", ".join(targets))
    result = run("apt-get", "-s", *APT, "--no-remove", "--only-upgrade", "--no-install-recommends",
                 *extra_args, "install", *targets)
    changes = {}
    removed = []
    summary = None
    refused = False
    for line in result.stdout.splitlines():
        action = re.match(r"(Inst|Remv|Purg|Conf) (" + PKG + r")(?= |$)", line)
        if action:
            verb, pkg = action.groups()
            base = pkg.split(":")[0]
            target = re.search(r" \((" + VERSION + r")(?= |\))", line)
            out(f"  {verb} {pkg}" + (f" {target[1]}" if target else ""))
            if verb == "Inst":
                changes[pkg] = target[1] if target else None
            if verb in ("Remv", "Purg"):
                removed.append(base)
                refused = True
            if verb == "Inst" and base in packages and packages[base].held and base not in allow_held:
                refused = True
            if verb == "Inst" and not target:
                refused = True
        match = re.fullmatch(r"(\d+) upgraded, (\d+) newly installed, (?:(\d+) reinstalled, )?"
                             r"(?:(\d+) downgraded, )?(\d+) to remove and (\d+) not upgraded\.", line)
        if match:
            summary = [int(n or 0) for n in match.groups()]
            out("  " + line)
    if result.returncode or refused or summary is None or summary[4] or sum(summary[:4]) != len(changes):
        out(f"APT simulation failed or incomplete (exit {result.returncode}); no safe transaction confirmed.")
        return None, removed, False
    # A target may name its version, as name=version.
    for name in (target.split("=", 1)[0] for target in targets):
        p = packages.get(name)
        if p and p.candidate != p.version and name not in {pkg.split(":")[0] for pkg in changes}:
            out(f"  APT kept {name} at {p.version}; the simulation did not select candidate {p.candidate}.")
    return {pkg.split(":")[0]: version for pkg, version in changes.items()}, removed, bool(summary[3] > 0)


def simulate(packages):
    changes, _, _ = simulate_detailed(packages)
    return changes


def vm_settings(text):
    # pmxcfs appends a [PENDING] section and then named snapshots. Only pending changes
    # affect the next start. Snapshot args and hooks can refer to installations long gone.
    current, pending = {}, {}
    section = current
    for line in text.splitlines():
        if line.startswith("["):
            section = pending if line.rstrip().upper() in ("[PENDING]", "[PVE:PENDING]") else None
        elif section is not None and ": " in line:
            key, value = line.split(": ", 1)
            if key in ("args", "hookscript", "delete"):
                section[key] = value
    original = current.copy()
    for key in pending.pop("delete", "").split(","):
        current.pop(key.strip(), None)
    return original, current | pending


def daemon_kind(path):
    if path == PACKAGE_DAEMON:
        return "Debian package (guesthouse)"
    if re.search(r"/[.]local/lib/guesthouse/[^/]+/guesthouse-daemon$", path):
        return "home installation (separate from the guesthouse package)"
    return "custom path (package ownership unknown)"


def project_daemon(vmid, allow_package_fallback=True):
    conf = read(host(f"/etc/guesthouse/proxmox/{vmid}.conf"))
    fields = dict(line.split("=", 1) for line in conf.splitlines() if "=" in line)
    user = fields.get("user", "")
    if not re.fullmatch(r"[A-Za-z0-9_.][A-Za-z0-9_.-]*", user) or not fields.get("slot") or not fields.get("ram"):
        return "unknown", "unknown (project hook configuration missing or incomplete)"
    path = fields.get("daemon")
    if not path:
        # Match getent in the hook, including when a directory service supplies the login.
        passwd = (read(host("/etc/passwd")) if ROOT != Path("/") else run("getent", "passwd", user).stdout)
        home = next((f[5] for row in passwd.splitlines() if len(f := row.split(":")) == 7 and f[0] == user), "")
        if not home.startswith("/"):
            return "unknown", "unknown (hook user's home unavailable)"
        path = f"{home}/{HOME_DAEMON}"
        if allow_package_fallback and not os.access(host(path), os.X_OK) and os.access(host(PACKAGE_DAEMON), os.X_OK):
            path = PACKAGE_DAEMON
    if not re.fullmatch(r"/[A-Za-z0-9_./:-]+", path):
        return "unknown", "unknown (unsupported daemon path)"
    executable = host(path)
    if not executable.is_file() or not os.access(executable, os.X_OK):
        return "unknown", "unavailable (configured daemon is missing or not executable)"
    resolved = executable.resolve()
    if not resolved.is_relative_to(ROOT.resolve()):
        return "unknown", "unknown (daemon target outside the inventory root)"
    target = "/" + str(resolved.relative_to(ROOT.resolve()))
    if path == PACKAGE_DAEMON and target != PACKAGE_DAEMON:
        return "unknown", "custom/unknown (Debian daemon path redirects to another executable)"
    path = target
    if path == PACKAGE_DAEMON:
        ownership = run("dpkg-query", "-S", PACKAGE_DAEMON)
        if ownership.returncode or not re.fullmatch(r"guesthouse(?::[a-z0-9-]+)?: " + PACKAGE_DAEMON,
                                                    ownership.stdout.strip()):
            return "unknown", "custom/unknown (daemon at the Debian package path; owner unverified)"
    label = daemon_kind(path)
    if path == PACKAGE_DAEMON:
        return "package", label
    return ("home" if label.startswith("home ") else "unknown"), label


def custom_hint(vmid, hook):
    # Only follow a literal /etc/.../$vmid.env assignment actually sourced in the
    # snippet. A foreign shell program can override any declaration, even later.
    for variable, folder in re.findall(r"^([A-Za-z_]\w*)=(/etc/[\w./-]+/)\$(?:vmid|\{vmid\})\.env$", hook, re.M):
        if ".." in Path(folder).parts or not re.search(r'^\s*\.\s+"\$' + variable + r'"\s*$', hook, re.M):
            continue
        if not re.search(r'^[^#\n]*\$GH_DAEMON\b', hook, re.M):
            continue
        matches = re.findall(r"""^GH_DAEMON=(["']?)(/[\w./:-]+)\1(?:[ \t]+#[^\n]*)?$""",
                             read(host(f"{folder}{vmid}.env")), re.M)
        if len(matches) == 1:
            print("  Custom hook hint: its .env declares GH_DAEMON from a " + daemon_kind(matches[0][1]) +
                  ". Confirm its use in pre-start.")
        return


def project_daemon_user(vmid):
    conf = read(host(f"/etc/guesthouse/proxmox/{vmid}.conf"))
    fields = dict(line.split("=", 1) for line in conf.splitlines() if "=" in line)
    user = fields.get("user", "")
    return user if re.fullmatch(r"[A-Za-z0-9_.][A-Za-z0-9_.-]*", user) else ""


def snippet(vmid, volume, gpupv, quiet=False):
    def out(text):
        if not quiet:
            print(text)

    if not volume:
        out("  Hook: none configured.")
        if gpupv:
            out("  Next daemon: unknown; no hook is configured to start it.")
        return "none", "unknown"
    path = None
    if re.fullmatch(r"[A-Za-z][A-Za-z0-9_.-]*:snippets/[A-Za-z0-9_.-]+", volume):
        location = run("pvesm", "path", volume)
        absolute = location.stdout.strip()
        if not location.returncode and absolute.startswith("/") and "\n" not in absolute:
            path = Path(absolute)
            if not path.is_relative_to(ROOT):
                path = host(absolute)
    hook = hook_bytes(path)
    hook_sha = hashlib.sha256(hook).hexdigest() if hook else ""
    wrapper = (HERE / "hookscript-snippet.sh").read_bytes()
    full = (HERE / "hookscript.sh").read_bytes()
    allow_package_fallback = True
    if hook and (hook == wrapper or hook_sha in KNOWN_WRAPPERS):
        kind = "package"
        out("  Hook: package wrapper. guesthouse-pve supplies the hook it runs on the next Proxmox start.")
        installed_hook = host(SHARE + "/hookscript.sh")
        installed_bytes = hook_bytes(installed_hook)
        installed_sha = hashlib.sha256(installed_bytes).hexdigest() if installed_bytes else ""
        if not os.access(installed_hook, os.X_OK) or (installed_bytes != full and installed_sha not in KNOWN_COPIES):
            out("  Next daemon: unknown; package hook missing, not executable or different from this release.")
            return kind, "unknown"
    elif hook and (hook == full or hook_sha in KNOWN_COPIES or hook_sha in KNOWN_HOME_ONLY_COPIES):
        if hook_sha in KNOWN_HOME_ONLY_COPIES:
            allow_package_fallback = False
        if path.resolve() == host(SHARE + "/hookscript.sh").resolve():
            kind = "package"
            out("  Hook: link to the package hook; guesthouse-pve updates its target.")
        else:
            kind = "copy"
            out("  Hook: copied project snippet. guesthouse-pve updates leave the copy in place.")
    else:
        out("  Hook: custom or unverified snippet. Review its pre-start before the next start.")
        out("  Next daemon: unknown; package effects depend on the hook.")
        if not quiet:
            custom_hint(vmid, hook.decode(errors="replace"))
        return "unknown", "unknown"
    if not os.access(path, os.X_OK):
        out("  Next daemon: unknown; snippet is not executable.")
        return kind, "unknown"
    source, detail = project_daemon(vmid, allow_package_fallback=allow_package_fallback)
    out("  Next daemon: " + detail + ".")
    return kind, source


def gpu_devices(config):
    args = config.get("args", "")
    return (re.search(r"(?:^|\s)-device\s+gpupv-[\w-]+(?:,|\s|$)", args),
            NATIVE_CONTEXT_ARGS.search(args))


def active_daemon(vmid):
    # A pidfile or a configured daemon is not proof of which image is running.
    # Read only processes in the per-VM daemon unit, and verify membership again after readlink.
    group = f"/system.slice/guesthouse-daemon-{vmid}.service"
    for pid in read(host("/sys/fs/cgroup" + group + "/cgroup.procs")).split():
        if not re.fullmatch("[0-9]+", pid):
            continue
        try:
            exe = os.readlink(host(f"/proc/{pid}/exe")).removesuffix(" (deleted)")
        except OSError:
            continue
        if exe.endswith("/guesthouse-daemon") and "0::" + group in read(host(f"/proc/{pid}/cgroup")).splitlines():
            return daemon_kind(exe) + " (observed executable path; version unknown)"
    return "unknown (no verified daemon executable in the VM's unit)"


def effects(changes, packages, gpupv, native, hook, daemon, state):
    if changes is None:
        print("  Package effects and need for a new start: unknown (incomplete APT simulation).")
        return
    qemu = "pve-qemu-kvm"
    affected = False
    uncertain = False
    if qemu in changes:
        print(f"  This plan replaces QEMU with {changes[qemu]} for the next Proxmox start.")
        if gpupv and "+gpupv" not in changes[qemu]:
            print("  The selected QEMU has no GPU-PV version marker; check its devices before starting this VM.")
        affected = True
    else:
        why = " (held)" if packages[qemu].held else ""
        print(f"  This plan keeps the installed QEMU{why}." if packages[qemu].version else
              "  No installed pve-qemu-kvm in this plan.")
    if native:
        target = changes.get(qemu, packages[qemu].version) or ""
        private_virgl = PRIVATE_VIRGL.search(target)
        if qemu in changes and not (private_virgl or SYSTEM_AMD_VIRGL.search(target)):
            print("  Warning: replacement QEMU lacks a known AMD native context build marker.")
        if private_virgl:
            print("  The selected QEMU uses its private virglrenderer, which is updated with the QEMU package.")
        elif VIRGL in changes:
            print(f"  This plan replaces virglrenderer with {changes[VIRGL]} for the next start.")
            affected = True
        else:
            why = " (held)" if packages[VIRGL].held else ""
            print(f"  This plan leaves virglrenderer in place{why}.")
    if "guesthouse" in changes and (gpupv or hook != "none"):
        if daemon == "package":
            print(f"  This plan updates the configured package daemon to guesthouse {changes['guesthouse']}.")
            affected = True
        elif daemon == "home":
            print("  This guesthouse update leaves the configured home daemon in place.")
        else:
            print("  Effect of the guesthouse update on the daemon: unknown.")
            uncertain = True
    if "guesthouse-pve" in changes:
        if hook == "package":
            print(f"  This plan updates the hook used by this VM to guesthouse-pve {changes['guesthouse-pve']}.")
            affected = True
        elif hook == "copy":
            print("  This guesthouse-pve update leaves the VM's copied hook in place.")
        elif hook == "unknown":
            print("  Effect of the guesthouse-pve update on the custom hook: unknown.")
            uncertain = True
    if affected:
        if state == "running" or state == "paused":
            print("  Running processes keep their images. To use the replacements, schedule a controlled Proxmox stop/start.")
        else:
            print("  Check these replacements before the next controlled Proxmox start.")
    elif uncertain:
        print("  Need for a controlled Proxmox stop/start: unknown; inspect the hook first.")
    else:
        print("  No restart required by this package plan for the identified GPU components.")


def vm_state(vmid):
    status = run("qm", "status", vmid)
    state = status.stdout.strip().removeprefix("status: ")
    return state if not status.returncode and state in ("running", "stopped", "paused") else "unknown"


def report_vms(changes, packages):
    directory = host("/etc/pve/qemu-server")
    if not directory.is_dir():
        print("VM inventory unavailable: the local Proxmox VM configuration directory is missing.")
        return False
    found = False
    for conf in sorted(directory.iterdir()):
        if not re.fullmatch(r"[0-9]+\.conf", conf.name):
            continue
        vmid = conf.stem
        current, config = vm_settings(conf.read_text(errors="replace"))
        gpupv, native = gpu_devices(config)
        if not (gpupv or native or any(gpu_devices(current))):
            continue
        found = True
        state = vm_state(vmid)
        print(f"VM {vmid}: {state}")
        if state != "stopped":
            print("  Active QEMU version unknown. A running VM keeps its loaded QEMU.")
            if gpupv or gpu_devices(current)[0]:
                print("  Active daemon: " + active_daemon(vmid) + ".")
        if not (gpupv or native):
            print("  Pending configuration removes GPU devices at the next start.")
        if gpupv:
            print("  Next controlled Proxmox start uses the installed QEMU; verify its GPU-PV devices first.")
        if native:
            print("  Linux native context uses QEMU and virglrenderer directly, without a GPU-PV daemon.")
            print("  Before the next controlled start verify native context in the QEMU build and matching renderer.")
        hook, daemon = snippet(vmid, config.get("hookscript"), gpupv)
        effects(changes, packages, gpupv, native, hook, daemon, state)
    if not found:
        print("No local VMs configured for GPU-PV or native context at their next start.")
    return True


def classify_vm_effect(changes, packages, gpupv, native, hook, daemon):
    if changes is None:
        return False, True
    affected = "pve-qemu-kvm" in changes
    uncertain = False
    if native and not PRIVATE_VIRGL.search(changes.get("pve-qemu-kvm", packages["pve-qemu-kvm"].version) or ""):
        affected = affected or (VIRGL in changes)
    if "guesthouse" in changes and (gpupv or hook != "none"):
        affected = affected or (daemon == "package")
        uncertain = uncertain or (daemon not in ("package", "home"))
    if "guesthouse-pve" in changes:
        affected = affected or (hook == "package")
        uncertain = uncertain or (hook == "unknown")
    return affected, uncertain


def collect_vms():
    directory = host("/etc/pve/qemu-server")
    if not directory.is_dir():
        return None
    vms = []
    for conf in sorted(directory.iterdir()):
        if not re.fullmatch(r"[0-9]+\.conf", conf.name):
            continue
        vmid = conf.stem
        current, config = vm_settings(conf.read_text(errors="replace"))
        cur_gpupv, cur_native = gpu_devices(current)
        nxt_gpupv, nxt_native = gpu_devices(config)
        if not (cur_gpupv or cur_native or nxt_gpupv or nxt_native):
            continue
        volume = config.get("hookscript", "")
        hook, daemon = snippet(vmid, volume, bool(nxt_gpupv), quiet=True)
        vms.append(VmInfo(
            vmid, vm_state(vmid), bool(cur_gpupv), bool(cur_native),
            bool(nxt_gpupv), bool(nxt_native), hook, volume, daemon, project_daemon_user(vmid),
        ))
    return vms


def parse_args(argv):
    flags = {"--dry-run": False, "--refresh": False, "--migrate-sources": False,
             "--unhold-qemu": False, "--yes": False}
    suite, i = None, 0
    while i < len(argv):
        arg = argv[i]
        if arg in flags:
            flags[arg] = True
        elif arg == "--suite":
            if i + 1 >= len(argv) or argv[i + 1] not in ("stable", "testing"):
                print("--suite takes stable or testing.", file=sys.stderr)
                return None, 2
            suite, i = argv[i + 1], i + 1
        elif arg in ("-h", "--help"):
            print(USAGE)
            return None, 0
        else:
            print(f"Unsupported option: {arg}. {USAGE}", file=sys.stderr)
            return None, 2
        i += 1
    if flags["--dry-run"] and flags["--yes"]:
        print("Unsupported option combination: --yes cannot be used with --dry-run.", file=sys.stderr)
        return None, 2
    return Options(flags["--dry-run"], flags["--refresh"], flags["--migrate-sources"],
                   flags["--unhold-qemu"], flags["--yes"], suite), None


def load_apply():
    spec = importlib.util.spec_from_file_location("guesthouse_pve_update_apply",
                                                  HERE / "guesthouse-pve-update-apply.py")
    if spec is None or spec.loader is None:
        raise OSError("apply module unavailable")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def run_preview(proxmox_sources):
    print("Read-only update plan from the local APT index.")
    suites = {suite for line in proxmox_sources.splitlines() for suite in line.split()[1:] if suite in ("stable", "testing")}
    print("Configured pkg.ruxn.com/proxmox suite: " + (", ".join(sorted(suites)) or "none identified"))
    packages = {name: package(name) for name in (*SET, VIRGL)}
    missing = [name for name in SET if not packages[name].version]
    if missing:
        print("Incomplete package set; missing or unverified: " + ", ".join(missing) + ".")
    if all(info.complete for info in packages.values()):
        changes = simulate(packages)
    else:
        print("APT simulation incomplete: resolve the package state or missing candidate above first.")
        changes = None
    return 0 if report_vms(changes, packages) and changes is not None else 1


def main():
    opts, early_exit = parse_args(sys.argv[2:])
    if early_exit is not None:
        return early_exit
    if opts.dry_run and not (opts.migrate_sources or opts.unhold_qemu or opts.suite):
        if opts.refresh:
            apply_mod = load_apply()
            if not apply_mod.refresh_for_dry_run(sys.modules[__name__]):
                return 1
        return run_preview(sys.argv[1])
    apply_mod = load_apply()
    return apply_mod.run_apply(sys.modules[__name__], sys.argv[1], opts)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError) as error:
        # A failed read can contain private paths. Do not copy its diagnostic to the report.
        print(f"Update preview incomplete: local inventory unavailable ({type(error).__name__}).", file=sys.stderr)
        sys.exit(1)
