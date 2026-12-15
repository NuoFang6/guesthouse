"""Share one host DRM render node with a stopped, unprivileged Proxmox CT."""

import argparse
import json
import os
from pathlib import Path
import re
import shlex
import socket
import stat
import subprocess
import sys

DRM_MAJOR = 226
DEVICE_SLOTS = 256  # Proxmox dev0 through dev255.


def run(*words):
    result = subprocess.run(words, stdin=subprocess.DEVNULL, capture_output=True,
                            text=True, env={**os.environ, "LC_ALL": "C"})
    # pct and pvesh may warn about ignored configuration lines even on success.
    if result.returncode or result.stderr.strip():
        raise ValueError(f"{words[0]} failed or reported a warning. Check the CT configuration.")
    return result.stdout.strip()


def check_render(device):
    node = Path(device)
    info = node.lstat()
    minor = int(node.name.removeprefix("renderD"))
    if (node.parent.is_symlink() or not stat.S_ISCHR(info.st_mode)
            or os.major(info.st_rdev) != DRM_MAJOR or os.minor(info.st_rdev) != minor
            or (Path("/sys/class/drm") / node.name / "dev").read_text().strip() != f"{DRM_MAJOR}:{minor}"):
        raise ValueError("Choose a real DRM render character device, without symlinks.")


def configuration(ctid):
    # /etc/pve/lxc points at the local node. Check the raw file for pending
    # sections, and read the parsed current settings and digest from pvesh JSON
    # so multi-line notes (description) are preserved intact.
    path = Path(f"/etc/pve/lxc/{ctid}.conf")
    raw = path.read_bytes()
    if re.search(rb"(?im)^[ \t]*\[(?:pve:)?pending\]\s*$", raw):
        raise ValueError("Resolve the CT's pending changes first.")
    node = socket.gethostname().split(".")[0]
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]*", node):
        raise ValueError("Cannot determine the local Proxmox node name.")
    config = json.loads(run("pvesh", "get", f"/nodes/{node}/lxc/{ctid}/config",
                            "--current", "1", "--output-format", "json"))
    if not isinstance(config, dict):
        raise ValueError("Cannot read the current Proxmox configuration.")
    digest = config.get("digest")
    if not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{40}", digest):
        raise ValueError("Cannot read the current Proxmox configuration digest.")
    if config.get("lxc") or any(key.startswith("lxc.") for key in config):
        raise ValueError("Cannot verify raw LXC overrides or ambiguous CT settings.")
    for key, value in config.items():
        if re.fullmatch(r"mp[0-9]+", key):
            if not isinstance(value, str) or re.search(r"(?:^|,)(?:volume=|mp=)?/dev(?:/|,|$)", value.strip()):
                raise ValueError("Check existing /dev mounts manually.")
    if (config.get("unprivileged") not in (1, "1")
            or "lock" in config
            or config.get("template", 0) not in (0, "0")):
        raise ValueError("Choose an unlocked, unprivileged local CT that is not a template.")
    # Do not report a match or pick a slot from a different revision than the digest.
    if path.read_bytes() != raw:
        raise ValueError("The CT configuration changed while reading it. Try again.")
    return config, digest


def find_device(config, device, gid):
    found = None
    for key, value in config.items():
        if not re.fullmatch(r"dev[0-9]+", key):
            continue
        if not isinstance(value, str):
            raise ValueError(f"Ambiguous device settings on {key}.")
        props = {}
        for field in value.strip().split(","):
            name, sep, val = field.partition("=")
            if not sep:
                name, val = "path", field
            if name in props:
                raise ValueError(f"Ambiguous device settings on {key}.")
            props[name] = val
        path = props.get("path", "")
        if path == device:
            # Proxmox defaults to CT root and mode 0660.
            defaults = {"uid": "0", "mode": "0660", "deny-write": "0"}
            if found or defaults | props != defaults | {"path": device, "gid": gid}:
                raise ValueError(f"Conflicting mapping on {key}. No device will be replaced.")
            found = key
        else:
            # A different path (including an alias) can still expose DRM.
            info = Path(path).stat()
            if not stat.S_ISCHR(info.st_mode) or os.major(info.st_rdev) == DRM_MAJOR:
                raise ValueError(f"Check the existing DRM or non-character device on {key} manually.")
    return found


