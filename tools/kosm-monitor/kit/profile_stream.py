# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
"""Read individual driver profiles for kosm-live and kosm-apps."""
from collections import Counter, defaultdict
from pathlib import Path
import os
import re
import stat


def regular_file(path, limit):
    fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
    stream = os.fdopen(fd, 'rb')
    info = os.fstat(fd)
    if not stat.S_ISREG(info.st_mode) or info.st_size > limit:
        stream.close()
        raise ValueError(f"{path.name}: expected a bounded regular file")
    return stream


def lines(stream):
    remaining = 1024**3
    while True:
        line = stream.readline(65537)
        if not line:
            return
        remaining -= len(line)
        if len(line) > 65536 or remaining < 0:
            raise ValueError("profile exceeds 64 KiB per line or 1 GiB total")
        yield line


HEADER = re.compile(r"umd process v=1 pid=([1-9]\d*) umd=(arm64|arm64ec|x86) exe=([^\\/\x00-\x1f]+)")
FIELDS = "presents blts draws resources maps unmaps copies updates resolves dispatches indirect queries".split()
STATS = re.compile(r"umd11 stats v=1 pid=(\d+) device=(\d+) phase=(start|present|end) mode=(drawing|counting)" +
                   "".join(r" " + name + r"=(\d+)" for name in FIELDS))
FRAME = re.compile(r"umd12 frame (\d+) \((\d+) us since the last\):(?: (.*))?")
PEAKS = {"most targets", "marks outstanding most", "stand-in pipelines"}
# umd12_stats.c also reports internal waits, durations and omitted work.
# Unknown counters are observations until their semantics are established.
ACTIVITY12 = {
    "execute", "lists", "draws", "indexed draws", "dispatches", "indirect", "target sets",
    "colour clears", "depth clears", "UAV clears", "barriers", "buffer copies", "texture copies",
    "resource copies", "resolves", "heap sets", "table sets", "pipeline sets", "descriptor copy calls",
    "descriptors copied", "signals", "waits", "one-slice views of arrays", "CopyTiles buffer calls",
    "CopyTiles texture calls",
}
RESOURCE12 = re.compile(
    r"umd12 raw +res args: reuse hResource 0x[\da-f]+ offset 0x[\da-f]+ "
    r"type (\d+) width (0x[\da-f]+) height (\d+) depth/array (\d+) mips (\d+) "
    r"format (\d+) samples (\d+)/(\d+) layout \d+ flags 0x[\da-f]+ state 0x[\da-f]+ row major 0x[\da-f]+")
REQUESTS = {
    "d3d11_resource_requests": ("resource", "D3D11 resource requests"),
    "d3d12_resource_requests": ("resource12", "D3D12 resource requests"),
    "d3d12_calls": ("call", "D3D12 creation log entries"),
    "shaders": ("shader", "Shader inputs"),
}
SHADER = re.compile(r"umd12 (.+?) (DXBC|DXIL|container) (\w+_\d+_\d+) bytes \d+ hash 0x[\da-f]+ container \d+")
FORMATS = {2: "RGBA32_FLOAT", 10: "RGBA16_FLOAT", 24: "RGB10A2_UNORM", 26: "RG11B10_FLOAT",
           28: "RGBA8_UNORM", 29: "RGBA8_SRGB", 40: "D32_FLOAT", 45: "D24_UNORM_S8_UINT", 71: "BC1_UNORM",
           77: "BC3_UNORM", 87: "BGRA8_UNORM", 91: "BGRA8_SRGB", 98: "BC7_UNORM", 103: "NV12", 104: "P010"}
FALLBACKS = {
    "umd12 CopyTextureRegion: buffer footprint to buffer footprint left out": "D3D12 CopyTextureRegion footprints omitted",
    "umd12 CopyTiles for textures left out": "D3D12 CopyTiles texture omitted",
    "umd12 ExecuteBundle: bundles are not carried out yet": "D3D12 ExecuteBundle omitted",
    "umd12 cl SetPredication ignored": "D3D12 SetPredication ignored",
    "umd12 ResolveSubresourceRegion: part of a subresource": "D3D12 partial resolve or mode omitted",
    "umd12 stand-in ": "D3D12 substitute pipeline",
}


