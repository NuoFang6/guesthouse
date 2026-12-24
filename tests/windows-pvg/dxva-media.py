# SPDX-License-Identifier: MIT
"""Make 8-bit and 10-bit VP9/AV1 test fixtures and local WebM/MP4 files for d3d11vdec."""
from pathlib import Path
import struct
import subprocess
import sys


def write_ivf_indexed(ivf, fourcc, expected_frames, out_path):
    data = bytearray()
    lines = []
    pos = 32
    assert ivf[:4] == b"DKIF" and ivf[8:12] == fourcc
    while pos < len(ivf):
        size, pts = struct.unpack_from("<IQ", ivf, pos)
        pos += 12
        lines.append(f"{len(data)} {size} {pts}\n")
        data.extend(ivf[pos:pos + size])
        pos += size
    assert pos == len(ivf) and len(lines) == expected_frames, (len(lines), expected_frames)
    out_path.write_bytes(data)
    Path(str(out_path) + ".idx").write_text("".join(lines))


def make_vp9(ffmpeg, root):
    ivf = subprocess.check_output([
        ffmpeg, "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=3840x2160:rate=60",
        "-frames:v", "120", "-c:v", "libvpx-vp9", "-threads", "3", "-tile-columns", "2",
        "-row-mt", "1", "-deadline", "realtime", "-cpu-used", "8", "-lag-in-frames", "0",
        "-b:v", "12M", "-g", "60", "-f", "ivf", "-",
    ])
    write_ivf_indexed(ivf, b"VP90", 120, root / "vp9_4k60.vp9")


def make_vp9_10bit(ffmpeg, root, stem, width, height, frames, bitrate):
    args = [
        ffmpeg, "-v", "error", "-f", "lavfi", "-i", f"testsrc2=size={width}x{height}:rate=60",
        "-frames:v", str(frames), "-pix_fmt", "yuv420p10le", "-c:v", "libvpx-vp9",
        "-profile:v", "2", "-threads", "3", "-deadline", "realtime", "-cpu-used", "8",
        "-lag-in-frames", "0", "-b:v", bitrate, "-g", "60",
    ]
    if width >= 1920:
        args += ["-tile-columns", "2", "-row-mt", "1"]
    args += ["-f", "ivf", "-"]
    ivf = subprocess.check_output(args)
    write_ivf_indexed(ivf, b"VP90", frames, root / f"{stem}.vp9")


def make_av1_10bit(ffmpeg, root, stem, width, height, frames, crf):
    ivf = subprocess.check_output([
        ffmpeg, "-v", "error", "-f", "lavfi", "-i", f"testsrc2=size={width}x{height}:rate=60",
        "-frames:v", str(frames), "-pix_fmt", "yuv420p10le", "-c:v", "libaom-av1",
        "-usage", "realtime", "-cpu-used", "8", "-threads", "3", "-tiles", "1x1",
        "-g", "60", "-crf", str(crf),
        "-aom-params", "enable-restoration=0:enable-cdef=0:enable-intrabc=0:"
                       "enable-palette=0:enable-global-motion=0:enable-qm=0:deltaq-mode=0",
        "-f", "ivf", "-",
    ])
    write_ivf_indexed(ivf, b"AV01", frames, root / f"{stem}.av1")


def remux(ffmpeg, root, source, fourcc, width, height, name=None):
    data = source.read_bytes()
    lines = Path(str(source) + ".idx").read_text().splitlines()
    ivf = bytearray(struct.pack("<4sHH4sHHIIII", b"DKIF", 0, 32, fourcc, width, height, 60, 1, len(lines), 0))
    for line in lines:
        at, size, pts = map(int, line.split())
        assert at >= 0 and size > 0 and at + size <= len(data)
        ivf.extend(struct.pack("<IQ", size, pts))
        ivf.extend(data[at:at + size])
    name = name or source.suffix[1:]
    subprocess.run([
        ffmpeg, "-v", "error", "-y", "-threads", "1", "-f", "ivf", "-i", "-",
        "-c:v", "copy", "-movflags", "+faststart", root / (name + ".mp4"),
        "-c:v", "copy", root / (name + ".webm"),
    ], input=ivf, check=True)
    (root / (name + ".html")).write_text(f'''<!doctype html>
<meta charset=utf-8><title>DXVA-{name}</title>
<video id="clip" src="{name}.webm" muted autoplay playsinline width=960 controls></video>
<script>
const video = document.getElementById("clip");
setInterval(() => {{
  const q = video.getVideoPlaybackQuality();
  document.title = "DXVA-{name} " + (video.error ? video.error.message :
    video.currentTime.toFixed(2) + "s " + q.totalVideoFrames + " frames " + q.droppedVideoFrames + " dropped");
}}, 250);
</script>
''')


def make_10bit_fixtures(ffmpeg, root):
    make_vp9_10bit(ffmpeg, root, "vp9_p2_small", 320, 192, 60, "1M")
    make_vp9_10bit(ffmpeg, root, "vp9_p2_4k60", 3840, 2160, 60, "16M")
    make_av1_10bit(ffmpeg, root, "av1_10bit_small", 320, 192, 60, 32)
    make_av1_10bit(ffmpeg, root, "av1_10bit_4k60", 3840, 2160, 60, 36)
    remux(ffmpeg, root, root / "vp9_p2_4k60.vp9", b"VP90", 3840, 2160, name="vp9-10bit")
    remux(ffmpeg, root, root / "av1_10bit_4k60.av1", b"AV01", 3840, 2160, name="av1-10bit")


if __name__ == "__main__":
    if sys.argv[1] == "--10bit":
        make_10bit_fixtures(sys.argv[2], Path(sys.argv[3]))
    else:
        ffmpeg, samples, root = sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3])
        make_vp9(ffmpeg, root)
        remux(ffmpeg, root, samples / "vp9_720p60.vp9", b"VP90", 1280, 720)
        remux(ffmpeg, root, samples / "av1_4k60.av1", b"AV01", 3840, 2160)
