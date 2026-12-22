# Performance

The Windows numbers here are from the Python prototype unless I say otherwise. The Linux numbers are from the device in this repo.

The NVIDIA numbers were all measured on one machine: Ryzen 9 9950X3D, RTX 5090, Fedora 45, NVIDIA 615.78.08 on the host and 617.42 in Windows. Every 620 host driver is tested too, as is every 615 one from 615.78.08 on.

### Windows guests

**The VM shows NVIDIA's vendor ID.** Windows' own GPU-PV driver only binds to a Microsoft device ID, and Edge, Chromium and streaming programs look at the vendor ID before they will use a GPU, so on Microsoft's they stay on the CPU. So Windows makes a small driver package from its own GPU-PV driver, bound to NVIDIA's vendor ID with a device ID NVIDIA has never shipped, and signed like the display driver. A new machine does this during its install. One made by an older version does it at its first start, and that start then restarts the VM once by itself, as only a new VM can show the new ID. The first boot on the new ID restarts Windows once too, as Direct3D 12 only works on it after a restart. Then the machine is ready, and Edge is hardware accelerated with no flags. A guest that won't take the package keeps Microsoft's ID and the row says why.

Direct3D 12, Direct3D 11, Vulkan and OpenGL all run on the real card, along with the desktop and normal apps. So does OpenCL. So do CUDA, NVENC and NVDEC, on the real video engines, which ffmpeg uses with H.264, HEVC and AV1. `nvidia-smi` finds the card. A fresh install takes about 9 minutes from picking the ISO to the GPU working.

**Is it really the GPU, at full speed?** Yes. This is my own benchmark, run on Linux and then inside the VM:

| Test | Linux host | Windows guest |
|---|---|---|
| Compute | 115–119 TFLOPS | 122.6 TFLOPS |
| Video memory copy | 1,064–1,072 GB/s | 1,036 GB/s |
| One dispatch with a barrier | 2.05 µs | 2.05 µs |
| Empty submission round trip | 21 µs | 26 µs, on the Rust daemon |

Once work reaches the card it runs at full speed. Getting it there costs a few µs more than on the host. The prototype took 240 µs for that round trip.

**How fast is a real program?** Superposition at 1080p Extreme in Direct3D 11 scores about **21,850** in Windows on 0.4.0, over five runs with no viewer open. The Windows build through Proton on the same PC's Linux host gets 24,606, so that's about 89%. The card is 98% busy, and I have no lead on the rest, so I take it as about what running through a VM costs. OpenGL is further behind, about 12,400 against 22,810 on the host, so about 54%. That gap was NVIDIA's driver presenting OpenGL through a copy of every frame in memory ([#122](https://github.com/ruxnlabs/guesthouse/issues/122)). It presents through DXGI now, as below, and I haven't run Superposition again since.

I used to compare with the lowest 5090 on Unigine's leaderboard, around 31,000, and call it two thirds. That was other people's cards on native Windows, so it wasn't a fair comparison.