def fmt(number):
    return f"{number} {FORMATS[number]}" if number in FORMATS else f"DXGI format {number}"


def resource12_label(match):
    kind, width, height, depth, mips, format_id, samples, quality = match.groups()
    width = int(width, 16)
    if kind == "1":
        return f"D3D12 Buffer · {width} bytes"
    dimension = {"2": "Texture1D", "3": "Texture2D", "4": "Texture3D"}.get(kind, f"type {kind}")
    return (f"D3D12 {dimension} · {width}×{height} · depth/array {depth} · mips {mips} · "
            f"{fmt(int(format_id))} · {samples}x samples · quality {quality}")


class ProfileStream:
    """One UMD log, including its header. Source line numbers may have gaps."""

    def __init__(self, name, include_samples=False, repeat_findings=False):
        self.path = Path(name)
        self.include_samples = include_samples
        self.repeat_findings = repeat_findings
        self.header = None
        self.number = 0
        self.counters = Counter()
        self.counts = {key: Counter() for key in (*REQUESTS, "capability_queries")}
        self.evidence = {key: {} for key in (*self.counts, "d3d12")}
        self.issues = {}
        self.seen = {}
        self.devices = {}
        self.frames = 0
        self.frame_numbers = []
        self.last_frame = 0
        self.pressure_line = None
        self.used = set()
        self.events = []

    def _emit(self, kind, name, **details):
        if name.startswith(("D3D12", "umd12 ")):
            api = "D3D12"
        elif name.startswith("DXGI "):
            api = "DXGI"
        elif name.startswith(("winemetal:", "work lost in winemetal")):
            api = "winemetal"
        elif name.startswith("CheckFormatSupport "):
            # check_format_support12 logs via umd_check_format_support
            # before applying the D3D12-specific mask adjustments.
            api = "shared"
        else:
            # Only D3D11 logs CheckMultisampleQualityLevels. Its resource
            # descriptors and older diagnostic strings are also unprefixed.
            api = "D3D11"
        self.events.append(dict(kind=kind, api=api, feature=name, **details))

    def _finding(self, kind, name, **details):
        row = self.issues.setdefault((kind, name), dict(kind=kind, feature=name, first_line=self.number, occurrences=0))
        if not row["occurrences"]:
            if details:
                row["first_details"] = details
                self._emit(kind, name, first_details=details.copy())
            else:
                self._emit(kind, name)
        elif self.repeat_findings:
            self._emit(kind, name, occurrence=row["occurrences"] + 1)
        row["occurrences"] += 1

    def _use(self, name, **sample):
        # A first-call marker and the next frame can prove the same use.
        key = (name, sample.get("device"))
        if key not in self.used:
            self.used.add(key)
            if name.startswith("D3D12 ") and name[6:] not in ACTIVITY12:
                self._emit("observation", name, **sample)
            else:
                self._emit("use", name, **sample)

    def _observe(self, name, call=False):
        if name not in self.seen:
            self.seen[name] = self.number
            if call:
                self._use(name)
            else:
                self._emit("observation", name)

    def _record(self, group, name):
        self.counts[group][name] += 1
        if name not in self.evidence[group]:
            self.evidence[group][name] = self.number
            self._emit("query" if group == "capability_queries" else "request", name, group=group)

    def feed(self, number, line):
        """Consume a complete decoded line. Emit first evidence, retain counts."""
        path = self.path
        if number <= self.number or "\n" in line or "\r" in line:
            raise ValueError(f"{path}:{number}: expected one new profile line")
        if not self.header:
            header = HEADER.fullmatch(line)
            if number != 1 or not header:
                raise ValueError(f"{path}: expected a per-process Kosmodrom profile header")
            self.header = header.groups()
            self.number = number
            pid, machine, exe = self.header
            return [dict(kind="process", api="umd", feature=exe, pid=int(pid), umd=machine)]
        pid = self.header[0]
        self.number = number
        self.events = []
        if line.startswith("umd process "):
            raise ValueError(f"{path}:{number}: mixed process logs")
        # A heap allocation can produce several verbose address/placement
        # lines in addition to the actual descriptor. Avoid a full scan.
        if line.startswith(("umd12 raw ", "umd12 placed ")) and " bytes " not in line:
            if m := RESOURCE12.fullmatch(line):
                self._record("d3d12_resource_requests", resource12_label(m))
                self._observe("D3D12")
            return self.events
        if line.startswith("umd11 stats "):
            m = STATS.fullmatch(line)
            if not m or m[1] != pid:
                raise ValueError(f"{path}:{number}: invalid device sample or process")
            device, phase, mode = int(m[2]), m[3], m[4]
            old = self.devices.get(device)
            if old and (phase == "start" or old["phase"] == "end" or old["mode"] != mode):
                raise ValueError(f"{path}:{number}: inconsistent device lifetime")
            values = dict(zip(FIELDS, map(int, m.groups()[4:])))
            if mode == "counting":
                values = {k: values[k] for k in FIELDS[:4]}
                if not old:
                    self._finding("fallback", "D3D11 counting device without rendering")
            self.devices[device] = dict(device=device, mode=mode, phase=phase, counters=values, line=number)
            self._observe("D3D11")
            if mode == "drawing":
                for key, value in values.items():
                    if value:
                        self._use("D3D11 " + key, device=device, value=value)
        elif line.startswith("umd11 counted "):
            m = re.fullmatch(r"umd11 counted pid=(\d+) device=([1-9]\d*) feature=(occlusion(?:_predicate)?)", line)
            if not m or m[1] != pid:
                raise ValueError(f"{path}:{number}: invalid counted visibility query or process")
            self._observe("D3D11")
            self._observe(f"D3D11 {m[3]} · counted (DXMT) (device {m[2]})", call=True)
        elif line.startswith("umd11 fallback "):
            m = re.fullmatch(r"umd11 fallback pid=(\d+) device=(\d+) feature=(\w+)", line)
            if not m or m[1] != pid:
                raise ValueError(f"{path}:{number}: invalid fallback or process")
            self._finding("fallback", f"D3D11 {m[3]} (device {m[2]})")
            self._observe("D3D11")
        elif m := re.fullmatch(r"umd12 fallback ResolveQueryData (\w+)", line):
            self._observe("D3D12")
            self._finding("fallback", "D3D12 ResolveQueryData " + m[1])
        elif m := re.fullmatch(r"umd12 (timestamp|occlusion) queries: (.+)", line):
            self._observe(f"D3D12 {m[1]} heap · {m[2]}")
        elif m := SHADER.fullmatch(line):
            api = "D3D11" if m[1].startswith("D3D11 ") else "D3D12"
            self._observe(api)
            self._record("shaders", f"{api} {m[2]} {m[3]}")
        elif m := FRAME.fullmatch(line):
            # Reject the entire sample before exposing any of its counters.
            sample = {}
            for item in (m[3] or "").rstrip(", ").split(", "):
                if not item:
                    continue
                pair = re.fullmatch(r"(.+) (\d+)", item)
                if not pair:
                    raise ValueError(f"{path}:{number}: malformed frame counter")
                key, value = pair[1], int(pair[2])
                if key in sample:
                    raise ValueError(f"{path}:{number}: duplicate frame counter {key}")
                sample[key] = value
            self._observe("D3D12")
            self.frames += 1
            frame = int(m[1])
            self.last_frame = max(self.last_frame, frame)
            if self.include_samples:
                self.frame_numbers.append(frame)
            for key, value in sample.items():
                peak = key in PEAKS
                # Cite the first positive sample or the first occurrence of the peak.
                previous = self.counters[key]
                if key not in self.counters or (value > previous and (peak or previous == 0)):
                    self.evidence["d3d12"][key] = number
                self.counters[key] = max(previous, value) if peak else previous + value
                if value and not previous:
                    if peak:
                        self._emit("peak", "D3D12 " + key, value=value, frame=frame)
                    elif key != "marks completed by timeout":
                        self._use("D3D12 " + key, value=value, frame=frame)
                if key == "marks completed by timeout" and value:
                    self._finding("failure", "D3D12 completion timeout")
                if key == "stand-in pipelines" and value:
                    self._finding("fallback", "D3D12 frame reports substitute pipelines")
        elif m := re.fullmatch(r"CreateResource fmt,samples,w,h (0x[\da-f]+)", line):
            v = int(m[1], 16)
            self._record("d3d11_resource_requests", f"{fmt(v >> 48)} · {(v >> 40) & 255}x samples")
            self._observe("D3D11")
        elif m := re.fullmatch(r"umd12 CreateCommandQueue type (0x[\da-f]+)", line):
            self._record("d3d12_calls", f"D3D12 CreateCommandQueue type {int(m[1], 16)}")
            self._observe("D3D12")
        elif m := re.fullmatch(r"umd12 CreateQueryHeap type (\d+) count \d+", line):
            self._record("d3d12_calls", f"D3D12 CreateQueryHeap type {m[1]}")
            self._observe("D3D12")
        elif m := re.fullmatch(r"umd12 reserved resource (\d+)x(\d+)x(\d+) format (\d+) made committed "
                               r"\(stand-in\) hr=(0x[\da-fA-F]{1,8})", line):
            failed = int(m[5], 16) & 0x80000000
            label = "D3D12 committed backing for reserved resource"
            self._finding("failure" if failed else "fallback", label + (f" failed {m[5]}" if failed else ""),
                          width=int(m[1]), height=int(m[2]), depth_or_array=int(m[3]), format=int(m[4]))
            self._observe("D3D12")
        elif m := re.fullmatch(r"umd12 tile request range mask (\d+)", line):
            mask = int(m[1])
            if mask > 31:
                raise ValueError(f"{path}:{number}: invalid tile request mask")
            for bit, kind in enumerate(("sequential", "NULL", "SKIP", "REUSE_SINGLE_TILE", "unknown")):
                if mask & (1 << bit):
                    self._observe("D3D12 UpdateTileMappings requested · " + kind)
            self._observe("D3D12")
        elif m := re.fullmatch(r"umd12 UpdateTileMappings emulated first (\d+) tiles (\d+) "
                               r"saved (\d+) cleared (\d+) restored (\d+)", line):
            first, tiles, saved, cleared, restored = map(int, m.groups())
            if (not tiles or saved > cleared or cleared > min(tiles, 16) or
                    restored > min(tiles, 16) or (cleared and restored)):
                raise ValueError(f"{path}:{number}: inconsistent emulated tile counts")
            action = "NULL" if cleared else "restore" if restored else "identity"
            self._finding("fallback", f"D3D12 UpdateTileMappings emulated ({action})",
                          first=first, tiles=tiles, saved=saved, cleared=cleared, restored=restored)
            self._observe("D3D12")
        elif m := re.fullmatch(r"umd12 tile remap disabled mode (\d+) regions (\d+) ranges (\d+) heap [01]", line):
            self._finding("fallback", "D3D12 tile remap disabled",
                          mode=int(m[1]), regions=int(m[2]), ranges=int(m[3]))
            self._observe("D3D12")
        elif m := re.fullmatch(r"umd12 UpdateTileMappings regions (\d+) ranges (\d+) "
                               r"\(all committed, nothing to do\)", line):
            self._finding("fallback", "D3D12 UpdateTileMappings skipped (all committed)",
                          regions=int(m[1]), ranges=int(m[2]))
            self._observe("D3D12")
        elif line == "umd12 CopyTileMappings (all committed, nothing to do)":
            self._finding("fallback", "D3D12 CopyTileMappings skipped (all committed)")
            self._observe("D3D12")
        elif m := re.fullmatch(r"CheckFormatSupport format, answer (0x[\da-f]+)", line):
            v = int(m[1], 16)
            self._record("capability_queries", f"CheckFormatSupport {fmt(v >> 32)} mask 0x{v & 0xffffffff:x}")
        elif m := re.fullmatch(r"CheckMultisampleQualityLevels format, samples, levels (0x[\da-f]+)", line):
            v = int(m[1], 16)
            self._record("capability_queries", f"CheckMultisampleQualityLevels {fmt(v >> 32)} {(v >> 8) & 0xffffff}x levels {v & 255}")
        elif m := re.match(r"umd12 GetCaps (\w+) \(\d+\) size \d+ info \S+ hr=(\S+)", line):
            self._record("capability_queries", f"D3D12 {m[1]} {m[2]}")
        elif m := re.match(r"umd12 GetCaps unhandled (.+)", line):
            self._record("capability_queries", f"D3D12 unhandled {m[1]}")
        elif m := re.match(r"umd12 AllocationInfo type \d+ .*? format (\d+) samples (\d+)", line):
            self._record("capability_queries", f"D3D12 allocation {fmt(int(m[1]))} {m[2]}x samples")
        elif m := re.fullmatch(r"umd12 STUB first called: (.+)", line):
            self._finding("stub", "D3D12 " + m[1])
        elif m := re.fullmatch(r"first call of (table slot|DXGI table entry .*?) (0x[\da-f]+)", line):
            api = "DXGI" if m[1].startswith("DXGI") else "D3D11"
            self._finding("stub", f"{api} slot {int(m[2], 16)}")
        elif m := re.fullmatch(r"umd11 FAIL (.+) hr=(0x[\da-f]+) runtime=(0x[\da-f]+)", line):
            self._finding("failure", f"D3D11 {m[1]} {m[2]} (runtime {m[3]})")
        elif m := re.match(r"umd12 FAIL (.+?)(?: hr=(0x[\da-f]+)|:|$)", line):
            self._finding("failure", "D3D12 " + m[1] + (" " + m[2] if m[2] else ""))
        elif line.startswith(("umd12 ResolveQueryData: query type ", "umd12 WriteBufferImmediate: inner list")):
            self._finding("failure", line)
        elif m := re.fullmatch(r"umd12 first (.+?): .*", line):
            self._observe("D3D12")
            self._observe("D3D12 " + m[1], call=True)
        elif m := re.fullmatch(r"umd async: ends: \d+ presents, \d+ bound waits, (\d+) timeouts, (\d+) failed signals", line):
            if int(m[1]) or int(m[2]):
                self._finding("failure", f"D3D11 {m[1]} timeouts, {m[2]} failed signals")
        elif m := re.fullmatch(r"winemetal: KOSM_OPEN failed values=262144 status=0xc000009a "
                               r"header=0xc000009a block=([1-9]\d*)", line):
            self.pressure_line = number
            self._finding("fallback", line, block_bytes=int(m[1]))
        elif m := re.fullmatch(r"first blt: PresentCb returned (0x[\da-fA-F]+)", line):
            self._observe(line)
            if int(m[1], 16) & 0x80000000:
                self._finding("failure", line)
        elif line.startswith(("winemetal: KOSM_OPEN ok ", "first blt: ")):
            # Only the smaller allocation succeeded. A later "unusable"
            # message or a rendering failure is still a separate finding.
            if self.pressure_line == number - 1 and re.fullmatch(
                    r"winemetal: KOSM_OPEN ok ctx=\d+ version=0x[\da-f]+ values=65536 block=[1-9]\d* ring=262144", line):
                self._emit("recovery", "winemetal: KOSM_OPEN ok values=65536", previous_line=self.pressure_line)
            self._observe(line)
        elif line.startswith(("winemetal: KOSM_OPEN failed ", "winemetal: KOSM_OPEN unusable ",
                              "winemetal: FAILED: D3DKMT",
                              "winemetal: FAILED: no adapter", "winemetal: FAILED: gdi32",
                              "winemetal: FAILED: LoadLibrary gdi32", "winemetal: FAILED: kosm ctx ",
                              "work lost in winemetal", "umd12 inner: device removed", "CreateDevice refused",
                              "Map failed ", "NV12 readback Map failed ", "umd12 CreateHeapAndResource failed ",
                              "umd12 cl Close failed ", "CreateDevice pid=")):
            self._finding("fallback" if "drawing disabled" in line else "failure", line)
        elif line.startswith(("OpenAdapter10_2 ", "CreateDevice interface ")):
            self._observe("D3D11")
        elif line.startswith(("umd12 OpenAdapter12", "umd12 CreateDevice:")):
            self._observe("D3D12")
        else:
            for prefix, feature in FALLBACKS.items():
                if line.startswith(prefix):
                    self._finding("fallback", feature)
                    break
        return self.events

    def snapshot(self):
        """Keep earlier snapshots independent of subsequent lines."""
        if not self.header:
            raise ValueError(f"{self.path}: missing profile header")
        pid, machine, exe = self.header
        d3d12 = dict(sampled_frames=self.frames, last_sample=self.last_frame, counters=dict(self.counters))
        if self.include_samples:
            d3d12["frame_numbers"] = self.frame_numbers.copy()
        return dict(log=self.path.name, exe=exe, pid=int(pid), umd=machine, truncated_line=False,
                    observed=sorted(self.seen), first_lines=self.seen.copy(),
                    d3d11_devices=list(self.devices.values()),
                    **{key: dict(self.counts[key]) for key in REQUESTS}, d3d12=d3d12,
                    capability_queries=dict(self.counts["capability_queries"]),
                    findings=[row.copy() for row in self.issues.values()],
                    evidence_lines={key: lines.copy() for key, lines in self.evidence.items()})


