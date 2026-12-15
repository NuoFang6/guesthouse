"""Configure AMD native context on a stopped Linux VM or set up Mesa inside a running guest."""

import argparse
import base64
import json
import os
from pathlib import Path
import re
import shlex
import socket
import subprocess
import sys


ROOT = Path(os.environ.get("GUESTHOUSE_PVE_ROOT") or "/")
DISTROS = "ubuntu debian fedora arch opensuse mint cachyos rocky almalinux other".split()
MESA_DISTROS = {"fedora", "ubuntu", "debian", "arch", "cachyos"}
ARGS = ("-global virtio-vga-gl.drm_native_context=on -global virtio-vga-gl.blob=on "
        "-global virtio-vga-gl.hostmem=8G -fw_cfg name=opt/guesthouse/amd-mode,string=native")
LIBDIR = Path("/usr/lib/x86_64-linux-gnu")
LIB = "libvirglrenderer.so.1"


def run(*cmd):
    # Diagnostics can contain arbitrary VM arguments and private paths.
    result = subprocess.run(cmd, stdin=subprocess.DEVNULL, capture_output=True, text=True,
                            env={"PATH": os.environ.get("PATH", os.defpath), "LC_ALL": "C"})
    if result.returncode:
        raise RuntimeError(f"{Path(cmd[0]).name} {cmd[1]} failed (exit {result.returncode}).")
    if cmd[0] in ("pvesh", "qm") and result.stderr.strip():
        raise RuntimeError(f"{cmd[0]} {cmd[1]} reported a warning. Check the VM configuration.")
    return result.stdout.strip()


def installed(package):
    state = run("dpkg-query", "-W", "-f=${db:Status-Abbrev}${Version}", package)
    if not re.fullmatch(r"[hi]i [0-9][A-Za-z0-9.+:~-]*", state):
        raise RuntimeError(f"Cannot confirm an installed {package}.")
    return state[3:]


def check_host():
    ha = ROOT / "etc/pve/ha/resources.cfg"
    if (ROOT / "etc/pve/corosync.conf").exists() or (ha.exists() and ha.read_text().strip()):
        raise RuntimeError("Choose a standalone host without HA.")
    if not installed("pve-manager").startswith("9."):
        raise RuntimeError("AMD native context setup requires Proxmox VE 9.")
    # Proxmox chooses the render node for egl-headless. Do not guess on multi-GPU hosts.
    nodes = list((ROOT / "dev/dri").glob("renderD[0-9]*"))
    if len(nodes) != 1:
        raise RuntimeError("Need exactly one DRM render node on the host.")
    device = ROOT / "sys/class/drm" / nodes[0].name / "device"
    if ((device / "vendor").read_text().strip() != "0x1002"
            or (device / "driver").resolve().name != "amdgpu"):
        raise RuntimeError("The host render node must use AMD's amdgpu driver.")

    # The properties alone also exist on QEMU builds without async fences.
    version = installed("pve-qemu-kvm")
    private = re.search(r"\+virgl130(?:~test[0-9]+)?$", version)
    if not private and not re.search(r"\+virgl1(?:\+|$)", version):
        raise RuntimeError("Need a known +virgl1 or +virgl130 pve-qemu-kvm build against "
                           "virglrenderer >= 1.1.2. Replacing the library alone is insufficient.")
    qemu = ROOT / "usr/bin/qemu-system-x86_64"
    props = run(qemu, "-device", "virtio-vga-gl,help")
    for prop in ("drm_native_context", "blob", "hostmem"):
        if not re.search(r"^\s*" + prop + "=", props, re.M):
            raise RuntimeError(f"Cannot confirm virtio-vga-gl.{prop} in Proxmox QEMU.")

    # Check what this binary resolves, including a package-private RUNPATH.
    links = run("ldd", str(qemu))
    match = re.search(r"^\s*libvirglrenderer\.so\.1 => (/\S+)", links, re.M)
    if not match or "=> not found" in links:
        raise RuntimeError("Cannot resolve Proxmox QEMU's shared libraries.")
    path = Path(match[1])
    if private and path == LIBDIR / "pve-qemu-kvm" / LIB:
        renderer = "private virglrenderer 1.3.0"
    elif not private and path in (LIBDIR / LIB, Path("/lib/x86_64-linux-gnu") / LIB):
        renderer = installed("libvirglrenderer1")
        run("dpkg", "--compare-versions", renderer, "ge", "1.1.2")
    else:
        raise RuntimeError("Unrecognized virglrenderer path or QEMU build.")
    if b"amdgpu_ccmd" not in (ROOT / path.relative_to("/")).read_bytes():
        raise RuntimeError("Need virglrenderer built with -Ddrm-renderers=amdgpu-experimental.")
    print(f"Host: amdgpu on {nodes[0].name}, pve-qemu-kvm {version}, {path} ({renderer}).")


