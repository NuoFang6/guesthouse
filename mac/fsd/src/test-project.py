# SPDX-License-Identifier: GPL-2.0-or-later
"""Linux acceptance: python3 -IB test-project.py /mnt/Guesthouse

Run as the first guest user on a disposable writable Project Files mount.
Only the new temporary directory is modified. Requires Git and util-linux.
"""
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
from random import Random
import subprocess
import sys
import tempfile


def check(root):
    source, kind, opts = subprocess.check_output(
        ["findmnt", "-rn", "-o", "SOURCE,FSTYPE,OPTIONS", "--mountpoint", root],
        text=True).split()
    if (source != "guesthouse-fs" or kind != "virtiofs"
            or not {"rw", "nodev", "nosuid"} <= set(opts.split(","))
            or os.getuid() != 1000 or root.stat().st_uid != os.getuid()):
        sys.exit(__doc__)


def project(root):
    # No settings, hooks or templates from the guest's account or system.
    env = {"PATH": "/usr/bin:/bin", "GIT_CONFIG_NOSYSTEM": "1",
           "GIT_CONFIG_GLOBAL": "/dev/null", "LC_ALL": "C"}

    def git(*args):
        return subprocess.check_output(
            ["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
             "-c", "core.hooksPath=/dev/null", *args], cwd=root, env=env, text=True).strip()

    print(git("--version"), flush=True)
    git("init", "--template=", "-q", "-b", "main")
    editor = root / ".vscode"
    editor.mkdir()
    settings = editor / "settings.json"
    settings.write_text("{}\n")
    script = root / "example.sh"
    script.write_text("#!/bin/sh\nexit 0\n")
    script.chmod(0o755)
    assert script.stat().st_mode & 0o7777 == 0o700
    git("add", ".")
    assert git("ls-files", "-s", "example.sh").startswith("100755 ")
    git("commit", "-qm", "Initial files")
    assert git("status", "--porcelain") == ""
    with settings.open("rb") as old, (editor / ".settings.tmp").open("xb") as new:
        new.write(b'{"changed":true}\n')
        new.flush()
        os.fsync(new.fileno())
        os.replace(new.name, settings)
        assert old.read() == b"{}\n"
    assert git("diff", "--name-only") == ".vscode/settings.json"
    git("restore", "--", ".vscode/settings.json")
    assert settings.read_bytes() == b"{}\n"
    script.chmod(0o644)
    assert git("diff", "--name-only") == "example.sh"
    git("add", "example.sh")
    git("commit", "-qm", "Change executable bit")
    assert git("ls-files", "-s", "example.sh").startswith("100644 ")
    assert git("status", "--porcelain") == ""
    git("fsck", "--full")
    times = (1_650_000_000_123_456_000, 1_660_000_000_789_123_000)
    os.utime(script, ns=times)
    st = script.stat()
    assert (st.st_atime_ns, st.st_mtime_ns) == times
    print("Git init/add/commit/status/diff/restore/fsck, mode, times and editor save passed")


def parallel(root):
    def group(index):
        folder = root / str(index)
        folder.mkdir()
        for i in range(128):
            name = folder / f"file-{i}"
            temp = folder / ".tmp"
            temp.write_bytes(f"{index}/{i}".encode())
            temp.replace(name)
        assert len(list(folder.iterdir())) == 128
        for i in range(128):
            assert (folder / f"file-{i}").read_bytes() == f"{index}/{i}".encode()

    with ThreadPoolExecutor(max_workers=4) as pool:
        list(pool.map(group, range(4)))
    print("4 concurrent writers, 512 atomic saves and readbacks passed")


def scattered_read(handle, payload, offset):
    # Cross the 512 KiB request boundary and guard both ends of each iovec.
    sizes = (7, 4093, 65543, 512 * 1024 + 3, 33)
    blocks = [bytearray(b"\xa5") * (size + 2) for size in sizes]
    buffers = [memoryview(block)[1:-1] for block in blocks]
    expected = payload[offset:offset + sum(sizes)]
    count = os.preadv(handle.fileno(), buffers, offset)
    assert count == len(expected), (offset, count, len(expected))
    for block, size in zip(blocks, sizes):
        data, expected = expected[:size], expected[size:]
        assert block == b"\xa5" + data + b"\xa5" * (size - len(data) + 1), (offset, size)


def transfers(root):
    # Exercise pipe backpressure, partial frames, concurrent requests and
    # unaligned offsets on both sides of the negotiated page limit.
    def worker(index):
        path = root / f"transfer-{index}"
        payload = Random(index).randbytes(2 * 1024**2 + 17)
        path.write_bytes(payload)
        for first, second in (("rb", "r+b"), ("r+b", "rb")):
            with path.open(first, buffering=0) as a, path.open(second, buffering=0) as b:
                reader, writer = (a, b) if first == "rb" else (b, a)
                assert os.pread(reader.fileno(), len(payload), 0) == payload
                chunk = Random(index + len(first)).randbytes(512 * 1024 + 19)
                assert os.pwrite(writer.fileno(), chunk, 4093) == len(chunk)
                payload = payload[:4093] + chunk + payload[4093 + len(chunk):]
                os.fsync(writer.fileno())
                assert os.pread(reader.fileno(), len(payload), 0) == payload
                # Both opens are readable. A short read ends in the fourth
                # buffer and must leave the fifth and all unused bytes intact.
                reader.seek(13)
                writer.seek(29)
                scattered_read(reader, payload, 4093)
                scattered_read(writer, payload, len(payload) - 131071)
                scattered_read(reader, payload, len(payload))
                assert (reader.tell(), writer.tell()) == (13, 29)
        assert path.read_bytes() == payload
        with path.open("rb", buffering=0) as reader:
            with path.open("wb", buffering=0) as writer:
                assert reader.read(1) == b""
                assert writer.write(payload[:8193]) == 8193
                os.ftruncate(writer.fileno(), 8191)
                assert os.pread(reader.fileno(), 8193, 0) == payload[:8191]

    with ThreadPoolExecutor(max_workers=4) as pool:
        list(pool.map(worker, range(4)))
    print("4 concurrent transfers, unaligned I/O, preadv, short reads, EOF and truncate passed")


if __name__ == "__main__":
    if len(sys.argv) != 2 or not __debug__:
        sys.exit(__doc__)
    mount = Path(sys.argv[1]).resolve(strict=True)
    check(mount)
    with tempfile.TemporaryDirectory(dir=mount) as tmp:
        project(Path(tmp))
        parallel(Path(tmp))
        transfers(Path(tmp))
