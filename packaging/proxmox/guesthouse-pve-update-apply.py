"""Guarded Proxmox VE package update execution for guesthouse-pve update."""

from dataclasses import dataclass
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time


PROXMOX_REPO = "https://pkg.ruxn.com/proxmox"
PROXMOX_REPO_RE = re.compile(r"pkg\.ruxn\.com/proxmox(?:/|$|\s)")
OWN_REPO_RE = re.compile(r"pkg\.ruxn\.com/guesthouse/apt(?:/|$|\s)")
GPUPV_SOURCES = "/etc/apt/sources.list.d/guesthouse-gpupv.sources"
OWN_SOURCES = "/etc/apt/sources.list.d/guesthouse.sources"
PKG_KEYRING = "/etc/apt/keyrings/ruxn-pkg.gpg"
PIN = "/etc/apt/preferences.d/guesthouse-gpupv"
HOST_LOG = "/var/log/guesthouse-pve.log"
QEMU_PIN_TEXT = (
    "Package: pve-qemu-kvm\n"
    "Pin: release o=ruxn labs,l=Guesthouse GPU-PV pve-qemu-kvm\n"
    "Pin-Priority: 1001\n\n"
    "Package: pve-qemu-kvm\n"
    "Pin: release o=Proxmox\n"
    "Pin-Priority: -1\n"
)
QEMU_DEVICES = ("vmbus-bridge", "hv-timesync", "gpupv-global", "gpupv-vgpu", "gpupv-render")
QEMU_OWNER_DEVICES = ("gpupv-global", "gpupv-vgpu")


@dataclass
class Step:
    name: str
    what: str
    undo: str


def err(msg):
    print(msg, file=sys.stderr)
    return 1


def sources_text(suite):
    return (
        f"Types: deb\nURIs: {PROXMOX_REPO}\nSuites: {suite}\n"
        f"Components: main\nSigned-By: {PKG_KEYRING}\n"
    )


def has_tty():
    if not (sys.stdin.isatty() or sys.stdout.isatty()):
        return False
    try:
        fd = os.open("/dev/tty", os.O_RDONLY)
        os.close(fd)
        return True
    except OSError:
        return False


def log_line(core, message):
    path = core.host(HOST_LOG)
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as stream:
        stream.write(f"{time.strftime('%Y-%m-%d %H:%M:%S')} {message}\n")


def backup_path(core, rel_path):
    candidate = f"{rel_path}.guesthouse-pve.save"
    if core.host(candidate).exists():
        candidate = f"{rel_path}.guesthouse-pve.{time.strftime('%Y%m%d%H%M%S')}.save"
    return candidate


def atomic_write(path, content, mode=0o644):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = Path(f"{path}.new")
    try:
        tmp.write_text(content, encoding="utf-8")
        os.chmod(tmp, mode)
        os.replace(tmp, path)
    except OSError:
        tmp.unlink(missing_ok=True)
        raise


def scan_sources(core, pattern):
    entries = []
    sources_dir = core.host("/etc/apt/sources.list.d")
    list_files = [core.host("/etc/apt/sources.list")]
    if sources_dir.is_dir():
        list_files.extend(sorted(sources_dir.glob("*.list")))
    for path in list_files:
        if not path.is_file():
            continue
        rel = "/" + str(path.relative_to(core.ROOT))
        for line in core.read(path).splitlines():
            match = re.match(r"^\s*deb\s+(?:\[[^\]]*\]\s+)?(\S+)\s+(\S+)", line)
            if match and pattern.search(match[1]):
                entries.append((rel, match[2]))
    if sources_dir.is_dir():
        for path in sorted(sources_dir.glob("*.sources")):
            if not path.is_file():
                continue
            rel = "/" + str(path.relative_to(core.ROOT))
            for stanza in re.split(r"\n[ \t]*\n", core.read(path)):
                fields = {}
                for line in stanza.splitlines():
                    if line.strip() and not line.lstrip().startswith("#") and ":" in line:
                        key, value = line.split(":", 1)
                        fields[key.strip().lower()] = value.strip()
                uris = fields.get("uris", "")
                if uris and fields.get("enabled", "").lower() != "no" and pattern.search(uris):
                    entries.append((rel, fields.get("suites", "")))
    return entries


def enabled_files(core, pattern):
    return list(dict.fromkeys(rel for rel, _ in scan_sources(core, pattern)))


def only_own_sources(core, path):
    found = False
    for stanza in re.split(r"\n[ \t]*\n", core.read(path)):
        lines = [line for line in stanza.splitlines() if line.strip() and not line.lstrip().startswith("#")]
        if not lines:
            continue
        found = True
        uris = [u for line in lines if ":" in line and line.split(":", 1)[0].strip().lower() == "uris"
                for u in line.split(":", 1)[1].split()]
        if not uris or not all(OWN_REPO_RE.search(uri) for uri in uris):
            return False
    return found


