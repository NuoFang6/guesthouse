# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
# Usage with kosm-live: --scene-pid PID|root [--frame-log FILE] [--engine-log FILE]
"""Opt-in live evidence. PID association is supplied by the operator."""
import os
from pathlib import Path
import re
import stat
import time

# Framecount centre hashes or the metrics-only reader with dark-pixel count.
FRAME = re.compile(rb"fps uptime_ns=([0-9]{1,20}) seq=([0-9]{1,20}) generation=([0-9]{1,10}) "
                   rb"hash=([0-9a-f]{16}|invalid)(?: dark_permille=([0-9]{1,4}))?")
GODOT = re.compile(rb"Project FPS: ([0-9]{1,5}) \([0-9]{1,6}(?:\.[0-9]{1,6})? mspf\)")
# Unity sometimes starts the next fixed message on the same line.
UNITY = re.compile(rb"d3d12: failed to create D3D11On12 device \((0x[89a-fA-F][0-9a-fA-F]{7})\)\."
                   rb"(?:GfxDevice: creating device client; threaded=[01]; jobified=[01])?")
SECOND = 1_000_000_000


def add_scene_args(parser):
    group = parser.add_argument_group("optional scene evidence (operator-assigned, no window detection)")
    group.add_argument("--scene-pid", help="game PID or root for the launched EXE")
    group.add_argument("--frame-log", type=Path, help="follow new framecount centre metrics (WIN11_SCENE_CENTER=1)")
    group.add_argument("--engine-log", type=Path, help="follow new Godot FPS or Unity D3D11On12 failure lines")


class Tail:
    """Follow an explicitly chosen regular file. Do not copy paths or old lines."""
    def __init__(self, path):
        self.path = path
        self.identity = None
        self.offset = 0
        self.pending = b""
        self.skip = False
        self.read(initial=True)

    def read(self, initial=False):
        try:
            fd = os.open(self.path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
        except FileNotFoundError:
            if self.identity is None:
                return []
            raise
        with os.fdopen(fd, "rb") as stream:
            meta = os.fstat(fd)
            if not stat.S_ISREG(meta.st_mode):
                raise ValueError("Expected a regular scene log")
            identity = meta.st_dev, meta.st_ino
            if (self.identity is not None and self.identity != identity) or meta.st_size < self.offset:
                raise ValueError("Scene log replaced or truncated")
            self.identity = identity
            if initial:
                self.offset = meta.st_size
                if self.offset:
                    stream.seek(self.offset - 1)
                    self.skip = stream.read(1) != b"\n"
                return []
            stream.seek(self.offset)
            block = stream.read(65536)
            self.offset += len(block)
        lines = (self.pending + block).split(b"\n")
        self.pending = lines.pop()
        if self.skip and lines:
            lines.pop(0)
            self.skip = False
        if self.skip or len(self.pending) > 256:
            self.pending = b""
            self.skip = True
        return [line.rstrip(b"\r") for line in lines if len(line) <= 256]


class Centre:
    """Report transitions. Gaps and invalid samples break continuity."""
    def __init__(self):
        self.previous = None
        self.invalid = False

    def sample(self, line):
        match = FRAME.fullmatch(line)
        if not match:
            if not line.startswith(b"fps "):
                return
            return self.invalidate()
        now, seq, generation = map(int, match.groups()[:3])
        digest = match[4]
        dark = int(match[5]) if match[5] else None
        if not now or digest == b"invalid" or (dark is not None and dark > 1000):
            return self.invalidate()
        details = dict(seq=seq, uptime_ns=now, generation=generation)
        if dark is not None:
            details["dark_permille"] = dark
        reason = None
        if self.previous is not None:
            last, previous_seq, previous_generation, old_hash = self.previous
            if generation != previous_generation or now <= last or seq <= previous_seq:
                reason = "centre_discontinuity"
            elif seq != previous_seq + 1 or now - last > SECOND:
                reason = "centre_gap"
                details.update(missing_sequences=seq - previous_seq - 1, elapsed_ns=now - last)
        if reason or self.previous is None:
            self.since = now
            self.state = None
        elif digest != old_hash:
            self.since = now
        self.previous = now, seq, generation, digest
        self.invalid = False
        # A pause or loading screen can also explain these observations.
        if dark is not None and dark >= 990:
            state = "dark"
        elif now - self.since >= SECOND:
            state = "still"
        elif self.state is None:
            state = "sample"
        elif self.since == now:
            state = "changing"
        else:
            return
        if not reason and state == self.state:
            return
        self.state = state
        if state == "still":
            details["unchanged_since_ns"] = self.since
        return dict(feature=reason or "centre_" + state, state=state, **details)

    def invalidate(self):
        self.previous = None
        if not self.invalid:
            self.invalid = True
            return dict(feature="centre_invalid")


class Scene:
    def __init__(self, args):
        self.pid = args.scene_pid
        self.sources = {}
        if not (args.frame_log or args.engine_log):
            if self.pid is not None:
                raise ValueError("--scene-pid requires --frame-log or --engine-log")
            return
        if self.pid != "root":
            if not re.fullmatch(r"[1-9][0-9]{0,9}", str(self.pid)) or int(self.pid) > 0xffffffff:
                raise ValueError("Provide --scene-pid PID or --scene-pid root for scene logs")
            self.pid = int(self.pid)
        if args.frame_log:
            self.sources["image"] = Tail(args.frame_log)
            self.centre = Centre()
            self.last_seen = time.monotonic()
        if args.engine_log:
            self.sources["engine"] = Tail(args.engine_log)

    def poll(self):
        events = []
        for kind, source in list(self.sources.items()):
            start = len(events)

            def emit(**fields):
                events.append(dict(kind=kind, pid=self.pid, attribution="manual", **fields))

            try:
                lines = source.read()
            except (OSError, ValueError):
                emit(feature="source_lost")
                del self.sources[kind]
                continue
            for line in lines:
                if len(events) - start >= 64:
                    emit(feature="source_overflow")
                    del self.sources[kind]
                    break
                if kind == "image":
                    if line.startswith(b"fps "):
                        self.last_seen = time.monotonic()
                    event = self.centre.sample(line)
                    if event:
                        emit(**event)
                elif match := GODOT.fullmatch(line):
                    emit(feature="godot_fps", engine_fps=int(match[1]))
                elif match := UNITY.fullmatch(line):
                    emit(feature="d3d11on12_creation_failed", hresult=match[1].decode().lower())
            if (kind == "image" and self.last_seen is not None and
                    time.monotonic() - self.last_seen >= 2):
                emit(feature="centre_no_samples")
                self.centre = Centre()
                self.last_seen = None
        return events