def config(vmid, *, running=False):
    local = ROOT / f"etc/pve/qemu-server/{vmid}.conf"
    if not local.is_file():
        raise RuntimeError(f"VM {vmid} must exist on this node.")
    node = socket.gethostname().split(".")[0]
    data = json.loads(run("pvesh", "get", f"/nodes/{node}/qemu/{vmid}/config",
                          "--current", "1", "--output-format", "json"))
    if not isinstance(data, dict) or not re.fullmatch(r"[0-9a-f]{40}", str(data.get("digest"))):
        raise RuntimeError("Cannot read the current Proxmox configuration digest.")
    if re.search(rb"(?im)^\[(?:pve:)?pending\]\s*$", local.read_bytes()):
        raise RuntimeError("Resolve pending changes before configuring the display.")
    if data.get("ostype") != "l26" or data.get("arch", "x86_64") != "x86_64":
        raise RuntimeError("Only x86_64 Linux VMs with ostype l26 are supported.")
    if (data.get("template", 0) not in (0, "0") or any(k in data for k in ("lock", "vmstate", "hookscript"))
            or any(k.startswith("hostpci") for k in data)):
        raise RuntimeError("Refusing a template, lock, saved state, hookscript or PCI passthrough.")
    if "args" in data and data["args"] != ARGS:
        raise RuntimeError("Refusing to overwrite existing QEMU args.")
    if data.get("vga") not in (None, "std", "virtio", "virtio-gl", "none", "serial0"):
        raise RuntimeError("Refusing to replace a custom display configuration.")
    state = "running" if running else "stopped"
    if run("qm", "status", vmid) != f"status: {state}":
        raise RuntimeError(f"VM {vmid} must be {state}.")
    return data


def approved(options):
    if options.confirm:
        with open("/dev/tty", encoding="utf-8") as tty:
            print("Apply this change? Type yes to proceed: ", end="", file=sys.stderr, flush=True)
            if tty.readline().strip() != "yes":
                sys.exit(2)
    elif not options.apply:
        print("Preview only. Use --apply to make these changes.")
        return False
    if ROOT != Path("/") or os.geteuid() != 0:
        raise RuntimeError("Applying changes requires root on the actual Proxmox host.")
    return True


# Only wait for staging and service startup. Mesa can take hours.
LAUNCH = r"""
set -euo pipefail
umask 077
dir=$(mktemp -d /run/guesthouse-pve.XXXXXXXX)
trap 'rm -rf -- "$dir"' EXIT
base64 -d | tar -xf - -C "$dir"
# Check the actual guest before acknowledging the job. The service repeats
# the checks under its own environment and holds the lock through setup.
/bin/bash "$dir/guesthouse-pve-guest.sh" --profile "$1" --distro "$2" --preflight >/dev/null
systemd-run --quiet --unit=guesthouse-pve-amd-setup --collect --service-type=exec \
    /bin/bash -c '
        stage=$1
        cleanup() { rm -rf -- "$stage"; }
        trap cleanup EXIT
        /bin/bash "$stage/guesthouse-pve-guest.sh" --profile "$2" --distro "$3" --apply
    ' guesthouse "$dir" "$1" "$2"
trap - EXIT
echo guesthouse-pve-job-accepted
"""


def payload():
    here = Path(__file__).resolve().parent
    bundle = here / "linux-guest.tar"
    if bundle.is_file():
        archive = bundle.read_bytes()
    else:
        # Running from a source tree. Use the same layout as the Debian package.
        archive = subprocess.check_output([
            "tar", "-cf", "-", "--transform=s,^guest/,setup/,", "-C", here, "guesthouse-pve-guest.sh",
            "-C", here.parents[1] / "guest/linux/setup", "guest/"])
    encoded = base64.b64encode(archive)
    if not archive or len(encoded) > 1024 * 1024:
        raise RuntimeError("Guest payload is empty or exceeds the qm guest exec stdin limit.")
    return encoded