def check_root():
    if not os.environ.get("GUESTHOUSE_PVE_ROOT") and os.geteuid() != 0:
        err("guesthouse-pve update runs as root on the Proxmox VE host.")
        return False
    return True


def check_guards(core):
    if not check_root():
        return False
    try:
        pve = core.run("pveversion")
    except FileNotFoundError:
        return not err("There is no pveversion, so this is not a Proxmox VE host.")
    match = re.search(r"pve-manager/([^/ \n]+)", pve.stdout)
    if pve.returncode or not match or not match[1].startswith("9."):
        got = match[1] if match else "unknown"
        return not err(f"This host runs Proxmox VE {got}; Guesthouse requires Proxmox VE 9.")
    if not core.host("/etc/pve/.version").exists():
        return not err("/etc/pve is unavailable; start pve-cluster first.")
    try:
        arch = core.run("dpkg", "--print-architecture")
    except FileNotFoundError:
        return not err("dpkg is unavailable on this host.")
    got_arch = arch.stdout.strip()
    if arch.returncode or got_arch != "amd64":
        return not err(f"This host architecture is {got_arch or 'unknown'}; Guesthouse packages require amd64.")
    if core.host("/etc/pve/corosync.conf").exists():
        return not err("This host is in a Proxmox cluster; update refuses cluster hosts.")
    if any(line.startswith("vm:") for line in core.read(core.host("/etc/pve/ha/resources.cfg")).splitlines()):
        return not err("HA manages VMs on this host; update refuses HA-managed hosts.")
    audit = core.run("dpkg", "--audit")
    if audit.returncode or audit.stdout.strip():
        return not err("dpkg --audit reports unfinished packages. Run 'dpkg --configure -a' and 'dpkg --audit' first.")
    for name in core.SET:
        state = core.run("dpkg-query", "-W", "-f=${db:Status-Abbrev}${Version}\\n", name)
        status = state.stdout.rstrip("\n")
        if state.returncode == 0 and len(status) >= 2:
            if status[1] in "UHFWt" or (status[1] == "i" and len(status) >= 3 and status[2] != " "):
                return not err(f"{name} is half installed (dpkg state {status[:3].strip()}). "
                               "Run 'dpkg --configure -a' and 'dpkg --audit' first.")
    if not core.host("/etc/pve/qemu-server").is_dir():
        return not err("Cannot read /etc/pve/qemu-server; refusing to change packages without checking local VMs.")
    return True


def refresh_proxmox_index(core, explicit=False):
    proxmox_files = enabled_files(core, PROXMOX_REPO_RE)
    if GPUPV_SOURCES in proxmox_files:
        others = [name for name in proxmox_files if name != GPUPV_SOURCES]
        if others:
            print(f"Warning: other files also name pkg.ruxn.com/proxmox ({', '.join(others)}). "
                  f"Refreshing {GPUPV_SOURCES} alone.")
        rel_target = GPUPV_SOURCES
    elif len(proxmox_files) == 1:
        rel_target = proxmox_files[0]
        print(f"Refreshing pkg.ruxn.com/proxmox index from {rel_target}.")
    elif len(proxmox_files) > 1:
        return not err(f"Multiple APT files name pkg.ruxn.com/proxmox ({', '.join(proxmox_files)}). "
                       "Keep one source file and run update again.")
    else:
        msg = (f"{GPUPV_SOURCES} exists, but pkg.ruxn.com/proxmox is disabled or not named in it."
               if core.host(GPUPV_SOURCES).is_file()
               else f"No enabled APT source names pkg.ruxn.com/proxmox (expected {GPUPV_SOURCES}).")
        if explicit:
            return not err(msg)
        print(f"Warning: {msg} Skipping targeted index refresh.")
        return True
    result = core.run(
        "apt-get", "update",
        "-o", f"Dir::Etc::SourceList={core.host(rel_target)}",
        "-o", "Dir::Etc::SourceParts=-",
        "-o", "APT::Get::List-Cleanup=0",
    )
    if result.returncode:
        return not err(f"Targeted apt-get update failed for {rel_target} (exit {result.returncode}).")
    print(f"Refreshed APT index for {rel_target}.")
    return True


def refresh_for_dry_run(core):
    return check_root() and refresh_proxmox_index(core, explicit=True)


