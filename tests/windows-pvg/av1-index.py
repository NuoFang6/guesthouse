# SPDX-License-Identifier: MIT
"""Make a DXVA index for a fixed-size, single-tile AV1 test clip.

The records point into the unmodified bitstream. A zero-length record
shows an existing texture. Refuse syntax outside this fixture generator's
subset. The driver receives full DXVA parameters independently of this tool.
"""
from pathlib import Path
import re
import struct
import subprocess
import sys


def trace(ffmpeg, path, width, height):
    data = path.read_bytes()
    lines = Path(str(path) + ".idx").read_text().splitlines()
    ivf = bytearray(struct.pack("<4sHH4sHHIIII", b"DKIF", 0, 32, b"AV01", width, height, 60, 1, len(lines), 0))
    offsets = []
    for line in lines:
        at, size, pts = map(int, line.split())
        if at < 0 or size <= 0 or at + size > len(data):
            raise ValueError("Invalid AV1 index")
        offsets.append(at)
        ivf.extend(struct.pack("<IQ", size, pts))
        ivf.extend(data[at:at+size])
    proc = subprocess.run([ffmpeg, "-nostdin", "-nostats", "-hide_banner", "-threads", "1",
                           "-f", "ivf", "-i", "-", "-c:v", "copy", "-bsf:v", "trace_headers",
                           "-f", "null", "-"], input=ivf, stderr=subprocess.PIPE, check=True)
    packet = -1
    fields = {}
    for line in proc.stderr.decode().splitlines():
        if "trace_headers" not in line:
            continue
        if "Packet:" in line or "OBU header" in line:
            if fields:
                yield start, end, header_end, fields
                start = end
                fields = {}
            if "Packet:" in line:
                packet += 1
                start = offsets[packet]
            continue
        if packet < 0:
            continue
        match = re.search(r"\] +(\d+) +(\S+) +([01]+) = (-?\d+)$", line)
        if match:
            bit, name, bits, value = match.groups()
            fields[name] = int(value)
            header_end = start + (int(bit) + len(bits) + 7) // 8
            if name == "obu_size":
                end = header_end + int(value)
                if end > len(data):
                    raise ValueError("Truncated OBU")
    if fields:
        yield start, end, header_end, fields
    if packet + 1 != len(lines):
        raise ValueError("Missing AV1 packets")


