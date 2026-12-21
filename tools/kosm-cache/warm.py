#!/usr/bin/env python3
# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
# Usage: python3 -I tools/kosm-cache/warm.py pipelines.foz
"""Inspect a Fossilize v6 archive without launching any programs.
Use --apply only on Linux AArch64 with trusted inputs and a private Mesa
cache directory. Stop other users of that cache before replay.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import selectors
import signal
import struct
import subprocess
import sys
import tempfile
import time
import zlib

MAGIC = b"\x81FOSSILIZEDB\0\0\0\x06"
TAGS = {6: "graphics", 7: "compute", 9: "raytracing"}
HEADER = struct.Struct("<40s4I")
INDEX_ENTRY = struct.Struct("<40s4IQ")
KEY_BYTES = 40
METADATA_BYTES = HEADER.size - KEY_BYTES
MAX_RECORDS = 2_000_000
MAX_RECORD_BYTES = 64 * 1024 * 1024
MAX_LOG_BYTES = 8 * 1024 * 1024
MAX_JSON_BYTES = 64 * 1024
READ_SIZE = 1024 * 1024
PROBE_TIMEOUT = 20


def require(ok, message):
    if not ok:
        raise ValueError(message)


def snapshot(path):
    s = path.stat()
    return [s.st_dev, s.st_ino, s.st_size, s.st_mtime_ns, s.st_ctime_ns]


def read_json_bytes(path):
    require(path.is_file(), f"expected a regular file at {path}")
    with path.open("rb") as stream:
        data = stream.read(MAX_JSON_BYTES + 1)
    require(len(data) <= MAX_JSON_BYTES, f"oversized JSON file at {path}")
    return data


def archive(path):
    # Fossilize itself tolerates a torn tail. Never record such a DB as complete.
    digest = hashlib.sha256(MAGIC)
    keys = set()
    counts = dict.fromkeys(TAGS.values(), 0)
    with path.open("rb") as f:
        require(f.read(len(MAGIC)) == MAGIC, "expected a Fossilize v6 stream archive")
        while header := f.read(HEADER.size):
            require(len(keys) < MAX_RECORDS, "too many archive records")
            require(len(header) == HEADER.size and re.fullmatch(b"[0-9a-fA-F]{40}", header[:40]),
                    "invalid or truncated FOZ entry")
            tag = int(header[:24], 16)
            _, size, fmt, crc, raw = HEADER.unpack(header)
            require(tag <= 10 and (fmt == 2 or (fmt == 1 and size == raw)),
                    "unknown FOZ tag or encoding")
            require(max(size, raw) <= MAX_RECORD_BYTES, "oversized FOZ entry")
            digest.update(header)
            checksum = 0
            decoder = zlib.decompressobj() if fmt == 2 else None
            remaining = raw
            while size:
                block = f.read(min(size, READ_SIZE))
                require(block, "truncated FOZ payload")
                digest.update(block)
                checksum = zlib.crc32(block, checksum)
                size -= len(block)
                if decoder:
                    remaining -= len(decoder.decompress(block, remaining + 1))
                    require(remaining >= 0, "oversized deflate stream")
            if decoder:
                require(decoder.eof and not decoder.unused_data and not remaining,
                        "incomplete or overlong deflate stream")
            require(not crc or crc == checksum, "FOZ checksum mismatch")
            if tag in TAGS:
                require(raw, "empty pipeline entry (whitelist?)")
                counts[TAGS[tag]] += 1
            key = header[:40].lower()
            require(key not in keys, "duplicate FOZ key")
            keys.add(key)
    require(sum(counts.values()), "no pipelines in archive")
    pipeline_keys = {key for key in keys if int(key[:24], 16) in TAGS}
    return {"sha256": digest.hexdigest(), "pipelines": counts}, pipeline_keys


def native_digest(path):
    with path.open("rb") as f:
        head = f.read(20)
        require(head.startswith(b"\x7fELF\x02\x01") and head[18:20] == b"\xb7\x00",
                f"expected an AArch64 ELF at {path}")
        digest = hashlib.sha256(head)
        for block in iter(lambda: f.read(READ_SIZE), b""):
            digest.update(block)
        return digest.hexdigest()


def environment(root, args):
    # No inherited Vulkan layers, alternative ICDs or read-only FOZ databases.
    # Otherwise "hits" could come from a different cache.
    env = {
        "PATH": os.defpath, "HOME": str(Path.home()), "LC_ALL": "C",
        "VK_DRIVER_FILES": str(args.icd), "VK_LOADER_LAYERS_DISABLE": "~implicit~",
        "MESA_DISK_CACHE_SINGLE_FILE": "1", "MESA_SHADER_CACHE_SHOW_STATS": "1",
        "MESA_SHADER_CACHE_DIR": str(root), "MESA_GLSL_CACHE_DIR": str(root),
    }
    if "XDG_RUNTIME_DIR" in os.environ:
        env["XDG_RUNTIME_DIR"] = os.environ["XDG_RUNTIME_DIR"]
    if args.application:
        env["MESA_DRICONF_EXECUTABLE_OVERRIDE"] = args.application
    if args.cache_size:
        env["MESA_SHADER_CACHE_MAX_SIZE"] = args.cache_size
        env["MESA_GLSL_CACHE_MAX_SIZE"] = args.cache_size
    return env


def invoke(command, root, timeout, args):
    # Replay may have workers holding the pipe open. Bound both elapsed
    # time and bytes, and terminate the entire group on failure.
    deadline = time.monotonic() + timeout
    output = bytearray()
    with subprocess.Popen(command, env=environment(root, args), start_new_session=True,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          stdin=subprocess.DEVNULL) as child:
        try:
            with selectors.DefaultSelector() as selector:
                selector.register(child.stdout, selectors.EVENT_READ)
                while True:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0 or not selector.select(remaining):
                        raise subprocess.TimeoutExpired(command, timeout)
                    block = os.read(child.stdout.fileno(), 65536)
                    if not block:
                        break
                    output.extend(block)
                    require(len(output) <= MAX_LOG_BYTES, "excessive command output")
            status = child.wait(timeout=max(0, deadline - time.monotonic()))
        except BaseException:
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            raise
    text = output.decode("utf-8", errors="replace")
    if args.verbose or status:
        for line in text.splitlines():
            print(ascii(line)[1:-1], file=sys.stderr)
    require(status == 0, f"{command[0]} exited with {status}")
    return text


def probe(args):
    # Resolve the full driver-specific directory from Mesa itself in isolation.
    with tempfile.TemporaryDirectory(prefix="kosm-probe-") as tmp:
        output = invoke([args.vulkaninfo], tmp, PROBE_TIMEOUT, args)
        leaves = list(Path(tmp).glob("mesa_shader_cache_sf/*/kosmickrisp"))
        require(len(leaves) == 1, "expected exactly one native Mesa cache")
        leaf = leaves[0].relative_to(tmp)
    require(re.findall(r"^GPU\d+:", output, re.M) == ["GPU0:"], "ambiguous Vulkan device")
    gpu = {}
    for key in ("driverID", "deviceName", "vendorID", "deviceID", "driverUUID",
                "deviceUUID", "pipelineCacheUUID"):
        values = set(re.findall(rf"^\s*{key}\s*=\s*(.+)$", output, re.M))
        require(len(values) == 1, f"missing or ambiguous {key}")
        gpu[key] = values.pop()
    require(gpu["driverID"] == "DRIVER_ID_MESA_KOSMICKRISP", "wrong Vulkan driver")
    for key in ("driverUUID", "deviceUUID", "pipelineCacheUUID"):
        require(re.fullmatch("[0-9a-f]{32}", gpu[key].replace("-", "")), f"bad {key}")
    require(re.fullmatch("[0-9a-f]{64}", leaf.parent.name) and
            leaf.parent.name.startswith(gpu["pipelineCacheUUID"].replace("-", "")),
            "Vulkan UUID and Mesa cache directory disagree")
    return gpu, leaf


def parse_replay(output, gpu, counts):
    for line in output.splitlines():
        require(line.startswith(("Fossilize INFO:", "MESA: info: disk shader cache:")),
                f"unexpected replay diagnostic: {line}")
    for key in ("vendorID", "deviceID"):
        values = re.findall(rf"^Fossilize INFO:\s+{key}: (0x[0-9a-fA-F]+)$", output, re.M)
        require(len(values) == 1 and int(values[0], 16) == int(gpu[key], 16),
                f"wrong replay {key}")
    for name, count in counts.items():
        values = re.findall(rf"Playing back (\d+) {name} pipelines took ", output)
        require(values == [str(count)], f"incomplete {name} replay, expected {count}")
    durations = re.findall(r"Replayed \d+ objects in (\d+) ms:", output)
    stats = re.findall(r"disk shader cache:\s+hits = (\d+), misses = (\d+)", output)
    require(len(durations) == len(stats) == 1, "missing or ambiguous replay/cache statistics")
    hits, misses = map(int, stats[0])
    require(hits + misses, "no Mesa disk cache activity")
    return {"ms": int(durations[0]), "hits": hits, "misses": misses}


def check_receipt(tmp, uuid, expected):
    # This Fossilize build prints the low nibble first in each UUID byte
    # (init_replayer_cache). Only read its output, never populate a skip list.
    encoded = "".join(pair[::-1] for pair in re.findall("..", uuid.replace("-", "")))
    receipt = tmp / f"r.{encoded}.1.foz"
    require(receipt.is_file() and not receipt.is_symlink() and
            all(path == receipt for path in tmp.glob("r.*.foz")),
            "replay and Vulkan probe pipelineCacheUUID disagree")
    remaining = expected.copy()
    with receipt.open("rb") as f:
        require(f.read(len(MAGIC)) == MAGIC, "bad replay receipt")
        while entry := f.read(HEADER.size):
            require(entry[:40] in remaining and entry[40:] == struct.pack("<4I", 0, 1, 0, 0),
                    "unexpected replay key or receipt format")
            remaining.remove(entry[:40])
    require(not remaining, f"missing {len(remaining)} replay keys")


def cache_files(directory):
    data = directory / "foz_cache.foz"
    idx = directory / "foz_cache_idx.foz"
    index = directory / "index"
    for path in (data, idx, index):
        require(not path.is_symlink() and (not path.exists() or
                (path.is_file() and path.stat().st_nlink == 1)), f"unsafe cache file {path}")
    if not data.exists() and not idx.exists():
        return None
    require(data.exists() and idx.exists(), "incomplete Mesa cache pair")
    for path in (data, idx):
        with path.open("rb") as f:
            require(f.read(len(MAGIC)) == MAGIC, f"bad Mesa cache header in {path}")
    # Mesa's v6 index entries are 40 hex bytes, a header, and a 64-bit offset.
    size = idx.stat().st_size
    require((size - len(MAGIC)) % INDEX_ENTRY.size == 0, "truncated Mesa index")
    if size == len(MAGIC):
        require(data.stat().st_size == len(MAGIC), "missing Mesa index entries")
        return None
    with idx.open("rb") as i, data.open("rb") as d:
        i.seek(-INDEX_ENTRY.size, os.SEEK_END)
        key, length, fmt, crc, raw, offset = INDEX_ENTRY.unpack(i.read(INDEX_ENTRY.size))
        require((length, fmt, crc, raw) == (8, 1, 0, 8) and
                len(MAGIC) + KEY_BYTES <= offset <= data.stat().st_size - METADATA_BYTES,
                "bad Mesa index")
        d.seek(offset - KEY_BYTES)
        require(d.read(KEY_BYTES) == key, "Mesa index/data mismatch")
        length, = struct.unpack("<I", d.read(4))
        require(offset + METADATA_BYTES + length == data.stat().st_size, "incomplete Mesa data")
    if not index.is_file() or not index.stat().st_size:
        return None
    return {"archive": [snapshot(data), snapshot(idx)], "index": snapshot(index)}


def save(path, state):
    with tempfile.NamedTemporaryFile("w", dir=path.parent, delete=False) as tmp:
        try:
            json.dump(state, tmp, sort_keys=True)
            tmp.flush()
            os.fsync(tmp.fileno())
            os.replace(tmp.name, path)
        finally:
            Path(tmp.name).unlink(missing_ok=True)


def warm(args, report, keys, inputs, root):
    manifest = read_json_bytes(args.icd)
    try:
        library = json.loads(manifest)["ICD"]["library_path"]
    except (KeyError, TypeError) as error:
        raise ValueError(f"invalid ICD {args.icd}") from error
    require(isinstance(library, str) and Path(library).is_absolute(),
            "use an ICD with an absolute library_path")
    driver = Path(library)
    require(driver.is_file(), "expected a regular ICD library")
    inputs[driver] = snapshot(driver)
    driver_hash = native_digest(driver)
    gpu, leaf = probe(args)
    target = root / leaf
    require(target.resolve() == target, "symlink in Mesa cache path")
    report.update(cache=str(target), gpu=gpu, driver_sha256=driver_hash)
    identity = {"version": 2, "icd_sha256": hashlib.sha256(manifest).hexdigest(),
                "application": args.application, "cache_size": args.cache_size, **report}
    state_dir = root / ".kosm-warm"
    require(not state_dir.is_symlink(), "symlink in state path")
    state_dir.mkdir(mode=0o700, exist_ok=True)
    marker = state_dir / (report["sha256"] + ".json")
    require(not marker.is_symlink(), "symlink in state file")

    def unchanged():
        require(all(snapshot(p) == before for p, before in inputs.items()),
                "input or runtime changed during warm-up")

    files = cache_files(target)
    if files and not args.force and marker.is_file():
        try:
            previous = json.loads(read_json_bytes(marker))
        except ValueError:
            previous = None
        if previous == {"identity": identity, "files": files}:
            unchanged()
            return {"status": "unchanged"}
    marker.unlink(missing_ok=True)
    command = [args.replay, "--num-threads", str(args.threads), args.db]
    runs = []
    for _ in range(2):
        unchanged()
        with tempfile.TemporaryDirectory(prefix="kosm-replay-") as tmp:
            output = invoke(command + ["--replayer-cache", Path(tmp) / "r"],
                            root, args.timeout, args)
            result = parse_replay(output, gpu, report["pipelines"])
            check_receipt(Path(tmp), gpu["pipelineCacheUUID"], keys)
        runs.append(result)
        after = cache_files(target)
        require(after, "no data in the selected Mesa cache")
        # A hit can update Mesa's separate bookkeeping file. Both FOZ
        # files must be stable, and the next invocation checks all three.
        if not result["misses"] and files and files["archive"] == after["archive"]:
            unchanged()
            save(marker, {"identity": identity, "files": after})
            return {"status": "verified", "runs": runs}
        files = after
    raise ValueError(f"cache did not stabilize: {runs}")


def apply(args, report, keys, inputs):
    require(sys.platform == "linux" and platform.machine() == "aarch64",
            "run --apply natively on Linux AArch64")
    import fcntl

    require(os.geteuid() != 0, "run as the unprivileged user owning the cache")
    require(args.cache_dir.is_absolute(), "use an absolute cache root")
    root = args.cache_dir.resolve(strict=True)
    require(root.is_dir() and root == args.cache_dir, "use the physical cache directory")
    require("mesa_shader_cache_sf" not in root.parts, "use the parent of mesa_shader_cache_sf")
    require(root.stat().st_uid == os.geteuid() and not root.stat().st_mode & 0o022,
            "cache must be owned by this user and not writable by others")
    args.icd = args.icd.resolve(strict=True)
    require(os.pathsep not in str(args.icd), "expected exactly one Vulkan driver manifest")
    args.vulkaninfo = args.vulkaninfo.resolve(strict=True)
    args.replay = args.replay.resolve(strict=True)
    for path in (args.icd, args.replay, args.vulkaninfo):
        require(path.is_file(), f"expected a regular file at {path}")
        inputs[path] = snapshot(path)
    report.update(replay_sha256=native_digest(args.replay),
                  vulkaninfo_sha256=native_digest(args.vulkaninfo), root=str(root))
    fd = os.open(root, os.O_DIRECTORY | os.O_RDONLY | os.O_NOFOLLOW)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        report.update(warm(args, report, keys, inputs, root))
    finally:
        os.close(fd)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("db", type=Path)
    parser.add_argument("--replay", type=Path, help="trusted fossilize-replay executable")
    parser.add_argument("--vulkaninfo", type=Path, help="trusted vulkaninfo executable")
    parser.add_argument("--icd", type=Path, help="KosmicKrisp Vulkan driver manifest")
    parser.add_argument("--cache-dir", type=Path, help="existing absolute MESA_SHADER_CACHE_DIR")
    parser.add_argument("--application", help="optional Mesa executable basename override")
    parser.add_argument("--cache-size", help="optional Mesa cache size, e.g. 2G")
    parser.add_argument("--apply", action="store_true", help="allow writing this cache")
    parser.add_argument("--force", action="store_true", help="recheck even if unchanged")
    parser.add_argument("--verbose", action="store_true", help="print Fossilize logs to stderr")
    parser.add_argument("--threads", type=int, default=3)
    parser.add_argument("--timeout", type=int, default=120, help="seconds per replay")
    args = parser.parse_args()
    start = time.monotonic()
    if args.apply and not all((args.cache_dir, args.replay, args.vulkaninfo, args.icd)):
        parser.error("--apply requires --cache-dir, --icd, --vulkaninfo and --replay")
    if args.force and not args.apply:
        parser.error("--force requires --apply")
    require(1 <= args.threads <= 64 and 1 <= args.timeout <= 3600, "invalid thread count or timeout")
    if args.application is not None:
        require(re.fullmatch(r"[a-zA-Z0-9_][a-zA-Z0-9_.-]{0,127}", args.application),
                "expected an executable basename")
    if args.cache_size is not None:
        require(re.fullmatch(r"[1-9][0-9]{0,4}[KMG]", args.cache_size),
                "expected a positive cache size ending in K, M or G")
    args.db = args.db.resolve(strict=True)
    require(args.db.is_file(), "expected a regular archive")
    inputs = {args.db: snapshot(args.db)}
    report, keys = archive(args.db)
    require(snapshot(args.db) == inputs[args.db], "archive changed during inspection")
    if args.apply:
        apply(args, report, keys, inputs)
    else:
        report["status"] = "dry-run"
    report["elapsed_ms"] = round((time.monotonic() - start) * 1000)
    print(json.dumps(report, sort_keys=True))


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, struct.error, zlib.error, RecursionError,
            subprocess.TimeoutExpired) as error:
        sys.exit(f"warm: {ascii(str(error))}")