def check_suite_index(core, suite):
    url = f"{PROXMOX_REPO}/dists/{suite}/main/binary-amd64/Packages"
    try:
        res = core.run("curl", "-fsSL", "--proto", "=https", "--max-time", "30", url)
    except FileNotFoundError:
        return "curl is unavailable; cannot verify the target suite index."
    if res.returncode == 22:
        return f"pkg.ruxn.com/proxmox has no {suite} suite yet. Nothing was changed."
    if res.returncode:
        return f"pkg.ruxn.com/proxmox could not be reached to check {suite}. Is the host online? Nothing was changed."
    if not (set(re.findall(r"^Package:\s*(\S+)\s*$", res.stdout, re.M)) & set(core.SET)):
        return f"pkg.ruxn.com/proxmox's {suite} suite has no Guesthouse packages yet. Nothing was changed."
    return None


def check_simulation_safety(changes, removed, vms, core):
    if removed:
        return f"Refusing update: APT would remove or purge packages ({', '.join(dict.fromkeys(removed))}). Nothing was changed."
    if changes is None:
        return "Refusing update: APT simulation failed or was incomplete. Nothing was changed."
    if "qemu-utils" in changes:
        return ("Refusing update: APT would install qemu-utils, which conflicts with Proxmox VE's "
                "pve-qemu-kvm. Nothing was changed.")
    if "pve-qemu-kvm" in changes:
        new_qemu = changes["pve-qemu-kvm"]
        gpupv_ids = [vm.vmid for vm in vms if vm.current_gpupv or vm.next_gpupv]
        native_ids = [vm.vmid for vm in vms if vm.current_native or vm.next_native]
        if gpupv_ids and "+gpupv" not in new_qemu:
            return (f"Refusing update: APT selected pve-qemu-kvm {new_qemu} without +gpupv while "
                    f"GPU-PV VMs ({', '.join(gpupv_ids)}) are configured. Check {PIN}.")
        if native_ids and not (core.PRIVATE_VIRGL.search(new_qemu) or core.SYSTEM_AMD_VIRGL.search(new_qemu)):
            return (f"Refusing update: APT selected pve-qemu-kvm {new_qemu} without +virgl130 or +virgl1 "
                    f"while AMD native context VMs ({', '.join(native_ids)}) are configured.")
    return None


def post_check_qemu(core):
    qemu = str(core.host("/usr/bin/qemu-system-x86_64"))
    try:
        listed = core.run(qemu, "-device", "help")
    except OSError:
        return ["/usr/bin/qemu-system-x86_64 could not be executed"]
    if listed.returncode or 'name "' not in listed.stdout:
        return [f"/usr/bin/qemu-system-x86_64 -device help failed (exit {listed.returncode})"]
    missing = [dev for dev in QEMU_DEVICES if f'name "{dev}"' not in listed.stdout]
    if missing:
        return missing
    for dev in QEMU_OWNER_DEVICES:
        props = core.run(qemu, "-device", f"{dev},help")
        if props.returncode or not re.search(r"^\s*owner=", props.stdout, re.M):
            missing.append(f"owner= on {dev}")
    return missing


def stale_running_daemons(core, vms):
    stale = []
    for vm in vms:
        if vm.state not in ("running", "paused") or not (vm.current_gpupv or vm.next_gpupv):
            continue
        group = f"/system.slice/guesthouse-daemon-{vm.vmid}.service"
        for pid in core.read(core.host("/sys/fs/cgroup" + group + "/cgroup.procs")).split():
            if not re.fullmatch(r"[0-9]+", pid):
                continue
            try:
                if os.readlink(core.host(f"/proc/{pid}/exe")).endswith("/guesthouse-daemon (deleted)"):
                    stale.append(vm)
                    break
            except OSError:
                continue
    return stale


def stale_running_qemu(core, vms):
    stale = []
    for vm in vms:
        if vm.state not in ("running", "paused"):
            continue
        pid = core.read(core.host(f"/run/qemu-server/{vm.vmid}.pid")).strip()
        if not re.fullmatch(r"[0-9]+", pid):
            continue
        try:
            if os.readlink(core.host(f"/proc/{pid}/exe")).endswith(" (deleted)"):
                stale.append(vm)
        except OSError:
            continue
    return stale


def format_changes(core, changes, packages, downgraded):
    items = []
    for pkg, ver in changes.items():
        old = packages[pkg].version if pkg in packages else None
        if old:
            is_down = (
                downgraded
                and core.run("dpkg", "--compare-versions", ver, "lt", old).returncode == 0
            )
            items.append(f"{pkg} {old} -> {ver}" + (" (downgrade)" if is_down else ""))
        else:
            items.append(f"{pkg} {ver}")
    return ", ".join(items)


def upgrade_undo(changes, packages, core):
    downgrades, local_only = [], []
    for name in core.SET:
        if name in changes and packages[name].version:
            (downgrades if packages[name].in_repo else local_only).append(
                f"{name}={packages[name].version}" if packages[name].in_repo else f"{name} {packages[name].version}"
            )
    parts = []
    if downgrades:
        parts.append("apt-get install --allow-downgrades " + " ".join(downgrades))
    if local_only:
        parts.append("reinstall the previous local .deb for " + ", ".join(local_only))
    return "; ".join(parts) or "reinstall the previous package versions"


