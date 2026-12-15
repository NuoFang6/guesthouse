"""Create a stopped VM for manual installation from a Proxmox ISO volume."""

import argparse
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys


DISTROS = "ubuntu debian fedora arch opensuse mint cachyos rocky almalinux other".split()
MESA_DISTROS = {"fedora", "ubuntu", "debian", "arch", "cachyos"}
STORE = r"[A-Za-z][A-Za-z0-9_.-]*"


def run(*cmd):
    result = subprocess.run(cmd, check=True, text=True, stdout=subprocess.PIPE,
                            stdin=subprocess.DEVNULL, env={**os.environ, "LC_ALL": "C"})
    return result.stdout.strip()


def check_target(args):
    if (os.environ.get("GUESTHOUSE_PVE_ROOT") or os.geteuid() != 0
            or not run("pveversion").startswith("pve-manager/9.")
            or run("dpkg", "--print-architecture") != "amd64" or not Path("/dev/kvm").exists()):
        raise ValueError("Run as root on Proxmox VE 9 amd64 with KVM enabled.")
    ha = Path("/etc/pve/ha/resources.cfg")
    if Path("/etc/pve/corosync.conf").exists() or (ha.exists() and ha.read_text().strip()):
        raise ValueError("Choose a standalone host without HA.")
    if run("pvesh", "get", "/cluster/nextid", "--vmid", args.vmid) != args.vmid:
        raise ValueError("Cannot confirm that the requested ID is free.")
    if args.bridge != "none" and not (Path("/sys/class/net") / args.bridge / "bridge").is_dir():
        raise ValueError("Select an existing Linux bridge or none.")
    stores = run("pvesm", "status", "--content", "images")
    for row in stores.splitlines():
        fields = row.split()
        if (len(fields) == 7 and fields[0] == args.storage and fields[2] == "active"
                and fields[6].endswith("%") and float(fields[6][:-1]) < 85
                and int(fields[5]) >= (args.disk + 1) * 1048576):
            break
    else:
        raise ValueError("Choose active image storage below 85% usage with space for the disk plus 1 GiB.")
    iso_storage = args.iso.split(":", 1)[0]
    listing = run("pvesm", "list", iso_storage, "--content", "iso")
    if not any(row.split()[:1] == [args.iso] for row in listing.splitlines()):
        raise ValueError(f"Upload the ISO to '{iso_storage}' before creating the VM.")
    path = Path(run("pvesm", "path", args.iso))
    if not path.is_absolute() or not path.is_file() or not os.access(path, os.R_OK):
        raise ValueError("Cannot read the ISO file on this node.")
    info = path.stat()
    return path, info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns


def plan(args):
    windows = args.profile == "windows-server"
    label = "windows-server" if windows else f"{args.distro}-{args.profile}"
    cmd = ["qm", "create", args.vmid, "--name", f"{label}-{args.vmid}", "--onboot", "0",
           "--cores", str(args.cores), "--memory", str(args.ram * 1024), "--cpu", "host",
           "--ide2", args.iso + ",media=cdrom"]
    if windows:
        cmd += ["--ostype", "win11", "--machine", "q35", "--bios", "ovmf",
                "--efidisk0", args.storage + ":1,efitype=4m,pre-enrolled-keys=1",
                "--tpmstate0", args.storage + ":1,version=v2.0",
                "--sata0", f"{args.storage}:{args.disk}", "--boot", "order=sata0;ide2"]
    else:
        cmd += ["--ostype", "l26", "--agent", "enabled=1", "--scsihw", "virtio-scsi-single",
                "--scsi0", f"{args.storage}:{args.disk}", "--boot", "order=scsi0;ide2"]
    if args.bridge != "none":
        cmd += ["--net0", ("e1000e" if windows else "virtio") + ",bridge=" + args.bridge]
    return cmd