![Superposition's result in the VM: 20,912 at 1080p Extreme](images/superposition-result.jpg)

![Superposition running in the VM](images/superposition-running.jpg)

*Dumps of the guest's real screen from an earlier version, shrunk for this page. The running shot is from an earlier run at the same settings. The result screen says "GPU: NVIDIA" because the launcher can't read the card's name yet, and its RAM line is wrong: the VM had 16 GB.*

Godot's test scenes in Direct3D 12 run at about 850 fps for the light one and about 390 for the heavy one, on 0.6.1 with host driver 620. Before 0.6.1 they did about 590 and 320. A program's Direct3D 12 queues take turns on the card, and since 0.6.1 each gets a shorter slice, so that wait is shorter and not gone ([#175](https://github.com/ruxnlabs/guesthouse/issues/175)).

**Vulkan and OpenGL on NVIDIA present without a copy.** By default NVIDIA's driver presents OpenGL, and Vulkan with vsync off, through a copy of every frame the CPU has to wait on, and in the VM that can cost up to half the frame rate. With **Faster programs in a window** on, the machine sets three of the driver's own settings in its global profile at every start, so both present through DXGI on the card. My test window went from about 1,000 frames a second to about 1,300 in Vulkan and 2,000 in OpenGL, and fullscreen from about 750 to 1,350 and 2,200, with the picture the same to the pixel. Under a heavy load Vulkan matches Direct3D 12. A program with its own NVIDIA profile value keeps it, and so does a value you set in the global profile yourself.

One bit of those settings is there for safety and costs OpenGL some speed. The setting that hands OpenGL's own surface to DXGI (`0x20324987`) is `0x102`: bit 8 (`0x100`) hands the surface over, and bit 1 (`0x2`) keeps the driver from presenting on a thread of its own. Up to 0.19 it was `0x100` alone, and some OpenGL programs hung at their first window: GravityMark did in 5 windowed starts of 5 on an RTX 4080, and in none of 5 with bit 1 set ([#698](https://github.com/ruxnlabs/guesthouse/issues/698)). On that card Superposition in OpenGL at 1080p Extreme lost 15 to 19% with the bit, and its highest frame rate went from 100 to 107 down to about 80. The driver's own copy path cost 31%. My OpenGL numbers above are from before the bit. A machine an earlier version set to `0x100` moves to `0x102` at its next start.

Our display used to carry the name of Microsoft's remote desktop display, as NVIDIA's OpenGL and Vulkan driver only found its GPU through a display like that. Once Windows sees NVIDIA's vendor number on the render device, the driver finds the GPU without it, and the name only got in the way: OpenGL was composed through a copy of its window, and no Vulkan program could import memory from Direct3D or another Vulkan device, which capture tools and interop need. So on NVIDIA machines that show NVIDIA's number, the display is now called "Guesthouse Display", from the start after the one that names it.

Direct3D 11 in a window had the same copy, because Windows only spares it for programs it counts as games. A machine's **Faster programs in a window** setting, which is on unless you turn it off, tells Windows to treat every program outside the Windows folder that way. My test window went from about 1,150 frames a second to 4,300 with it, and windowed Superposition stopped copying. It goes by folder, one entry for each folder at the top of a drive, so a program in a folder made since the machine last started waits for the next start. A program you gave its own "Optimizations for windowed games" choice in Windows' graphics settings keeps the copy. Turn the setting off if a program's window flickers or stays blank, and Windows and the driver's profile get back exactly what they had. The display's name below isn't part of the setting, as it helps whatever the setting says.

**Copies wait on the card's interrupt.** On NVIDIA, the daemon's own copies, such as each frame for the viewer, used to keep a CPU core spinning until they ended. Now they spin for 200 µs and then sleep until the card's interrupt says the copy is done. A tester with an RTX 5090 found games and video smoother with it, and in a game far fewer submissions had to wait for room, 0.5% against 3.9%. I haven't measured it on my own card yet. If copies seem slow or a machine stutters, set `GUESTHOUSE_WAKES=0` in the environment the app or `guesthouse-vm` starts the machine from, and the copies spin as before. If the driver can't set it up, the daemon goes back to spinning by itself and says so in its log.

**Is the picture right?** I don't judge that by eye. These tests compare exact values, and the Vulkan and OpenGL ones check the final screen pixel by pixel:

| Test | Wrong |
|---|---|
| Direct3D 12 frames | 0 of 300 |
| Vulkan through a real swapchain | 0 of 256,000 pixels |
| OpenGL through a real window | 0 of 256,000 pixels |
| CUDA vector add | 0 of 4,194,304 values |
| H.264 decoded through ffmpeg, against a software decode | 0 of 120 frames |

Encoding through ffmpeg comes out clean too: 300 frames each of H.264, HEVC and AV1, with 0 errors, and the worst frame around 43 dB against the source. NVENC stops at the card's session limit, the same as it does natively.

A program that asks Media Foundation for a hardware encoder finds NVIDIA's too. The driver's INF registers them on a PC, and a guest never installs it, so each start registers what that INF asks for the machine's card. With them registered, ffmpeg's `h264_mf` and `hevc_mf` encoded on an RTX 3080 Ti with driver 617.42 in Windows, 60 frames of 60.

### Windows on AMD

These numbers are from the integrated RDNA2 Radeon in the same Ryzen, with AMD's driver 32.0.21045.20006 in Windows. The same pixel tests pass there: the Direct3D 11 triangle matches WARP exactly, and Vulkan and OpenGL windows come out with 0 wrong pixels. Hardware video is on by default, decode and encode on the card's own video engine, and [card support](card-support.md#hardware-video-decode--encode) says what has run. On a tester's RX 9070 XT, Superposition at 720p Low went from 21,920 to 36,903 with the speed work in 0.5.2, and 4K Optimized reaches 72% of the same card on the host.

### Linux guests

This route is in this repo, in [`guest/linux/`](../guest/linux/README.md), with how to try it.

Linux takes a different route. The guest runs NVIDIA's real Linux driver and its calls get forwarded to the host's driver. Ubuntu 26.04.1 installs by itself, and a Linux you install yourself can have the GPU too. So far I've tried that on Fedora 45 Workstation and Fedora 45 KDE Plasma.

`nvidia-smi`, CUDA and Vulkan work, and speed is about the same as the host. With the guest's desktop off, my compute test gets about 120 TFLOPS on Vulkan in both, and an empty CUDA launch takes about 5 µs in both. The one real gap is an empty Vulkan submit, about 54 µs against 28. NVENC and NVDEC work too, and NVIDIA's session limit holds across the host and its guests. GNOME runs on it through Zink, with Firefox, Files and Settings all opening and a terminal doing real work. On a Linux you installed yourself, Plasma does too. Godot's Windows build even runs in there through Wine on Wayland.

![nvidia-smi and a small CUDA test in a terminal on the Ubuntu guest's desktop](images/nvidia-smi-in-ubuntu.jpg)

That's `nvidia-smi` and a small CUDA test of mine, on the guest's own desktop. The load and memory it shows are for the whole card, because other VMs were using it at the time.

In theory this route isn't tied to the 5090 the way the Windows one is. It forwards the real driver's calls, so it should work on anything NVIDIA's open driver supports, from the 20 series up, as long as its tables get rebuilt for that driver version. That's only theory for now: it has run on my 5090, on drivers 615.78.08 and 620.70.06, with an AMD CPU, and nothing else.

Delay is where it's behind. A simple app takes about 20 to 30 ms from key press to picture, against about 11.5 on the host, and Godot takes 40 to 100 ms, more on Vulkan than OpenGL.

An AMD card, built in or not, can give a Linux guest its 3D too, through virtio-gpu's native context: the guest runs Mesa's radeonsi and RADV on the real card. Ubuntu sets itself up for it, and a Linux you install yourself has a setup script. It has run on two integrated Radeons so far, mine and a tester's 780M, so a discrete or older card may not work yet, and if it doesn't the guest falls back or boots without the GPU. Reports welcome. See [`guest/linux/`](../guest/linux/README.md#an-amd-card).

### Huge pages for the guest's RAM

On a Linux host the guest's RAM is a shared memory file, which QEMU maps on a 2 MiB boundary. When the host gives shared memory transparent huge pages, KVM maps the guest's RAM with 2 MiB pages, not 4 KiB ones, and the guest's CPU spends less time walking page tables. In a CPU-bound scene of a Direct3D 11 game on an RX 7800 XT, that took 84 fps to 100. Most distributions leave it off (`advise`), and then nothing changes.

To turn it on at every boot on a host with systemd:

```sh
echo 'w /sys/kernel/mm/transparent_hugepage/shmem_enabled - - - - within_size' | sudo tee /etc/tmpfiles.d/guesthouse-thp.conf
sudo systemd-tmpfiles --create /etc/tmpfiles.d/guesthouse-thp.conf
```

The second line sets it now, so a restart isn't needed. Machines started after that get huge pages. `cat /sys/kernel/mm/transparent_hugepage/shmem_enabled` shows `[within_size]` when it's on. On Linux 6.14 and later, `transparent_hugepage_shmem=within_size` on the kernel command line does the same.

`within_size` gives a file huge pages only where they fit inside its size. It applies to all shared memory on the host, not only the guest's. To undo it, delete the file and set it back:

```sh
sudo rm /etc/tmpfiles.d/guesthouse-thp.conf
echo advise | sudo tee /sys/kernel/mm/transparent_hugepage/shmem_enabled
```