def confirm_tty(prompt="Go ahead? Type yes: "):
    sys.stdout.write(prompt)
    sys.stdout.flush()
    try:
        with open("/dev/tty", "r", encoding="utf-8", errors="replace") as tty:
            answer = tty.readline().strip()
    except OSError:
        return False
    return answer in ("y", "Y", "yes", "Yes", "YES")


def refresh_hint(vm):
    user = vm.daemon_user or "USER"
    return f"/usr/share/guesthouse-pve/setup-vm.sh --user {user} {vm.vmid} MACHINE"


def print_vm_checklist(core, vms, changes, packages):
    printed = False

    def ensure_header():
        nonlocal printed
        if not printed:
            print("\nPost-update VM checklist (no VMs were stopped or restarted):")
            printed = True

    for vm in vms:
        affected, uncertain = core.classify_vm_effect(
            changes, packages, vm.next_gpupv, vm.next_native, vm.hook, vm.daemon
        )
        can_refresh = vm.next_gpupv and core.host(f"/etc/guesthouse/proxmox/{vm.vmid}.conf").is_file()
        if affected or uncertain:
            ensure_header()
            if vm.state in ("running", "paused"):
                print(f"VM {vm.vmid} ({vm.state}): affected by updated packages. Schedule a maintenance window:")
                print(f"  qm shutdown {vm.vmid}")
                print(f"  # wait until 'qm status {vm.vmid}' reports 'status: stopped'")
                if vm.hook == "copy" and can_refresh:
                    print(f"  {refresh_hint(vm)}   # to switch to the package wrapper")
                print(f"  qm start {vm.vmid}")
            else:
                print(f"VM {vm.vmid} ({vm.state}): updated packages take effect at the next start:")
                if can_refresh:
                    print(f"  {refresh_hint(vm)}   # if GPU args or hookscript changed")
                print(f"  qm start {vm.vmid}")
        elif vm.hook == "copy" and "guesthouse-pve" in changes and can_refresh:
            ensure_header()
            print(f"VM {vm.vmid} ({vm.state}): uses a copied hookscript; run "
                  f"'{refresh_hint(vm)}' while stopped to switch to the package wrapper.")
        if vm.daemon == "home" and "guesthouse" in changes:
            ensure_header()
            print(f"VM {vm.vmid} ({vm.state}): uses a home installation; APT did not update "
                  "~/.local/lib/guesthouse/current/guesthouse-daemon.")


def rehold_qemu(core):
    if core.run("apt-mark", "hold", "pve-qemu-kvm").returncode:
        raise OSError("apt-mark hold failed")


def safe_log(core, message):
    try:
        log_line(core, message)
    except OSError:
        pass


def rollback_steps(core, rollbacks, refresh_needed):
    """Puts back the steps that ran, last first. True when each went back."""
    print("\nRolling back earlier steps in reverse order:")
    all_back = True
    for name, undo_fn in reversed(rollbacks):
        try:
            undo_fn()
            safe_log(core, f"update: {name}: rolled back")
            print(f"  Rolled back {name}.")
        except OSError as error:
            all_back = False
            safe_log(core, f"update: {name}: rollback failed ({type(error).__name__})")
            err(f"  Rollback of {name} failed; undo manually from {HOST_LOG}.")
    if refresh_needed:
        refresh_proxmox_index(core, explicit=False)
    return all_back


def upgrade_after_changes(core, changes, packages, downgraded, targets, qemu_left_out, refresh):
    """The upgrade step when the sources, the pin or a hold change first. The index before them can't say
    what apt takes after them, so the plan is simulated, shown and asked for again once they've changed."""
    if changes:
        now = ("From the index as it is now, before those changes, APT's plan is: "
               f"{format_changes(core, changes, packages, downgraded)}.")
    else:
        now = "From the index as it is now, before those changes, APT changes none of them."
    if qemu_left_out:
        now += " pve-qemu-kvm is left out of that, as it stays held until the step above."
    again = "apt-get update of pkg.ruxn.com/proxmox's source alone, then " if refresh else ""
    return (f"Then {again}simulate the upgrade of {', '.join(targets)} again, show APT's new plan with each "
            f"version and any downgrade, and ask again before installing exactly those versions. {now}")


def confirm_after_changes(core, opts, changes, packages, downgraded, undo):
    """APT's plan once the sources, the pin or a hold have changed, and the question again before it runs."""
    print(f"\nAPT's plan now, after the changes above: {format_changes(core, changes, packages, downgraded)}.")
    print(f"It installs exactly these versions. To undo: {undo}.")
    print("")
    core.report_vms(changes, packages)
    return opts.yes or confirm_tty("Install these versions? Type yes: ")


