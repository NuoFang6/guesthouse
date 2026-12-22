# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
"""Read an explicitly selected evdev joystick. Never grab it or open it for output."""
import fcntl
import os
from pathlib import Path
import re
import stat
import struct

# Linux input-event-codes.h. Deliberately omit keyboards, mice and touchpads.
BUTTONS = (set(range(0x100, 0x110)) | set(range(0x120, 0x140)) |
           set(range(0x220, 0x224)) | set(range(0x2c0, 0x2e8)))
FACE = {304: 0x1000, 305: 0x2000, 307: 0x4000, 308: 0x8000}
STANDARD = {**FACE, 310: 0x100, 311: 0x200, 314: 32, 315: 16,
            316: 1024, 317: 64, 318: 128, 544: 1, 545: 2, 546: 4, 547: 8}
XUSB = struct.Struct("<BBHBBhhhh6x")
HID = struct.Struct("<HBhhhhBB")
FULL = struct.Struct("<96s64i")


def probe(number, length, fd):
    # _IOR('E', number, length) on Linux x86-64 and arm64.
    return fcntl.ioctl(fd, 0x80004500 | (length << 16) | number, bytes(length))


def bits(data):
    return {8 * i + b for i, x in enumerate(data) for b in range(8) if x & (1 << b)}


def button_map(keys, face=None):
    if not (keys & set(range(288, 320))):
        raise ValueError("No gamepad buttons")
    standard = STANDARD.copy()
    if face:
        for code in FACE:
            del standard[code]
        standard.update(zip(face, FACE.values()))
    mapping = {k: v for k, v in standard.items() if k in keys}
    used = set(mapping.values())
    unused = sorted((keys & BUTTONS) - set(mapping) - {312, 313})
    for mask in (4096, 8192, 16384, 32768, 256, 512, 32, 16, 64, 128):
        if unused and mask not in used:
            mapping[unused.pop(0)] = mask
    return mapping


def encode(keys, axes, mapping, layout=None):
    """One full-state sample. Axis entries are (value, minimum, maximum)."""
    keys = keys & BUTTONS
    def axis(code, invert=False):
        if code not in axes:
            return 0
        value, lo, hi = axes[code]
        if hi <= lo:
            return 0
        offset = max(lo, min(value, hi)) - lo
        if invert:
            offset = hi - lo - offset
        return round(offset * 65535 / (hi - lo)) - 32768

    def trigger(code, digital):
        if digital in keys:
            return 255
        if code not in axes:
            return 0
        value, lo, hi = axes[code]
        return max(0, min(255, round(255 * (value - lo) / (hi - lo)))) if hi > lo else 0

    buttons = 0
    for k in keys:
        buttons |= mapping.get(k, 0)
    hx, hy = (axes.get(i, (0,))[0] for i in (16, 17))
    buttons |= (4 if hx < 0 else 8 if hx > 0 else 0) | (1 if hy < 0 else 2 if hy > 0 else 0)
    rx, ry, lt, rt = 3, 4, 2, 5
    lx, ly = 0, 1
    if layout:
        lx, ly, rx, ry, lt, rt = layout["axes"]
    else:
        if not {3, 4} <= axes.keys() and {2, 5} <= axes.keys() and (
                {9, 10} <= axes.keys()
                or (axes[2][1] < 0 and axes[5][1] < 0)):
            rx, ry, lt, rt = 2, 5, 10, 9
        elif {9, 10} <= axes.keys():
            lt, rt = 10, 9
    main = XUSB.pack(0, 20, buttons, trigger(lt, 312), trigger(rt, 313),
                     axis(lx), axis(ly, True), axis(rx), axis(ry, True))
    raw = FULL.pack(sum(1 << k for k in keys).to_bytes(96, "little"),
                    *(axes.get(i, (0,))[0] for i in range(64)))
    return main, raw


def hid_report(frame):
    """Convert the same mapped controls into a generic USB HID gamepad."""
    _, _, flags, lt, rt, x, y, rx, ry = XUSB.unpack(frame)
    # Face, shoulders, select/start, stick clicks, guide. Neutral or opposing D-pad = 8.
    masks = (4096, 8192, 16384, 32768, 256, 512, 32, 16, 64, 128, 1024)
    buttons = sum(1 << i for i, mask in enumerate(masks) if flags & mask)
    hat = {1: 0, 9: 1, 8: 2, 10: 3, 2: 4, 6: 5, 4: 6, 5: 7}.get(flags & 15, 8)
    return HID.pack(buttons, hat, x, min(32767, -y), rx, min(32767, -ry), lt, rt)


def compatible(layout, keys, axes):
    if layout and len(set(layout["face"])) == 4 and len(set(layout["axes"])) == 6:
        if set(layout["face"]) <= (keys & BUTTONS) and set(layout["axes"]) <= axes:
            return layout
    return None


class Pad:
    def __init__(self, root, model, layout=None):
        found = []
        for link in Path("/sys/class/input").glob("event[0-9]*"):
            interface = link.resolve(strict=True)
            if root not in interface.parents:
                continue
            if not re.fullmatch(r"event[0-9]+", link.name):
                continue
            parent = interface.parent
            bitmap = (parent / "capabilities/key").read_text().strip().split()
            keys = sum(int(word, 16) << (64 * i) for i, word in enumerate(reversed(bitmap)))
            if keys & (((1 << 32) - 1) << 288) and not (keys & ((1 << 256) - 2)):
                found.append(link)
        self.link, = found
        self.node = self.link.resolve(strict=True)
        self.fd = os.open("/dev/input/" + self.link.name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
        try:
            self.check()
            _, vid, pid, _ = struct.unpack("=4H", probe(2, 8, self.fd))
            if f"{vid:04x}:{pid:04x}" != model:
                raise ValueError("Controller identity changed")
            self.keys = bits(probe(0x21, 96, self.fd))
            self.axes = bits(probe(0x23, 8, self.fd))
            if not self.axes or any(0 < k < 256 for k in self.keys):
                raise ValueError("Not a dedicated joystick")
            self.layout = compatible(layout, self.keys, self.axes)
            self.mapping = button_map(self.keys, self.layout["face"] if self.layout else None)
        except BaseException:
            self.close()
            raise

    def check(self):
        info = os.fstat(self.fd)
        if not stat.S_ISCHR(info.st_mode) or self.link.resolve(strict=True) != self.node or (
                self.link / "dev").read_text().strip() != f"{os.major(info.st_rdev)}:{os.minor(info.st_rdev)}":
            raise ValueError("Controller changed")

    def sample(self):
        # Full snapshots also recover from SYN_DROPPED without stuck buttons.
        pressed = bits(probe(0x18, 96, self.fd)) & self.keys
        axes = {i: struct.unpack("=6i", probe(0x40 + i, 24, self.fd))[:3] for i in self.axes}
        return encode(pressed, axes, self.mapping, self.layout)

    def close(self):
        os.close(self.fd)
