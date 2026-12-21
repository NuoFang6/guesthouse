#!/usr/bin/env python3
# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
"""Usage: python3 in_vm.py SSH_HOST [--icd GUEST_MANIFEST] [--reference GUEST_MANIFEST]."""

import argparse
import os
from pathlib import Path
import selectors
import shlex
import subprocess
import sys
import tarfile
import tempfile
import time

SOURCES = ("compare.py", "draw.c", "strips.vert", "mask.frag")
LIMIT = 16 * 1024


def command(icd, reference):
    # The guest receives source files only. It never supplies a filename
    # or an archive to extract on the host.
    script = """set -eu
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
tar -xf -
export TMPDIR="$work" XDG_CACHE_HOME="$work/cache" MESA_SHADER_CACHE_DIR="$work/mesa"
python3 -I compare.py run result"""
    if icd:
        script += " --icd=" + shlex.quote(icd)
    if reference:
        script += "\npython3 -I compare.py run reference --icd=" + shlex.quote(reference)
        script += "\npython3 -I compare.py check result reference"
    return script


def receive(process):
    deadline = time.monotonic() + 120
    output = bytearray()
    with selectors.DefaultSelector() as selector:
        selector.register(process.stdout, selectors.EVENT_READ)
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not selector.select(remaining):
                raise TimeoutError("Guest did not finish in 120 seconds")
            chunk = os.read(process.stdout.fileno(), min(4096, LIMIT + 1 - len(output)))
            if not chunk:
                break
            output.extend(chunk)
            if len(output) > LIMIT:
                raise ValueError(f"Guest exceeded the {LIMIT}-byte output limit")
    # Keep line breaks and printable ASCII. Escape control bytes, including terminal sequences.
    print("".join(chr(c) if c == 10 or 32 <= c < 127 else f"\\x{c:02x}" for c in output), end="")
    return process.wait(timeout=max(0, deadline - time.monotonic()))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host", help="already running guest with an established SSH host key")
    parser.add_argument("--icd", help="absolute driver manifest path in the guest")
    parser.add_argument("--reference", help="second driver manifest in the same guest")
    args = parser.parse_args()
    for path in (args.icd, args.reference):
        if path and not path.startswith("/"):
            parser.error("Use an absolute guest path")
    ssh = ["ssh", "-T", "-a", "-x", "-oBatchMode=yes", "-oStrictHostKeyChecking=yes",
           "-oClearAllForwardings=yes", "--", args.host, command(args.icd, args.reference)]
    with tempfile.TemporaryFile() as payload:
        with tarfile.open(fileobj=payload, mode="w") as archive:
            for name in SOURCES:
                archive.add(Path(__file__).resolve().with_name(name), name, recursive=False)
        payload.seek(0)
        with subprocess.Popen(ssh, stdin=payload, stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as proc:
            try:
                return receive(proc)
            finally:
                if proc.poll() is None:
                    proc.kill()


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        sys.exit(f"in_vm: {error}")