def main():
    parser = argparse.ArgumentParser(prog="guesthouse-pve create", description=__doc__, allow_abbrev=False)
    parser.add_argument("--vmid", required=True)
    parser.add_argument("--profile", required=True, choices=["desktop", "server", "windows-server"])
    parser.add_argument("--distro", choices=DISTROS, help="Linux guest label only")
    parser.add_argument("--iso", required=True, help="Proxmox volume, e.g. local:iso/installer.iso")
    parser.add_argument("--storage", required=True, help="Proxmox storage for the VM disk")
    parser.add_argument("--bridge", default="none", help="Linux bridge, default none")
    parser.add_argument("--cores", type=int, default=2)
    parser.add_argument("--ram", type=int, default=4, help="GiB")
    parser.add_argument("--disk", type=int, default=64, help="GiB")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--dry-run", action="store_true", help="show the plan only (default)")
    mode.add_argument("--apply", action="store_true", help="create the stopped VM")
    mode.add_argument("--confirm", action="store_true", help="ask at the terminal before creation")
    args = parser.parse_args()
    windows = args.profile == "windows-server"
    if windows and args.distro:
        parser.error("--distro applies only to Linux profiles")
    if not windows and not args.distro:
        parser.error("--distro is required for Linux profiles")
    if not re.fullmatch(r"[1-9][0-9]{2,8}", args.vmid):
        parser.error("use an ID between 100 and 999999999")
    if not re.fullmatch(STORE, args.storage) or not re.fullmatch(STORE + r":iso/[A-Za-z0-9_][A-Za-z0-9_.+-]*\.[iI][sS][oO]", args.iso):
        parser.error("use a storage ID and a volume such as local:iso/installer.iso")
    if not re.fullmatch(r"[A-Za-z][A-Za-z0-9_.-]{0,14}", args.bridge):
        parser.error("invalid bridge name")
    if not (1 <= args.cores <= (os.cpu_count() or 1) and 1 <= args.ram <= 1024 and 8 <= args.disk <= 65536):
        parser.error("check CPU count, memory (1-1024 GiB) and disk (8-65536 GiB)")
    if windows and (args.cores < 2 or args.ram < 4 or args.disk < 64):
        parser.error("the Server template requires 2 cores, 4 GiB RAM and 64 GiB disk or more")
    media = check_target(args)
    if windows:
        probe = Path(__file__).with_name("guesthouse-pve-windows-server.py")
        result = subprocess.run([sys.executable, "-IB", probe, "--iso", media[0]],
                                text=True, capture_output=True)
        if result.returncode == 0:
            if result.stdout:
                print(result.stdout, end="")
        elif result.returncode == 3:
            print("Note: 7-Zip (7z or 7zz) is not installed; skipping Windows Server ISO inspection. "
                  "Install the optional 7zip package (apt install 7zip) to inspect Server ISOs.")
        else:
            if result.stderr:
                print(result.stderr, end="", file=sys.stderr)
            raise ValueError("Windows Server ISO inspection failed.")
    command = plan(args)
    print("Manual OS installation. No GPU, automatic start or guest drivers.")
    if args.bridge == "none":
        print("No network adapter. Add one before starting a network installer.")
    print("Plan:", shlex.join(command))
    print("To undo, verify the VM ID and remove only the new, unused VM and its disks in Proxmox.", flush=True)
    if args.confirm:
        with open("/dev/tty", encoding="utf-8") as tty:
            print("Create this VM? Type yes to proceed: ", end="", file=sys.stderr, flush=True)
            if tty.readline().strip() != "yes":
                sys.exit(2)
    elif not args.apply:
        print("Preview only. Use --apply to create this VM.")
        return
    if check_target(args) != media:
        raise ValueError("The ISO changed. Review the plan again.")
    run(*command)
    print(f"VM {args.vmid} created. Start it manually and install the OS from the Proxmox console.")
    if not windows:
        if args.distro in MESA_DISTROS:
            print("For automatic Mesa setup, install and enable qemu-guest-agent inside the VM.")
        else:
            print("Set up Mesa manually inside this guest.")
        print("After installation and shutdown, preview AMD native context with")
        print(f"  guesthouse-pve linux --vmid {args.vmid} --profile {args.profile} --distro {args.distro}")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"guesthouse-pve create: {error}")