def plan_moved(core, packages, changes, exact, extra):
    """Why installing exactly these versions would not be the plan that was shown, or None. The index can be
    refreshed while the question is on screen, as by pveupdate's daily run."""
    final, removed, _ = core.simulate_detailed(packages, targets=exact, extra_args=tuple(extra), quiet=True)
    if final == changes and not removed:
        return None
    return ("Refusing update: APT would no longer install exactly the versions shown above, as its index changed "
            "after the plan was made. Nothing was installed. Run guesthouse-pve update again to see the new plan.")


def plan_suite_switch(core, opts, notes, steps):
    if not opts.suite:
        return None, None
    others = [name for name in enabled_files(core, PROXMOX_REPO_RE) if name != GPUPV_SOURCES]
    if others:
        return None, f"Cannot switch suite with --suite: {', '.join(others)} also names pkg.ruxn.com/proxmox."
    src_path = core.host(GPUPV_SOURCES)
    current = core.read(src_path).strip() if src_path.is_file() else ""
    matched = next((s for s in ("stable", "testing") if current == sources_text(s).strip()), None)
    if not matched:
        return None, (f"Cannot switch suite: {GPUPV_SOURCES} is missing or has custom lines. "
                      f"Edit it manually or run 'guesthouse-pve host --suite {opts.suite}'.")
    if matched == opts.suite:
        notes.append(f"{GPUPV_SOURCES} already uses suite {opts.suite}.")
        return None, None
    suite_err = check_suite_index(core, opts.suite)
    if suite_err:
        return None, suite_err
    extra = ""
    if opts.suite == "stable" and re.search(r"^Pin-Priority:\s*[0-9]{4,}", core.read(core.host(PIN)), re.M):
        extra = f" Note: {PIN} pins pve-qemu-kvm >= 1000, so apt may downgrade it to stable's build."
    steps.append(Step(
        "suite",
        f"Switch {GPUPV_SOURCES} from {matched} to {opts.suite} and refresh its APT index.{extra}",
        f"restore Suites: {matched} in {GPUPV_SOURCES}, then apt-get update",
    ))
    return matched, None


def plan_own_sources(core, opts, steps):
    """Returns the path the desktop repository's file is moved to, and why update refuses, if it does.

    While pkg.ruxn.com/guesthouse/apt is enabled, apt can take guesthouse from it, so update goes on only
    once --migrate-sources moves that file aside, and refuses when it can't.
    """
    own_files = enabled_files(core, OWN_REPO_RE)
    if not own_files:
        return None, None
    why = (f"Refusing update: Guesthouse's desktop repository, pkg.ruxn.com/guesthouse/apt, is enabled in "
           f"{', '.join(own_files)}, and apt could take guesthouse from it, a release not yet tested with "
           "pve-qemu-kvm. pkg.ruxn.com/proxmox has each release once it is.")
    if not enabled_files(core, PROXMOX_REPO_RE):
        return None, (f"{why} No enabled source names pkg.ruxn.com/proxmox, so {OWN_SOURCES} is not moved aside. "
                      "Run 'guesthouse-pve host' first to configure pkg.ruxn.com/proxmox. Nothing was changed.")
    can_move = OWN_SOURCES in own_files and only_own_sources(core, core.host(OWN_SOURCES))
    manual = [name for name in own_files if not (name == OWN_SOURCES and can_move)]
    if manual:
        then = "then run 'guesthouse-pve update --migrate-sources'" if can_move else "then run update again"
        return None, (f"{why} --migrate-sources moves only a {OWN_SOURCES} that names nothing else, so turn "
                      f"pkg.ruxn.com/guesthouse/apt off in {', '.join(manual)} by hand, {then}. Nothing was changed.")
    if not opts.migrate_sources:
        return None, (f"{why} Run 'guesthouse-pve update --migrate-sources' to move {OWN_SOURCES} aside first. "
                      "Nothing was changed.")
    own_kept = backup_path(core, OWN_SOURCES)
    steps.append(Step("migrate_sources",
                      f"Move {OWN_SOURCES} aside to {own_kept}, so apt takes guesthouse from pkg.ruxn.com/proxmox alone.",
                      f"mv {own_kept} {OWN_SOURCES}, then apt-get update"))
    return own_kept, None


def has_proxmox_pin_out(core):
    for stanza in re.split(r"\n[ \t]*\n", core.read(core.host(PIN))):
        fields = {}
        for line in stanza.splitlines():
            stripped = line.strip()
            if not stripped or stripped.startswith("#") or ":" not in line:
                continue
            key, value = line.split(":", 1)
            fields[key.strip().lower()] = value.strip()
        pkgs = fields.get("package", "").split()
        pin = fields.get("pin", "")
        prio = fields.get("pin-priority", "")
        if ("pve-qemu-kvm" in pkgs or "*" in pkgs) and re.search(r"\brelease\b.*\bo=Proxmox(?:\b|,|$)", pin):
            try:
                if int(prio) < 0:
                    return True
            except ValueError:
                pass
    return False