def profile(path, include_samples=False):
    parser = ProfileStream(path, include_samples)
    incomplete = False
    with regular_file(path, 1024**3) as stream:
        records = lines(stream)
        raw_header = next(records, b"")
        if raw_header and not raw_header.endswith(b"\n"):
            raise ValueError(f"{path}: incomplete process header")
        parser.feed(1, raw_header.decode("utf-8").rstrip("\r\n"))
        for number, raw in enumerate(records, 2):
            if not raw.endswith(b"\n"):
                incomplete = True
                break
            parser.feed(number, raw.decode("utf-8", errors="replace").rstrip("\r\n"))
    row = parser.snapshot()
    row["truncated_line"] = incomplete
    return row


def read_profiles(paths, compare=False):
    if compare and len(paths) != 2:
        raise ValueError("--compare needs two paths, BEFORE and AFTER")
    inputs = []
    for path in paths:
        if path.is_dir():
            logs = []
            for file in path.glob("umd-*.log"):
                if len(logs) >= 128:
                    raise ValueError("too many profiles")
                logs.append(file)
            if not logs:
                raise ValueError(f"{path}: no umd-*.log profiles found")
        else:
            logs = [path]
        if len(logs) > 128 or any(file.is_symlink() for file in logs):
            raise ValueError("expected at most 128 regular profiles")
        inputs.append({file.absolute() for file in logs})

    # Keep one copy of overlapping directory/file arguments. Only disclose
    # enough of each directory suffix to tell the scenes apart.
    logs = sorted(set.union(*inputs))
    if len(logs) > 128:
        raise ValueError("too many profiles")
    folders = {path.parent for path in logs}
    if compare:
        if len(folders) != 2 or any(len({p.parent for p in group}) != 1 for group in inputs):
            raise ValueError("--compare needs two distinct scene folders")
        logs = sorted(inputs[0]) + sorted(inputs[1])
    labels = {folder: folder.name or folder.anchor for folder in folders}
    for depth in range(2, max(len(folder.parts) for folder in folders) + 1):
        counts = Counter(labels.values())
        if len(counts) == len(labels):
            break
        for folder, label in labels.items():
            if counts[label] > 1:
                labels[folder] = Path(*folder.parts[-depth:]).as_posix()
    return [dict(profile(path, include_samples=compare), scene=labels[path.parent]) for path in logs]