def picture(seq, f, num, slots, width, height, *, grid=False):
    # Packed DXVA_PicParams_AV1. The native test checks the layout.
    p = bytearray(912)
    if f.get("show_existing_frame"):
        p[16] = slots[f["frame_to_show_map_idx"]]
        if p[16] == 255:
            raise ValueError("Missing reference")
        return p
    # The optional hardware test supplies four separate tile controls.
    log2 = (f.get("tile_cols_log2", 0), f.get("tile_rows_log2", 0))
    if log2 != ((1, 1) if grid else (0, 0)):
        raise ValueError(f"Unexpected tile grid at picture {num}")
    if (f["obu_type"] != 6 or f["frame_type"] > 1 or not f.get("uniform_tile_spacing_flag") or
            any(value and key.startswith(("frame_size_override", "frame_refs_short", "is_global",
                                          "loop_filter_delta_update", "segmentation_enabled",
                                          "using_qmatrix", "delta_q_",
                                          "allow_screen_content_tools", "use_superres", "lr_type",
                                          "delta_lf_present")) for key, value in f.items()
                if key not in ("delta_q_present", "delta_q_res"))):
        raise ValueError(f"Unsupported test syntax at picture {num}")
    cur = next(i for i in range(16) if i not in slots)
    bitdepth = 10 if seq.get("high_bitdepth") else 8
    struct.pack_into("<4I6B", p, 0, width, height, width, height, cur, 8, bitdepth, 0, 1, 1)
    sb = 128 if seq["use_128x128_superblock"] else 64
    if grid:
        struct.pack_into("<BBH", p, 20, 2, 2, f["context_update_tile_id"])
    for offset, side in ((24, width), (152, height)):
        blocks = (side + sb - 1) // sb
        if grid:
            struct.pack_into("<HH", p, offset, (blocks + 1) // 2, blocks // 2)
        else:
            struct.pack_into("<H", p, offset, blocks)
    flags = {**seq, **f}
    names = """use_128x128_superblock enable_intra_edge_filter enable_interintra_compound
               enable_masked_compound allow_warped_motion enable_dual_filter enable_jnt_comp
               allow_screen_content_tools force_integer_mv enable_cdef enable_restoration
               film_grain_params_present allow_intrabc allow_high_precision_mv is_motion_mode_switchable
               enable_filter_intra disable_frame_end_update_cdf disable_cdf_update reference_select
               skip_mode_present reduced_tx_set use_superres tx_mode _ use_ref_frame_mvs
               enable_ref_frame_mvs""".split()
    coding = sum(flags.get(name, 0) << i for i, name in enumerate(names)) | 1 << 26
    fmt = f["frame_type"] | f["show_frame"] << 2 | f.get("showable_frame", 0) << 3 | 0x30
    struct.pack_into("<I4B", p, 280, coding, fmt, f.get("primary_ref_frame", 7),
                     f.get("order_hint", 0), seq.get("order_hint_bits_minus_1", -1) + 1)
    for i in range(7):
        struct.pack_into("<II", p, 288 + 36 * i, width, height)
        p[321 + 36 * i] = f.get(f"ref_frame_idx[{i}]", 255)
    p[540:548] = bytes(slots)
    for i in range(4):
        p[548+i] = f.get(f"loop_filter_level[{i}]", 0)
    p[552] = f.get("loop_filter_sharpness", 0)
    p[553] = f.get("loop_filter_delta_enabled", 0)
    p[576] = f.get("delta_q_present", 0) | f.get("delta_q_res", 0) << 1
    p[577] = f["base_q_idx"]
    p[583:586] = b"\xff" * 3
    p[588] = f.get("cdef_damping_minus_3", 0) | f.get("cdef_bits", 0) << 2
    for plane, start in (("y", 589), ("uv", 597)):
        for i in range(8):
            p[start+i] = (f.get(f"cdef_{plane}_pri_strength[{i}]", 0) |
                          f.get(f"cdef_{plane}_sec_strength[{i}]", 0) << 6)
    p[605] = 4 if f.get("is_filter_switchable") else f.get("interpolation_filter", 0)
    struct.pack_into("<I", p, 908, num + 1)
    for i in range(8):
        if f.get("refresh_frame_flags", 255) & (1 << i):
            slots[i] = cur
    return p


def build(ffmpeg, path, width, height, destination):
    index = bytearray(b"DXA1" + struct.pack("<II", width, height))
    slots = [255] * 8
    seq = {}
    count = existing = 0
    for _, end, tile, f in trace(ffmpeg, path, width, height):
        if f["obu_type"] == 1:
            seq = f
            if (seq["seq_profile"] or seq.get("twelve_bit") or seq["mono_chrome"] or
                    seq["film_grain_params_present"] or seq["max_frame_width_minus_1"] + 1 != width or
                    seq["max_frame_height_minus_1"] + 1 != height):
                raise ValueError("Expected fixed-size AV1 Main, 8/10-bit 4:2:0 without grain")
        elif f["obu_type"] in (3, 6):
            pp = picture(seq, f, count, slots, width, height)
            size = 0 if f["show_existing_frame"] else end - tile
            if not size:
                existing += 1
            index.extend(struct.pack("<II", tile, size))
            index.extend(pp)
            count += 1
    if not count:
        raise ValueError("No AV1 frames")
    destination.write_bytes(index)
    print(destination, count - existing, "decoded,", existing, "shown again")


if __name__ == "__main__":
    build(sys.argv[1], Path(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4]), Path(sys.argv[5]))