def plan_qemu_unhold(core, opts, qemu_pkg, native_vms, notes, steps):
    if not (qemu_pkg.version and qemu_pkg.held):
        if opts.unhold_qemu:
            notes.append("pve-qemu-kvm is not held.")
        return None, False, None
    cand = qemu_pkg.candidate or ""
    cand_has_virgl = bool(core.PRIVATE_VIRGL.search(cand) or core.SYSTEM_AMD_VIRGL.search(cand))
    if native_vms:
        repo_replacement = bool(qemu_pkg.candidate_in_repo and cand != qemu_pkg.version)
        proxmox_pinned_out = has_proxmox_pin_out(core)
        if not (cand_has_virgl and repo_replacement and proxmox_pinned_out):
            vm_list = ", ".join(vm.vmid for vm in native_vms)
            if opts.unhold_qemu:
                if not repo_replacement:
                    why = (f"no AMD-capable repository candidate replaces installed {qemu_pkg.version} "
                           f"(candidate {cand or 'none'} is not a newer repository build)")
                elif not cand_has_virgl:
                    why = f"candidate pve-qemu-kvm ({cand or 'none'}) lacks +virgl130 or +virgl1 support"
                else:
                    why = f"{PIN} does not pin release o=Proxmox out at Pin-Priority: -1"
                return None, False, (f"Refusing --unhold-qemu: VM {vm_list} require AMD native context, "
                                     f"and {why}. Keep the hold.")
            notes.append(f"pve-qemu-kvm ({qemu_pkg.version}) stays held to protect AMD native context on VM {vm_list}.")
            return None, False, None
    if opts.unhold_qemu:
        pin_kept = None
        if not native_vms and core.read(core.host(PIN)).strip() != QEMU_PIN_TEXT.strip():
            if core.host(PIN).exists():
                pin_kept = backup_path(core, PIN)
                pin_undo = f"mv {pin_kept} {PIN}"
            else:
                pin_undo = f"rm {PIN}"
            steps.append(Step("qemu_pin", f"Write the 1001/-1 GPU-PV QEMU pin in {PIN}.", pin_undo))
        steps.append(Step("unhold_qemu", "Remove the hold on pve-qemu-kvm (apt-mark unhold pve-qemu-kvm).",
                          "apt-mark hold pve-qemu-kvm"))
        return pin_kept, True, None
    notes.append(f"pve-qemu-kvm ({qemu_pkg.version}) is held and excluded from this update. "
                 "Use --unhold-qemu or 'guesthouse-pve qemu' to switch to pkg.ruxn.com/proxmox builds.")
    return None, False, None


