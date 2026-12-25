# Card Support

Host GPU requirements, tested hardware, caveats, and troubleshooting environment variables for Guesthouse.

Windows hosts share the GPU through GPU-PV, on Hyper-V or on [Guesthouse's own VMM](windows-host.md#the-pcs-graphics-card). Linux hosts expose the GPU-PV interface to Windows guests and kernel paravirtual devices to Linux guests. A guest cannot migrate between GPU vendors after creation (for example, NVIDIA to AMD).

> [!NOTE]
> If a card within these ranges fails, please open a [bug report](https://github.com/ruxnlabs/guesthouse/issues/new/choose).

## Global Environment Variables

| Variable | Effect |
|---|---|
| `GUESTHOUSE_UNMAP_AT_UNLOCK=1` | Disables CPU-view buffer locking (legacy behavior); can crash AMD H.264. |

## NVIDIA

Target Windows guest driver: `617.42`. Linux guests use the host driver through `nvfwd` (see [`guest/linux/README.md`](../guest/linux/README.md)).

Linux hosts need `/dev/nvidiactl`, `nvidia-smi` on `PATH`, and host driver branch 615 (`615.78.08` or later) or branch 620 (`620.70.06` or later). Turing (`GTX 1650`) and newer desktop, workstation, and mobile GPUs are supported; older architectures unsupported by `nvidia-open` are not targeted.

On a Windows host's own VMM (`--gpu-card nvidia`) one NVIDIA card has been tried so far, an RTX 5080 with driver 621.47. See [The PC's graphics card](windows-host.md#the-pcs-graphics-card).

### NVIDIA Caveats

#### Memory Clock Speeds

During [remote view](remote-view.md) on Linux, Guesthouse raises NVIDIA memory clocks to reduce encode latency (avoiding 20-40 ms stalls). Disable this in the VM's advanced settings (`Full Memory Clock While Viewed`) or with `guesthouse-vm set NAME stream-clocks off`. This should be disabled if you manage the clock speeds yourself.

Clock locking uses a privileged helper installed at `/usr/local/libexec/guesthouse/guesthouse-clock-helper` (or `/run/wrappers/bin` on NixOS).

The drawback to having this enabled is power cost.

| Card | Enabled | Disabled |
|---|---|---|
| RTX 3080 Ti | 100W | 17W |

#### Hardware Video on the 40 Series

Windows guests on a Linux host get the card's first decoder, its first two encoders and its optical flow engine. Chips with one encoder give the guest one.

This has not run on a real card in its present form. It has run on the pretend cards the tests use. A tester ran an earlier build of it on an RTX 4080 (AD103, two encoders). Video has not been tried on any other 40 series chip.

| On the RTX 4080, with the earlier build | Result |
|---|---|
| NVENC with H.264, HEVC and AV1 | Works |
| Decoding H.264, HEVC and AV1 | Works |
| Vulkan Video | Works |
| Direct3D 12 encoders, without B pictures | Works |
| Media Foundation | Works |

Nobody has run these yet:

- A 40 series chip with one encoder.
- B pictures in Direct3D 12 encoding on this series.
- Copies a program sends to Vulkan's video queues.
- Real optical flow jobs.

If you have an RTX 40 card, run the [card check](../tools/card-check/README.md) first. It tries a channel on each of these engines.

### NVIDIA Compatibility

| API / Feature | Status |
|---|---|
| Desktop | Works |
| HDR | Works |
| Direct3D 11 | Works |
| Direct3D 12 | Works |
| Vulkan | Works |
| OpenGL | Works |
| OpenCL | Works |
| Video Decode / Encode | Works on the 50 series and an RTX 3080 Ti. The [40 series](#hardware-video-on-the-40-series) needs testing. Windows guests on Linux get none on the 20 and 16 series. |

Reported working cards: RTX 5090, RTX 5080, RTX 5060 Ti, RTX 4090, RTX 4080, RTX 3090, RTX 3050, RTX 2080, GTX 1660 SUPER, RTX A1000, RTX A5500.

### NVIDIA Environment Variables

| Variable | Effect |
|---|---|
| `GUESTHOUSE_NVIDIA_CARD=x` | Select GPU by PCI address. |
| `GUESTHOUSE_ASYNC_MESSAGES=0` | Wait synchronously for each submission and signal. |
| `GUESTHOUSE_CONTEXT_GROUPS=0` | Allocate a separate channel group per guest queue instead of sharing per process (slower in Direct3D 12; useful for isolating faults). |

## AMD

Target Windows guest driver: Adrenalin 26.10.2 (`32.0.32015.12012`; `32.0.21045.20006` is also accepted). Linux guests use `virtio-gpu`. Linux hosts should have read/write access to `/dev/udmabuf` (typically via the `kvm` group).

RDNA1 through RDNA4 discrete GPUs (RX 5000-9000) and modern integrated graphics (Phoenix, Strix, etc.) are targeted. Polaris and older GPUs are not supported. Integrated GPUs assign part of host hardware-reserved memory as guest VRAM.

On a Windows host's own VMM (`--gpu-card amd`) the guest takes the files of the driver the PC has instead. It has been tried with Windows 11 guests on the AMD graphics in a processor ([details](windows-host.md#the-pcs-graphics-card)).

### AMD Caveats

#### Hardware Video Decode / Encode

Enabled by default on RDNA1-RDNA4, Rembrandt, Phoenix, Raphael, and Strix. Dual-engine RDNA3+ cards (such as RX 7900 XTX) expose one engine to the guest with `amdgpu` scheduling across both (untested on dual-engine hardware). Dual-engine RDNA2 cards (RX 6800 to 6950 XT) currently fall back to CPU video. Set `GUESTHOUSE_AMD_VIDEO=0` to disable hardware video.

Supported codecs: H.264, HEVC, VP9, AV1 decode (Direct3D 11/12) and H.264, HEVC, AV1 encode (`h264_amf`, `hevc_amf`, `av1_amf`, Direct3D 12 H.264/HEVC, Media Foundation `h264_mf`, `hevc_mf`, `av1_mf`). Rejected video work can reset `amdgpu`'s video ring for other host apps.

| Card | Result | Driver |
|---|---|---|
| Radeon 780M (RDNA3) | Works, 1080p ~2 ms | 32.0.32015.12012 |
| Radeon AI PRO R9700 (RDNA4) | Bit-exact decode (5 codecs), AMF/D3D12/MF encode | 32.0.32015.12012 |

### AMD Compatibility

| API / Feature | Status |
|---|---|
| Desktop | Works |
| HDR | Works |
| Direct3D 11 | Works |
| Direct3D 12 | Works |
| Vulkan | Works |
| OpenGL | Works |
| OpenCL | Unknown |
| Video Decode / Encode | Works on single-engine cards; default-on (untested) on dual-engine RDNA3+ |
| FSR 4 | Works on RDNA4 |

Reported working cards: Radeon AI PRO R9700 (RDNA4), RX 9070 XT (RDNA4), RX 7900 XTX (RDNA3), RX 7800 XT (RDNA3), RX 6900 XT (RDNA2), RX 6700 XT (RDNA2), RX 6700 (RDNA2), RX 6600 XT (RDNA2), Ryzen 9 9950X3D iGPU (RDNA2), RX 5700 XT (RDNA1).

### AMD Environment Variables

| Variable | Effect |
|---|---|
| `GUESTHOUSE_AMD_CARD=x` | Select GPU by PCI address. |
| `GUESTHOUSE_AMD_VIDEO_CLOSE=1` | Close encode sessions when the guest driver signals completion. |
| `GUESTHOUSE_AMD_VIDEO_REST=x` | Wait until the video engine is idle for `x` ms before the first encode call (may cause codec probe timeouts). |
| `GUESTHOUSE_AMD_GL_COPY=1` | Bypass DXGI interop for Windows OpenGL frame copies (slower workaround for broken apps). |
| `GUESTHOUSE_AMD_GIVE_WAY=1` | Yield the GPU when other host apps or VMs contend for it. |
| `GUESTHOUSE_AMD_VRAM_LOCK=0` | Fall back to copying CPU-locked allocations to guest pages instead of keeping them in VRAM. |
| `GUESTHOUSE_ASYNC_MESSAGES=0` | Wait synchronously for each submission and signal (async is default-on for AMD and NVIDIA; `=1` enables it for Intel). |
| `GUESTHOUSE_AMD_ALWAYS_VALID=0` | List all buffers on every submission instead of keeping single-process VRAM allocations always valid in that space. |

## Intel

> [!CAUTION]
> Intel support is highly experimental and may hang or reset the host GPU driver.

Target Windows guest driver: `32.0.101.9175` (`gfx_win_101.9175.exe`). Lunar Lake and newer GPUs/iGPUs are in scope; Alchemist, Meteor Lake, and Arrow Lake on Linux require switching from `i915` to `xe`.

### Intel Debugging

For a quick summary on testing and reporting Guesthouse on an Intel card, you can do the following:

1. Download Intel's graphics driver `32.0.101.9175` for Arc from Intel's site, specifically `gfx_win_101.9175.exe`.
2. Create a new Windows guest in Guesthouse and select the downloaded driver for the GPU. Let it install Windows and the graphics driver.
3. After it's done, start the virtual machine and let it sit for 1-2 minutes. If the GPU fails, the guest falls back to software rendering.
4. Open a terminal and run the following, where `MACHINE` is the name of the guest's folder in `~/.local/share/guesthouse/machines` or your chosen folder:

   ```sh
   # This makes the guest run a series of tests, attempting to use all APIs (OpenGL, OpenCL, Vulkan, Direct3D), and run dxdiag
   # It can take up to 15 minutes to complete
   ~/.local/lib/guesthouse/current/guesthouse-task dxdiag MACHINE
   ```

5. Once done, four files are in `test-report` in the machine's folder: `api-check.txt`, `dxdiag.txt`, `daemon.out` and `intel-probe.txt`.
6. Open a [report](https://github.com/ruxnlabs/guesthouse/issues/new/choose) with all four files.

If the terminal reports that the agent failed, the guest has likely frozen or stopped responding. In this case, find `daemon.out` in `$XDG_RUNTIME_DIR/guesthouse/run` (usually `/run/user/1000/guesthouse/run`) and attach it with `api-check.txt` instead.

For extended debugging information and testing, see [Extended Intel Debugging](intel-debugging.md), and specifically [Trying it](intel-debugging.md#trying-it).

### Intel Compatibility

| API / Feature | Status |
|---|---|
| Desktop | Experimental |
| HDR | Unknown |
| Direct3D 11 | Works |
| Direct3D 12 | Works |
| Vulkan | Works |
| OpenGL | Unknown |
| OpenCL | Works |
| Hardware Video Decode | Unknown |

Reported testing: Arc B580 (unstable; intermittent host freezes).

### Intel Environment Variables

| Variable | Effect |
|---|---|
| `GUESTHOUSE_INTEL_CARD=x` | Select GPU by PCI address. |
| `GUESTHOUSE_INTEL_RUN_ON_CARD=x` | `0` disables GPU execution; `compute` runs only OpenCL. |
| `GUESTHOUSE_INTEL_SOFTWARE_DESKTOP=1` | Render the desktop on the CPU instead of the GPU. |
| `GUESTHOUSE_INTEL_VRAM_LOCK=1` | Keep CPU-locked memory in VRAM (untested on Intel). |

## Apple Silicon

Mac hosts are a nightly preview requiring Apple silicon and macOS 27. Windows 11 ARM guests use Guesthouse's Metal-backed display driver; Linux guests use Kosmodrom (Vulkan and OpenGL via Zink). Packages download automatically during setup. See [the Mac host](mac-host.md).

On Windows 11 ARM, the desktop, Direct3D 9, Direct3D 11, Direct3D 12, Vulkan and OpenGL work. These were tested on a Mac mini (M4). OpenCL is unknown.

The Guesthouse Graphics package includes a Media Foundation decoder. Programs that use it can have the Mac decode H.264, HEVC, VP9 in profiles 0 and 2 and, from M3 on, AV1 in profile 0. Output is NV12. The Windows graphics driver also includes [Direct3D 11 video decode](../guest/drivers/windows-pvg/DXVA.md) for progressive H.264, HEVC Main and profile 0 of VP9 and AV1 in 8-bit NV12. There is no hardware video encode.
