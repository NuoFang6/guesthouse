#!/usr/bin/env python3
# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
"""Usage: python3 compare.py run OUT [--icd MANIFEST] or check OUT [REFERENCE]."""

import argparse
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
SIDE = 64
PIXELS = SIDE * SIDE
PLANE = PIXELS * 4
CASES = ("nearest", "linear", "edge", "manual")
PREPASSES = ("invariant", "mixed", "mixed-on", "mixed-off")
SHADERS = {
    "strips": ("strips.vert",),
    "invariant": ("strips.vert", "-DPREPASS", "-DINVARIANT"),
    "mixed": ("strips.vert", "-DPREPASS"),
    "mask": ("mask.frag",),
    "edge": ("mask.frag", "-DEDGE"),
    "manual": ("mask.frag", "-DEDGE", "-DMANUAL"),
}


def build(work):
    compiler = shutil.which("glslangValidator") or shutil.which("glslang")
    if not compiler:
        raise ValueError("Install glslang to compile the test shaders")
    subprocess.run(["cc", "-std=c11", "-O2", "-Wall", "-Wextra", HERE / "draw.c",
                    "-lvulkan", "-o", "draw"], cwd=work, timeout=60, check=True)
    for name, (source, *flags) in SHADERS.items():
        binary = name + ".spv"
        subprocess.run([compiler, "-V", "--quiet", *flags, HERE / source, "-o", binary],
                       cwd=work, timeout=15, check=True)
        if shutil.which("spirv-val"):
            subprocess.run(["spirv-val", binary], cwd=work, timeout=15, check=True)


def capture(out, icd):
    if sys.byteorder != "little":
        raise ValueError("The D32 capture format requires a little-endian guest")
    env = os.environ.copy()
    env.pop("vs_position_always_invariant", None)
    if icd:
        env.pop("VK_ICD_FILENAMES", None)
        env["VK_DRIVER_FILES"] = str(icd.resolve(strict=True))
    with tempfile.TemporaryDirectory() as work:
        build(work)
        out.mkdir(parents=True, exist_ok=False)
        # Each process opens a fresh device so driver settings take effect.
        for name in (*CASES, "edge-repeat", *PREPASSES):
            mode = name.split("-")[0]
            options = {}
            if name in ("mixed-on", "mixed-off"):
                options["vs_position_always_invariant"] = "true" if name == "mixed-on" else "false"
            with (out / (name + ".bin")).open("xb") as data:
                subprocess.run(["./draw", mode], cwd=work, env={**env, **options},
                               stdout=data, timeout=15, check=True)


def ideal(x, y, mode):
    """Strip geometry and the clamped alpha texture at the pixel centre."""
    inside = (x + 0.5 - (y + 0.5) / 8) % 8 < 3
    band = y // 16
    edge = mode in ("edge", "manual")
    dx = (510 + band) / 1024 if edge else (0, 0.25, 0.375, 0.625)[band]

    def texel(i, j):
        j = min(j, SIDE - 1)
        phase = (min(i, SIDE - 1) - j // 8) % 8
        return float(phase == 1 or (phase == 2 and bool(j & 4)))

    def row(j):
        return texel(x, j) * (1 - dx) + texel(x + 1, j) * dx

    alpha = texel(x + int(dx > 0.5), y) if mode == "nearest" else 0.75 * row(y) + 0.25 * row(y + 1)
    return inside, alpha, 0.5 if edge else 33 / 64


def valid(pixel, mode, inside, alpha, cutoff):
    blue, green, red, magnified, depth = pixel
    if (blue, green, depth) not in ((255, 0, 0.5), (0, 255, 0.75)):
        return False
    if green and not inside:
        return False
    tolerance = 1 if mode in ("linear", "edge") else 0
    if abs(red - round(255 * alpha)) > tolerance:
        return False
    # Near the hardware cutoff, the coverage decision can differ between
    # samplers. The magnified sample must still explain that decision.
    if mode == "edge" and abs(alpha - cutoff) <= 1 / 256:
        return not inside or bool(green) == (magnified >= 128)
    level = round(255 * min(1, max(0, 0.5 + 128 * (alpha - 0.5))))
    return magnified == level and bool(green) == (inside and alpha >= cutoff)


def read(folder, name):
    path = folder / (name + ".bin")
    with path.open("rb") as source:
        raw = source.read(2 * PLANE + 1)
    if len(raw) != 2 * PLANE:
        raise ValueError(f"{path} must contain exactly {2 * PLANE} bytes")
    return raw


def pixels(raw):
    for offset in range(0, PLANE, 4):
        yield (*raw[offset:offset + 4], struct.unpack_from("<f", raw, PLANE + offset)[0])


def changes(first, second, start):
    return sum(first[i:i + 4] != second[i:i + 4] for i in range(start, start + PLANE, 4))


def inspect(folder, require_invariance):
    cases = {name: read(folder, name) for name in CASES}
    failures = 0
    for name, raw in cases.items():
        errors = front = 0
        for index, pixel in enumerate(pixels(raw)):
            y, x = divmod(index, SIDE)
            front += bool(pixel[1])
            if not valid(pixel, name, *ideal(x, y, name)):
                if errors < 3:
                    print(f"  {name} ({x},{y}) BGRA and depth {pixel}")
                errors += 1
        print(f"{name}  visible={front} errors={errors}")
        failures += errors
    repeat = read(folder, "edge-repeat") == cases["edge"]
    print("repeat  identical" if repeat else "repeat  CHANGED")
    failures += not repeat
    for name in PREPASSES:
        raw = read(folder, name)
        colour = changes(cases["linear"], raw, 0)
        depth = changes(cases["linear"], raw, PLANE)
        strict = name == "invariant" or (require_invariance and name != "mixed-off")
        print(f"{name}  colour_diff={colour} depth_diff={depth}" + ("" if strict else " (control)"))
        # Both depth passes use the same explicitly invariant shader.
        # Only the colour pass can legitimately differ in a mixed control.
        failures += depth
        if strict:
            failures += colour
    return cases, failures


def compare(first, second):
    failures = 0
    for name in CASES:
        mask = depth = alpha = 0
        for a, b in zip(pixels(first[name]), pixels(second[name])):
            mask += a[1] != b[1]
            depth += a[4] != b[4]
            alpha = max(alpha, abs(a[2] - b[2]))
        print(f"{name}  mask_diff={mask} depth_diff={depth} max_alpha8_delta={alpha}")
        failures += alpha > 1
        if name != "edge":
            failures += mask + depth
    return failures


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="action", required=True)
    run = modes.add_parser("run", help="build, draw and check a new directory")
    run.add_argument("--icd", type=Path, help="Vulkan driver JSON manifest in the guest")
    check = modes.add_parser("check", help="check saved readbacks without Vulkan")
    for mode in (run, check):
        mode.add_argument("out", type=Path)
        mode.add_argument("--require-invariance", action="store_true",
                          help="require the mixed default and forced-on prepasses to match")
    check.add_argument("reference", nargs="?", type=Path)
    args = parser.parse_args()
    if args.action == "run":
        capture(args.out, args.icd)
    first, errors = inspect(args.out, args.require_invariance)
    if args.action == "check" and args.reference:
        print("Reference")
        second, other = inspect(args.reference, False)
        print("Comparison")
        errors += other + compare(first, second)
    print("FAIL" if errors else "PASS")
    return int(bool(errors))


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        sys.exit(f"coverage: {error}")