def run_apply(core, proxmox_sources, opts):
    if not opts.dry_run and not opts.yes and not has_tty():
        err("Interactive confirmation requires a terminal. "
            "Use --dry-run to preview or --yes to apply without prompting.")
        return 2
    if not check_guards(core):
        return 1

    notes, steps = [], []
    own_kept, own_err = plan_own_sources(core, opts, steps)
    if own_err:
        return err(own_err)
    old_suite, suite_err = plan_suite_switch(core, opts, notes, steps)
    if suite_err:
        return err(suite_err)
    if (not opts.dry_run or opts.refresh) and old_suite is None:
        if not refresh_proxmox_index(core, explicit=opts.refresh):
            return 1

    suites = {s for line in proxmox_sources.splitlines() for s in line.split()[1:] if s in ("stable", "testing")}
    print("Configured pkg.ruxn.com/proxmox suite: " + (", ".join(sorted(suites)) or "none identified"))
    packages = {name: core.package(name) for name in (*core.SET, core.VIRGL)}
    vms = core.collect_vms()
    if vms is None:
        return err("Cannot read /etc/pve/qemu-server.")

    native_vms = [vm for vm in vms if vm.current_native or vm.next_native]
    gpupv_vms = [vm for vm in vms if vm.current_gpupv or vm.next_gpupv]
    qemu_pkg = packages["pve-qemu-kvm"]
    pin_kept, unholding_qemu, unhold_err = plan_qemu_unhold(core, opts, qemu_pkg, native_vms, notes, steps)
    if unhold_err:
        return err(unhold_err)

    for vm in vms:
        if vm.daemon == "home":
            who = f" as user {vm.daemon_user}" if vm.daemon_user else ""
            notes.append(f"VM {vm.vmid} uses a home installation (~/.local/lib/guesthouse/current/guesthouse-daemon). "
                         f"APT does not update it; update it separately{who} or migrate to the guesthouse Debian package.")
        if vm.hook == "copy" and vm.next_gpupv and core.host(f"/etc/guesthouse/proxmox/{vm.vmid}.conf").is_file():
            notes.append(f"VM {vm.vmid} uses a copied hookscript ({vm.hook_volume}). "
                         f"Run '{refresh_hint(vm)}' while stopped to switch to the package wrapper.")

    apt_config_changes = any(step.name in ("migrate_sources", "suite", "qemu_pin") for step in steps)
    targets = [name for name in core.SET
               if packages[name].version and (not packages[name].held or (name == "pve-qemu-kvm" and unholding_qemu))]
    sim_targets = [name for name in targets if not (name == "pve-qemu-kvm" and unholding_qemu and apt_config_changes)]
    extra_sim = ("--allow-change-held-packages",) if (unholding_qemu and not apt_config_changes) else ()
    allow_held = frozenset({"pve-qemu-kvm"}) if (unholding_qemu and not apt_config_changes) else frozenset()
    changes, removed, downgraded = core.simulate_detailed(
        packages, targets=sim_targets, extra_args=extra_sim, allow_held=allow_held
    )
    safety_err = check_simulation_safety(changes, removed, vms, core)
    if safety_err:
        return err(safety_err)

    upgrade_undo_text = upgrade_undo(changes, packages, core)
    if (apt_config_changes or unholding_qemu) and targets:
        source_change = any(step.name in ("migrate_sources", "suite") for step in steps)
        steps.append(Step(
            "upgrade",
            upgrade_after_changes(core, changes, packages, downgraded, targets, sim_targets != targets, source_change),
            upgrade_undo_text if changes else
            "reverse the steps above and downgrade changed packages with apt-get install --allow-downgrades",
        ))
    elif changes:
        desc = format_changes(core, changes, packages, downgraded)
        if downgraded:
            what = (f"Apply package changes (--no-remove --only-upgrade --no-install-recommends "
                    f"--allow-downgrades, includes downgrade), exactly these versions: {desc}.")
        else:
            what = f"Upgrade packages (--no-remove --only-upgrade --no-install-recommends), exactly these versions: {desc}."
        steps.append(Step("upgrade", what, upgrade_undo_text))

    if not steps:
        for note in notes:
            print(f"- {note}")
        print("\nAlready up to date. Nothing to do.")
        stale_daemons = {vm.vmid for vm in stale_running_daemons(core, vms)}
        stale_qemus = {vm.vmid for vm in stale_running_qemu(core, vms)}
        for vm in vms:
            if vm.vmid in stale_daemons:
                print(f"VM {vm.vmid} ({vm.state}): running guesthouse-daemon is from an older replaced binary. "
                      f"Schedule: qm shutdown {vm.vmid}, wait for stopped, qm start {vm.vmid}.")
            if vm.vmid in stale_qemus:
                print(f"VM {vm.vmid} ({vm.state}): running QEMU is from an older replaced binary. "
                      f"Schedule: qm shutdown {vm.vmid}, wait for stopped, qm start {vm.vmid}.")
        return 0

    if notes:
        print("")
        for note in notes:
            print(f"- {note}")
    print("\nThe plan, as root:")
    for idx, step in enumerate(steps, 1):
        print(f"{idx:2d}. {step.what}")
        print(f"    To undo: {step.undo}.")
    print("")
    core.report_vms(changes, packages)

    if opts.dry_run:
        print("\nThat was a dry run, so nothing was changed.")
        return 2
    if not opts.yes and not confirm_tty():
        print("Stopped. Nothing was changed.")
        return 2

    log_line(core, "update: start")
    rollbacks, source_touched = [], False
    try:
        for step in steps:
            if step.name == "upgrade":
                continue
            print(f"\n{step.what}")
            if step.name == "migrate_sources":
                src, dst = core.host(OWN_SOURCES), core.host(own_kept)
                os.replace(src, dst)
                rollbacks.append(("migrate_sources", lambda s=src, d=dst: os.replace(d, s)))
                source_touched = True
            elif step.name == "suite":
                src = core.host(GPUPV_SOURCES)
                atomic_write(src, sources_text(opts.suite))
                rollbacks.append(("suite", lambda p=src, s=old_suite: atomic_write(p, sources_text(s))))
                source_touched = True
            elif step.name == "qemu_pin":
                pin_path = core.host(PIN)
                if pin_kept:
                    saved = core.host(pin_kept)
                    shutil.copy2(pin_path, saved)
                    rollbacks.append(("qemu_pin", lambda p=pin_path, s=saved: os.replace(s, p)))
                else:
                    rollbacks.append(("qemu_pin", lambda p=pin_path: p.unlink(missing_ok=True)))
                atomic_write(pin_path, QEMU_PIN_TEXT)
            elif step.name == "unhold_qemu":
                res = core.run("apt-mark", "unhold", "pve-qemu-kvm")
                if res.returncode:
                    safe_log(core, "update: unhold_qemu: failed, stopping")
                    rollback_steps(core, rollbacks, source_touched)
                    return err(f"apt-mark unhold pve-qemu-kvm failed (exit {res.returncode}).")
                rollbacks.append(("unhold_qemu", lambda: rehold_qemu(core)))
            log_line(core, f"update: {step.name}: done. To undo: {step.undo}")
    except OSError as error:
        safe_log(core, f"update: step failed ({type(error).__name__}), rolling back")
        rollback_steps(core, rollbacks, source_touched)
        return err(f"Update step failed ({type(error).__name__}); earlier steps were rolled back.")

    if rollbacks:
        if source_touched and not refresh_proxmox_index(core, explicit=False):
            safe_log(core, "update: refresh: failed, stopping")
            rollback_steps(core, rollbacks, True)
            return 1
        packages = {name: core.package(name, quiet=True) for name in (*core.SET, core.VIRGL)}
        targets = [name for name in core.SET if packages[name].version and not packages[name].held]
        print("")
        changes, removed, downgraded = core.simulate_detailed(packages, targets=targets)
        safety_err = check_simulation_safety(changes, removed, vms, core)
        if safety_err:
            safe_log(core, f"update: post-migration simulation refused: {safety_err}")
            rollback_steps(core, rollbacks, source_touched)
            return err(safety_err)
        upgrade_undo_text = upgrade_undo(changes, packages, core)
        if changes and not confirm_after_changes(core, opts, changes, packages, downgraded, upgrade_undo_text):
            safe_log(core, "update: the plan after the changes was declined, putting them back")
            if rollback_steps(core, rollbacks, source_touched):
                print("Stopped. Nothing was installed, and what this run changed was put back.")
            else:
                print("Stopped. Nothing was installed. Putting back what this run changed failed in part, as said above.")
            return 2

    if changes:
        # Exactly the versions that were shown, so a refresh of the index meanwhile can't change them.
        exact = [f"{pkg}={ver}" for pkg, ver in changes.items()]
        extra = ["--allow-downgrades"] if downgraded else []
        moved = plan_moved(core, packages, changes, exact, extra)
        if moved:
            safe_log(core, "update: APT's plan changed before the install, stopping")
            if rollbacks:
                rollback_steps(core, rollbacks, source_touched)
            return err(moved)
        install_cmd = ["apt-get", "install", "-y", "--no-remove", "--only-upgrade", "--no-install-recommends",
                       *extra, *exact]
        print(f"\n# {' '.join(install_cmd)}")
        log_line(core, "update: run: " + " ".join(install_cmd))
        sys.stdout.flush()
        env = dict(os.environ, DEBIAN_FRONTEND="noninteractive", LC_ALL="C")
        res = subprocess.run(install_cmd, stdin=subprocess.DEVNULL, env=env, check=False)
        if res.returncode:
            safe_log(core, f"update: upgrade: failed (exit {res.returncode})")
            after_qemu = core.package("pve-qemu-kvm", quiet=True)
            if rollbacks and after_qemu.version == qemu_pkg.version and after_qemu.complete:
                rollback_steps(core, rollbacks, source_touched)
            elif rollbacks:
                print(f"\npve-qemu-kvm changed in apt's run before it failed (dpkg has it as {after_qemu.abbrev or '?'} "
                      f"{after_qemu.version or 'none'}), so the steps above stay with it.")
            return err(f"apt-get install failed (exit {res.returncode}), and apt says why above. "
                       "dpkg --configure -a finishes what dpkg left half done, and dpkg --audit says what's left. "
                       f"Then run guesthouse-pve update again, or check. {HOST_LOG} says what was done.")
        log_line(core, f"update: upgrade: done. To undo: {upgrade_undo_text}")
        if "pve-qemu-kvm" in changes and gpupv_vms:
            missing = post_check_qemu(core)
            if missing:
                log_line(core, f"update: post-check failed: {', '.join(missing)}")
                return err(f"Warning: post-update QEMU check failed; /usr/bin/qemu-system-x86_64 lacks: "
                           f"{', '.join(missing)}. Do not restart GPU-PV VMs until resolved.")
            print("Post-check passed: /usr/bin/qemu-system-x86_64 exposes the GPU-PV devices and owner= properties.")
        print_vm_checklist(core, vms, changes, packages)
    else:
        print("\nConfiguration updated; no package upgrades are pending.")

    log_line(core, "update: done")
    print(f"\nDone. {HOST_LOG} records each step and how to undo it.")
    return 0
