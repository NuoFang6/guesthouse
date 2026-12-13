"""Read the local APT index and the VM settings that affect the next Proxmox start."""

from dataclasses import dataclass
import hashlib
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
# The full hook before the package wrapper (#954); only its header changed in #954.
PRE_WRAPPER = "f5fcc632e968e2b07e2ac3342f3ece315257bb39567fa3b3e80a48667c07038f"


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
    return subprocess.run(words, stdin=subprocess.DEVNULL, capture_output=True,
                          text=True, errors="replace", check=False)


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


@dataclass
class Package:
    version: str | None
    held: bool
    candidate: str | None
    complete: bool


def package(name):
    state = run("dpkg-query", "-W", "-f=${db:Status-Abbrev}${Version}\\n", name)
    status = state.stdout.rstrip("\n")
    version = None
    held = False
    complete = True
    if state.returncode == 1 and not status:
        installed = "not installed"
    elif state.returncode or not re.fullmatch(r"[a-zA-Z?]{2}[ A-Z]?\s*(?:" + VERSION + r")?", status):
        installed = "dpkg status unknown"
        complete = False
    elif status[1] in "nc":
        installed = "not installed"
    else:
        version = status[3:].strip()
        held = status[0] == "h"
        complete = status[1] == "i" and status[2:3] == " " and bool(version)
        installed = version if complete else f"incomplete dpkg state {status[:3].strip()} ({version or 'unknown version'})"

    policy = run("apt-cache", *APT, "policy", name)
    print(f"{name}: {installed}" + (" (held; excluded from update requests)" if held else ""))
    if policy.returncode:
        print("  APT could not read the local policy.")
        return Package(version, held, None, False)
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
                print(f"  {selected} from {source[0]} {source[1]} (APT pin priority {priority})")
            seen_sources.add(source)
        elif selected == version and line.strip().endswith(" /var/lib/dpkg/status"):
            print(f"  installed version priority {priority}")
    if candidate:
        where = "" if candidate in offered else " (no repository entry in the local index)"
        print(f"  APT candidate {candidate}{where}")
    else:
        print("  No APT candidate in the local index.")
    if name == "pve-qemu-kvm" and version and ("+virgl" in version or version not in offered):
        print("  Possible local/custom QEMU build. Check its GPU devices and virglrenderer support before replacing it.")
    return Package(version, held, candidate, complete and (not version or bool(candidate)))


def simulate(packages):
    targets = [name for name in SET if packages[name].version and not packages[name].held]
    if not targets:
        print("APT simulation: no installed, unheld packages to request.")
        return {}
    print("APT simulation (--no-remove), requested: " + ", ".join(targets))
    result = run("apt-get", "-s", *APT, "--no-remove", "--only-upgrade", "install", *targets)
    changes = {}
    summary = None
    refused = False
    for line in result.stdout.splitlines():
        action = re.match(r"(Inst|Remv|Purg|Conf) (" + PKG + r")(?= |$)", line)
        if action:
            verb, pkg = action.groups()
            base = pkg.split(":")[0]
            target = re.search(r" \((" + VERSION + r")(?= |\))", line)
            print(f"  {verb} {pkg}" + (f" {target[1]}" if target else ""))
            if verb == "Inst":
                changes[pkg] = target[1] if target else None
            if verb in ("Remv", "Purg") or (verb == "Inst" and base in packages and packages[base].held):
                refused = True
            if verb == "Inst" and not target:
                refused = True
        match = re.fullmatch(r"(\d+) upgraded, (\d+) newly installed, (?:(\d+) reinstalled, )?"
                             r"(?:(\d+) downgraded, )?(\d+) to remove and (\d+) not upgraded\.", line)
        if match:
            summary = [int(n or 0) for n in match.groups()]
            print("  " + line)
    if result.returncode or refused or summary is None or summary[4] or sum(summary[:4]) != len(changes):
        print(f"APT simulation failed or incomplete (exit {result.returncode}); no safe transaction confirmed.")
        return None
    for name in targets:
        p = packages[name]
        if p.candidate != p.version and name not in {pkg.split(":")[0] for pkg in changes}:
            print(f"  APT kept {name} at {p.version}; the simulation did not select candidate {p.candidate}.")
    return {pkg.split(":")[0]: version for pkg, version in changes.items()}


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


def project_daemon(vmid):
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
        if not os.access(host(path), os.X_OK) and os.access(host(PACKAGE_DAEMON), os.X_OK):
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


def snippet(vmid, volume, gpupv):
    if not volume:
        print("  Hook: none configured.")
        if gpupv:
            print("  Next daemon: unknown; no hook is configured to start it.")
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
    wrapper = (HERE / "hookscript-snippet.sh").read_bytes()
    full = (HERE / "hookscript.sh").read_bytes()
    if hook and hook == wrapper:
        kind = "package"
        print("  Hook: package wrapper. guesthouse-pve supplies the hook it runs on the next Proxmox start.")
        installed_hook = host(SHARE + "/hookscript.sh")
        if not os.access(installed_hook, os.X_OK) or hook_bytes(installed_hook) != full:
            print("  Next daemon: unknown; package hook missing, not executable or different from this release.")
            return kind, "unknown"
    elif hook and (hook == full or hashlib.sha256(hook).hexdigest() == PRE_WRAPPER):
        if path.resolve() == host(SHARE + "/hookscript.sh").resolve():
            kind = "package"
            print("  Hook: link to the package hook; guesthouse-pve updates its target.")
        else:
            kind = "copy"
            print("  Hook: copied project snippet. guesthouse-pve updates leave the copy in place.")
    else:
        print("  Hook: custom or unverified snippet. Review its pre-start before the next start.")
        print("  Next daemon: unknown; package effects depend on the hook.")
        custom_hint(vmid, hook.decode(errors="replace"))
        return "unknown", "unknown"
    if not os.access(path, os.X_OK):
        print("  Next daemon: unknown; snippet is not executable.")
        return kind, "unknown"
    source, detail = project_daemon(vmid)
    print("  Next daemon: " + detail + ".")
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
        status = run("qm", "status", vmid)
        state = status.stdout.strip().removeprefix("status: ")
        state = state if not status.returncode and state in ("running", "stopped", "paused") else "unknown"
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


def main():
    if sys.argv[2:] != ["--dry-run"]:
        print("Usage: guesthouse-pve update --dry-run (only this option is supported).", file=sys.stderr)
        return 2
    print("Read-only update plan from the local APT index.")
    suites = {suite for line in sys.argv[1].splitlines() for suite in line.split()[1:] if suite in ("stable", "testing")}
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


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError) as error:
        # A failed read can contain private paths. Do not copy its diagnostic to the report.
        print(f"Update preview incomplete: local inventory unavailable ({type(error).__name__}).", file=sys.stderr)
        sys.exit(1)
