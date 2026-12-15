# SPDX-License-Identifier: MIT
"""DXIL input masks for d3d12more dxmt inputmask, built by make_dxbc.py.

DXC's vs_inst and ps_colour both load all four COLOR0 components. Change
only their input UsageCompMask to X. The bitstream records below depend on
these particular SM 6.0 shaders. Pin both the originals and the unsigned
variants checked against their loadInput instructions and output masks.
"""

import hashlib
from pathlib import Path
import re
import struct
import sys


DIGESTS = {
    "vs_inst": "0c8076043e0d4448fc1b141b9ddfc6649b3889ba15156199185ae4f13d45e0ab",
    "ps_colour": "45f139223deebc1e58a69b09224d5399ffc9ca397a987404f67584f28df6c648",
    "vs_full": "677dd28641bffc669d1472278d5806c53bcc8a5397d345b5a903f7b1fba7ca0f",
    "vs_x": "fffefa8edf94bab2d65e19f09b0c8cff851bb87648f1da5ea297f1a77ad01fb7",
    "ps_full": "aff56476c387c865fbaa950796d46d92f11b53928de9e7576f1e20668f04813c",
    "ps_x": "aa492c84a2b504eadd2e10e1d9a47c31404106c5c4741cfad01ac045cd4e98d3",
}


def verify(name, data):
    if hashlib.sha256(data).hexdigest() != DIGESTS[name]:
        sys.exit(f"Unexpected {name} shader. Check the DXC layout and COLOR0 metadata.")


def word(value):
    return struct.pack("<I", value)


def uint(data, offset):
    return struct.unpack_from("<I", data, offset)[0]


def vbr(value):
    # LLVM VBR6, in bitstream order.
    if value < 32:
        return f"{value:06b}"[::-1]
    return f"{32 + value % 32:06b}"[::-1] + vbr(value // 32)


def node(*ids):
    # Unabbreviated metadata node record in this module.
    return "110" + vbr(3) + vbr(len(ids)) + "".join(map(vbr, ids))


def replace_once(bits, old, new):
    if bits.count(old) != 1:
        sys.exit("Expected a unique DXIL metadata record")
    return bits.replace(old, new)


def x_only(stage, code):
    bits = "".join(f"{byte:08b}"[::-1] for byte in code)
    if stage == "vs":
        # Reuse the scalar ID input's tag 3, value 1 for the COLOR input.
        row = (26, 27, 28, 19, 18, 19, 3, 29, 26, 19)
        bits = replace_once(bits, node(*row, 31), node(*row, 21))
    else:
        # Keep the original node for SV_Target. Append a separate node
        # (operands i32 3 and i32 1) to the PS metadata block.
        row = (3, 22, 16, 20, 18, 23, 3, 19, 3, 20)
        last = node(13, 14, 33, 0, 0)
        size_offset = 452  # Length word of the metadata block in ps_colour.
        words = uint(code, size_offset)
        end = (size_offset + 4 + words * 4) * 8
        block = replace_once(bits[:end], node(*row, 26), node(*row, 35))
        block = replace_once(block, last, last + node(24, 3))
        # The new record needs 33 bits. Consume one padding bit and grow
        # both the metadata block and the enclosing module by one word.
        if len(block) != end + 33 or not block.endswith("0000"):
            sys.exit("Unexpected PS metadata padding")
        bits = block[:-1] + bits[end:]
    data = bytearray(int(bits[i:i+8][::-1], 2) for i in range(0, len(bits), 8))
    if stage == "ps":
        data[size_offset:size_offset+4] = word(words + 1)
        data[8:12] = word(uint(code, 8) + 1)
    return bytes(data)


def chunks(data):
    result = {}
    for i in range(uint(data, 28)):
        offset = uint(data, 32 + 4 * i)
        size = uint(data, offset + 4)
        tag = data[offset:offset+4]
        if tag not in (b"STAT", b"HASH"):
            result[tag] = data[offset+8:offset+8+size]
    return result


def input_masks(container):
    source = Path(__file__).with_name("sm6_draws_inst.h").read_text()
    for stage, entry in (("vs", "vs_inst"), ("ps", "ps_colour")):
        match = re.search(r"char sm6_draws_" + entry + r"\[\] = \{([^}]+)\}", source)
        if not match:
            sys.exit(f"Missing sm6_draws_{entry} in shader header")
        original = bytes(int(v, 16) for v in re.findall(r"0x(\w+)", match[1]))
        verify(entry, original)
        parts = chunks(original)
        program = parts[b"DXIL"]
        code = program[24:]
        for label, blob in (("full", code), ("x", x_only(stage, code))):
            parts[b"DXIL"] = (program[:4] + word(6 + len(blob) // 4) +
                              program[8:20] + word(len(blob)) + blob)
            data = container(parts.items(), checksum=False)
            name = stage + "_" + label
            verify(name, data)
            yield "input_" + name, data