def stopped(ctid):
    if run("pct", "status", ctid) != "status: stopped":
        raise ValueError("The CT must be stopped. Keep it stopped throughout this operation.")


def main():
    parser = argparse.ArgumentParser(prog="guesthouse-pve lxc", allow_abbrev=False,
                                     description=__doc__)
    parser.add_argument("--ctid", required=True, action="append", help="local CT ID")
    parser.add_argument("--device", required=True, action="append", help="host path, e.g. /dev/dri/renderD128")
    parser.add_argument("--gid", required=True, action="append", help="render group's numeric GID inside the CT")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--dry-run", action="store_true", help="show the plan only (default)")
    mode.add_argument("--confirm", action="store_true", help="ask at the terminal before applying this plan")
    mode.add_argument("--apply", action="store_true", help="add the device with pct set")
    args = parser.parse_args()
    if not len(args.ctid) == len(args.device) == len(args.gid) == 1:
        parser.error("specify exactly one CT, one device and one GID")
    ctid, device, gid = args.ctid[0], args.device[0], args.gid[0]
    if not re.fullmatch(r"[1-9][0-9]{2,8}", ctid):
        parser.error("--ctid must be between 100 and 999999999")
    if not re.fullmatch(r"[1-9][0-9]{0,4}", gid) or int(gid) > 65533:
        parser.error("--gid must be between 1 and 65533")
    if not re.fullmatch(r"/dev/dri/renderD[1-9][0-9]{2,6}", device):
        parser.error("--device must name one /dev/dri/renderD<number> node")
    if os.environ.get("GUESTHOUSE_PVE_ROOT"):
        raise ValueError("The LXC command requires the local host, without GUESTHOUSE_PVE_ROOT.")
    if os.geteuid() != 0 or not run("pveversion").startswith("pve-manager/9."):
        raise ValueError("Run as root on Proxmox VE 9.")
    ha = Path("/etc/pve/ha/resources.cfg")
    if Path("/etc/pve/corosync.conf").exists() or (ha.exists() and ha.read_text().strip()):
        raise ValueError("Choose a standalone host without HA.")
    check_render(device)
    config, digest = configuration(ctid)
    stopped(ctid)
    existing = find_device(config, device, gid)
    print("Use only with trusted containers. Keep the CT stopped throughout this operation.")
    print(f"This shares the host GPU driver. Verify that GID {gid} is render inside CT {ctid}.")
    if existing:
        print(f"{device} is already configured on {existing}. No changes.")
        return
    slot = next((f"dev{i}" for i in range(DEVICE_SLOTS) if f"dev{i}" not in config), None)
    if not slot:
        raise ValueError("No free devN slot.")
    command = ("pct", "set", ctid, "--digest", digest, "--" + slot,
               f"path={device},uid=0,gid={gid},mode=0660")
    print(shlex.join(command))
    print(f"To undo, verify {slot} still maps {device} with the CT stopped, then run")
    print(f"  pct set {ctid} --delete {slot}", flush=True)
    if args.confirm:
        with open("/dev/tty", encoding="utf-8") as tty:
            print("Apply this change? Type yes to proceed: ", end="", file=sys.stderr, flush=True)
            if tty.readline().strip() != "yes":
                sys.exit(2)
    elif not args.apply:
        print("Preview only. Use --apply to add this device. Keep the CT stopped.")
        return
    check_render(device)
    stopped(ctid)
    run(*command)
    current, _ = configuration(ctid)
    if find_device(current, device, gid) != slot:
        raise ValueError("Could not verify the new mapping. Inspect the CT configuration.")
    print(f"Added {slot}. No container was started.")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError) as error:
        sys.exit(f"guesthouse-pve lxc: {error}")