def guest_setup(options):
    vmid = options.vmid
    if options.distro not in MESA_DISTROS:
        raise RuntimeError("This distribution requires manual Mesa setup.")
    before = config(vmid, running=True)
    if before.get("args") != ARGS or before.get("vga") != "virtio-gl":
        raise RuntimeError("First configure AMD native context with the VM stopped.")
    if not re.search(r"(?:^|,)(?:enabled=)?1(?:,|$)", str(before.get("agent", ""))):
        raise RuntimeError("Enable the QEMU Guest Agent in Proxmox and install qemu-guest-agent in the VM.")
    check_host()
    data = payload()
    print(f"VM {vmid} ({options.distro}, {options.profile}): run the bundled AMD setup as root via QEMU Guest Agent.")
    print("This installs packages, Mesa update hooks and services in the guest. Building Mesa may take hours.")
    if options.distro in {"arch", "cachyos"}:
        print("Arch and CachyOS require existing Mesa packages with amdgpu-virtio enabled.")
    else:
        print("The installer can enable source repositories and install Mesa build dependencies. Allow 8 GiB plus build dependencies.")
    print("The guest setup replaces /usr/lib/nvfwd and configures the power button and boot checks.")
    print("Use a trusted VM with network access. Save a recovery point first. No automatic reboot or rollback.")
    print("Follow progress inside the VM: journalctl -fu guesthouse-pve-amd-setup.service", flush=True)
    if not approved(options):
        return
    if config(vmid, running=True)["digest"] != before["digest"]:
        raise RuntimeError("The VM configuration changed. Review the plan again.")
    cmd = ["qm", "guest", "exec", vmid, "--pass-stdin", "1", "--timeout", "60", "--",
           "/bin/bash", "-c", LAUNCH, "guesthouse", options.profile, options.distro]
    try:
        result = json.loads(subprocess.check_output(cmd, input=data, timeout=75, stderr=subprocess.PIPE))
    except (OSError, subprocess.SubprocessError, ValueError) as error:
        raise RuntimeError("Cannot confirm startup. Check the guest agent and journal before retrying.") from error
    if not isinstance(result, dict) or result.get("exited") not in (True, 1):
        raise RuntimeError("Guest command still pending or status unknown. Check the guest journal before retrying.")
    marker = "guesthouse-pve-job-accepted"
    if (type(result.get("exitcode")) is not int or result["exitcode"] != 0 or "signal" in result
            or result.get("out-truncated") or result.get("out-data") not in (marker, marker + "\n")):
        for line in str(result.get("err-data", "")).splitlines()[-5:]:
            print(ascii(line[:500]), file=sys.stderr)
        raise RuntimeError("Guest setup was not confirmed. Inspect the guest journal before retrying.")
    print("Guest setup queued. Check its journal for the final Mesa build and renderer result.")


def configure(options):
    vmid = options.vmid
    print(f"VM {vmid} ({options.distro}, {options.profile}) - AMD native context, "
          + ("apply" if options.apply else "plan"))
    print("Use only with trusted guests. Keep the VM stopped and prevent concurrent starts or migration.")
    print("Proxmox runs QEMU outside the Guesthouse jail. The GPU is shared with the host.")
    print("This step only configures the display. Start the guest manually after applying the plan.")
    if options.distro in MESA_DISTROS:
        print(f"With QEMU Guest Agent, preview Mesa setup with guesthouse-pve linux "
              f"--vmid {vmid} --profile {options.profile} --distro {options.distro} --guest")
    else:
        print("This distribution requires manual Mesa setup.")
    if options.profile == "server":
        print("Headless still uses virtio-gl. Keep SSH or serial access. Verify RADV with "
              "vulkaninfo --summary. Vulkan compute may work. No ROCm, HIP or /dev/kfd is provided.")
    else:
        print("After a manual start, verify radeonsi with eglinfo -B and RADV with vulkaninfo --summary.")
    before = config(vmid)
    check_host()
    if before.get("args") == ARGS and before.get("vga") == "virtio-gl":
        print("Already configured. No changes.")
        return

    change = ["qm", "set", vmid, "--digest", before["digest"], "--vga", "virtio-gl", "--args", ARGS]
    undo = ["qm", "set", vmid]
    if "vga" in before:
        undo.extend(["--vga", before["vga"]])
    remove = [key for key in ("args", "vga") if key not in before]
    if remove:
        undo.extend(["--delete", ",".join(remove)])
    print(f"Display: {before.get('vga', 'default')} -> virtio-gl. This can change the console.")
    print("Plan:", shlex.join(change))
    print("Rollback while stopped, after verifying these settings are unchanged:", shlex.join(undo), flush=True)
    if not approved(options):
        return
    # Proxmox checks the digest under its config lock. Never retry with a new digest.
    if run("qm", "status", vmid) != "status: stopped":
        raise RuntimeError("VM is no longer stopped.")
    try:
        run(*change)
        after = config(vmid)
        if after.get("args") != ARGS or after.get("vga") != "virtio-gl":
            raise RuntimeError("Display verification failed.")
    except (RuntimeError, OSError, ValueError) as error:
        raise RuntimeError(f"{error} Inspect qm config {vmid} before retrying or rolling back.") from error
    print("Display and args verified. VM remains stopped.")


def main():
    parser = argparse.ArgumentParser(prog="guesthouse-pve linux", allow_abbrev=False,
                                     description=__doc__)
    parser.add_argument("--vmid", required=True, metavar="ID")
    parser.add_argument("--profile", required=True, choices=["desktop", "server"])
    parser.add_argument("--distro", required=True, choices=DISTROS, help="OS label, checked inside the VM with --guest")
    parser.add_argument("--guest", action="store_true", help="set up Mesa inside the running VM via QEMU Guest Agent")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--dry-run", action="store_true", help="Read-only preview (default)")
    mode.add_argument("--confirm", action="store_true", help="ask at the terminal before applying this plan")
    mode.add_argument("--apply", action="store_true", help="apply the requested display or guest setup")
    options = parser.parse_args()
    if not re.fullmatch(r"[1-9][0-9]{2,8}", options.vmid):
        parser.error("--vmid must be a decimal ID from 100 to 999999999")
    try:
        if options.guest:
            guest_setup(options)
        else:
            configure(options)
    except (RuntimeError, OSError, ValueError, subprocess.SubprocessError) as error:
        sys.exit(f"guesthouse-pve linux: {error}")


if __name__ == "__main__":
    main()
