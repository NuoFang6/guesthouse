# Linux guests

A Linux guest doesn't use the Windows route. It runs NVIDIA's own Linux user-mode driver, the same files as the host, and a QEMU device forwards its kernel calls to the host's `/dev/nvidia*`. Ubuntu 26.04 installs by itself, and a Linux you install by hand can have it too.

The app does the host's side of this: the install, the driver image, the QEMU arguments and the viewer. This folder is what goes into a guest, and the device itself is in `qemu/qemu-gpupv.patch`.

## How a call gets through

- **`guest/`** is a kernel module named `nvidia`, with real `/dev/nvidiactl`, `/dev/nvidia0` and `/dev/nvidia-uvm` nodes. It copies a call and everything the call points to into a slot, and says where the pointers and files are.
- **The device, `nvfwd`,** takes the call on the vCPU that made it. It copies the call out of the slot once and works only on that copy. It checks the call against `allow.txt`, finds the pointer and file fields for itself, fills in host values, clears any the guest left alone, and makes the ioctl.
- **A mapping** goes over part of a 64 GiB window in guest physical space. KVM's notifier does the rest, so no memory slot changes per mapping. UVM has to keep the guest's own address, so a UVM mapping gets a memory slot of its own. The device says how the host's driver maps each one, write combined for the card's memory, uncached for its registers and cached for system memory, and the guest maps it the same way, as KVM leaves the memory type of a card's page to the guest.
- **A wait** in `poll()` on a driver file asks the device once. If the host's file isn't ready, the device watches it with epoll, and once it is, sets the file's bit in a page the guest can read and sends an MSI, and the guest wakes only that file's waiters. The device keeps what epoll found for the guest's next ask, as NVIDIA's poll clears an event that carries no data as it reports it. Until the file's next wake, a poll() of it answers in the guest without asking: a program with many files in one poll() would otherwise have every file asked each time one of them wakes. With a QEMU from before this, the guest asks again every 20 µs instead, each time a VM exit, which kept several host cores busy under an idle desktop.
- **`kapi/`** stands in for `nvidia-modeset`, under NVIDIA's own `nvidia-drm`. There's one virtual monitor, and a flip goes to the viewer. No display class reaches the host.
- **`layer/`** has two Vulkan layers. `wsi_*.c` answers surface calls, as NVIDIA's own WSI wants its X driver: a Vulkan app on Wayland turns it on with `ENABLE_NVFWD_WSI=1`. `zink_on_nvidia.c` corrects a few things for a compositor on Zink.
- **`cast/`** carries the viewer's keys and pointer into the session, and text for its clipboard from a program on the host that asks (`fwdcast_clipboard.c`), and has a GLX vendor and the Xwayland wrapper for X11 clients, and for a Linux installed by hand an EGL vendor that does the wrapper's job. `session_manager.c` answers for gnome-session, which Ubuntu's desktop here doesn't run, so the shell's menu has Power Off and Restart.
- **`setup/`** is the guest's side of the install: the seed, first boot, and `gpu-up.sh`, which brings the GPU up on each boot or turns it off and says why.

The card's sensor readings go through `nvfwd-sensord`, a separate program. It keeps the driver's sensor page and copies the parts a guest may see into a page of its own, so `nvidia-smi` shows real readings and QEMU holds no host client while the guest runs. If the daemon can't start, or doesn't know the driver, or dies, the guest keeps the GPU and `nvidia-smi` shows N/A. The VM's `calls.log` says why.

## Which card

The device is told the card setup chose: `card=` is its PCI address and `card-minor=` its device file. Before the guest runs, it asks the RM which GPU and device instance are at that address, as the daemon does for Windows, and keeps the card's file open. Whichever GPU file the guest opens, it gets that card's. The answers that list GPUs and device numbers are cut down to that card, which the guest sees as its device 0, and a call naming any other GPU is refused. The sensor daemon is started for the same card. The jail lets QEMU open that card's file and render node, and no other card's. On a PC with one card that changes nothing. It has only been tried with pretend cards.

## Trying it

You need an NVIDIA card with the open kernel modules loaded, and a driver from branch 615 or 620. Every 620 driver is tested, and every 615 one from 615.78.08 on. An older 615 one runs with a warning. The host's side doesn't ask a package manager: it finds the driver through the loader. I've run it on Fedora with 615.78.08 and on CachyOS, which has Arch's layout, with 620.70.06. Debian and Ubuntu layouts are tested with fixtures and not on real machines. You also need `bwrap`, `genisoimage`, `qemu-img` and `swtpm`. It has only been tried on an AMD CPU.

1. Build QEMU as `qemu/README.md` says, and copy `hw/misc/nvfwd/nvfwd-sensord` next to `qemu-system-x86_64`.
2. `cargo build --release`, and `cargo build --release -p guesthouse-app` for the viewer.
3. Get NVIDIA's source at the loaded driver's version, into `src/open-gpu-kernel-modules` in the data store, which is `~/.local/share/guesthouse`, or say where it is with `NVIDIA_SOURCE`. The guest's modules build against its headers, which aren't in this repository.
4. Set `GUESTHOUSE_PROGRAM` to this repository and `QEMU` to your build, and make an Ubuntu machine from Ubuntu's server ISO.

The install needs no hands, and the first boot builds everything. If anything about the driver is in doubt the GPU stays off and the VM still boots. The guest gets one plain sentence and the app has the details, as those can hold your paths. As root in the guest, `nvfwd-check` says which parts work.

An Ubuntu guest's network is QEMU's own NAT, and its card has the machine's own address. The install writes a netplan that finds the card by its name (`en*`) with DHCP for IPv4 and IPv6, so the address can change, as a copy's does. Guests installed before that had a netplan pinned to QEMU's default address, `52:54:00:12:34:56`. On a start with the driver image, `netplan-by-name.sh` rewrites the installer's file, and only a file exactly as the installer left it, so a netplan you wrote stays. A guest started without a GPU has no image, so it keeps the default address until it has had one start with the GPU, as the initrd's catch-all is all it would have otherwise.

After the app updates, the guest takes the new scripts and settings by itself. Each driver image carries them, and when a boot finds an image whose scripts differ from the guest's, it installs them the way a fresh setup would and carries on with the new ones. If that fails, the guest keeps what it had and boots as before, and `nvfwd-check` says why. A guest made before 0.2.3 doesn't know to do this yet, so run this once in it, as root, and reboot:

    sudo bash /opt/nv/driver/setup/refresh.sh

That's where the image is mounted on a boot with the GPU. On one without, mount it there first with `sudo mount -o ro LABEL=NVFWD_DRIVER /opt/nv/driver`.

### The CUDA toolkit and other packages that need the driver

The guest's NVIDIA libraries are the host's, from the image, and Ubuntu doesn't know they're there. So `apt install nvidia-cuda-toolkit` used to bring Ubuntu's own driver libraries with it, `libnvidia-compute-595` on 26.04, of another version than the host's: a second libcuda and NVML in `/usr/lib/x86_64-linux-gnu`, an OpenCL ICD, and from `nvidia-kernel-common` udev rules that load NVIDIA's modules, `nvidia-powerd` and sleep hooks. On an RTX 5090 with the host on 620.73.04, the GPU kept working with them: `nvidia-smi`, `nvfwd-check` and CUDA programs ran, and loaded the host's libcuda, NVML and PTX compiler, as the image's folder comes first. What they added was clutter of another version: OpenCL went to Ubuntu's 595 library through its ICD and found no platform, and `nvidia-powerd` started at each boot and stopped with `Allocate Root client failed 0x26`.

A program built with that toolkit's runtime (`cudart` 12.4), which is what plain `nvcc` makes, runs in the guest. As it starts, the runtime asks the driver three things the driver API never does, and until the device let them through every such program stopped at its first CUDA call with `initialization error`. Two of the three have no public layout, so the device sends the host its own copy of the one question NVIDIA's library asks, never the guest's bytes. On the RTX 5090 with the host on 620.73.04, runtime programs, managed memory and two programs at once all ran with every value right. `nvfwd-check` runs a runtime check when a toolkit is there.

OpenCL isn't in the driver image: the guest has no NVIDIA OpenCL library and no ICD for it, so OpenCL finds no platform.

Now each boot with an image tells dpkg the host's driver is installed: `driver-package.sh` installs `nvfwd-host-driver`, a package with no files at the host's version, which provides `libcuda.so.1` and `libnvidia-ml.so.1` at that version, and `nvidia-opencl-icd`. That is what Ubuntu's CUDA packages ask for, so apt installs the toolkit and nothing of the driver. It's made again when the host's driver changes, and kept on a boot without the GPU. It only provides names: installing Ubuntu's driver on purpose still works, and apt takes `nvfwd-host-driver` away to do it. A guest that already has Ubuntu's libraries keeps them, and `nvfwd-check` names them with a warning. On a boot with the GPU, this puts the host's in their place in one go, and the toolkit and whatever else needed them stay:

    sudo /usr/lib/nvfwd/driver-package.sh --replace

apt says what it will remove, Ubuntu's libraries and the kernel-common and firmware packages that came with them, and asks first. A guest that has never booted with an image has no `nvfwd-host-driver` yet, and apt there still brings Ubuntu's driver. Tried on that RTX 5090: a fresh guest and an updated one got the package at boot through the image, the toolkit came with no driver package, the PTX kernel ran on the card and a restart was clean, and `--replace` cleared Ubuntu's driver from a guest that had it.

## A Linux you installed yourself

Any ISO the app doesn't install by itself makes a plain machine, which you install by hand in the viewer. If it's a Linux, its settings have a Linux GPU switch. With it on, the machine starts with the same device, driver image and jail as Ubuntu's, on its own firmware and disk, and with the GPU off it boots as it always did.

Once, as root in the guest:

    mount -o ro LABEL=NVFWD_DRIVER /mnt
    bash /mnt/setup/setup-own.sh

then reboot. `setup-own.sh` reads `/etc/os-release` and uses dnf, apt, pacman or zypper, so Fedora, Debian, Ubuntu, Arch, openSUSE and the distributions built on them. It refuses anything else, an image-based system like Silverblue, and Secure Boot. It installs the running kernel's headers, a compiler and what our programs need, builds our module and the stand-in for nvidia-modeset, and installs `nvfwd-gpu.service`, which brings the GPU up at each boot as in Ubuntu. With SELinux on, the scripts are labelled as programs and the image is mounted as libraries. It never turns SELinux off. After that, new scripts come with each driver image as for Ubuntu, without the packages: setting up again by hand is only needed if a new version wants more of them.

A new kernel needs a new build. Each boot builds for its kernel if it has to, and a hook builds as the kernel arrives, so the first boot doesn't wait: kernel-install on Fedora, the kernel's postinst and header_postinst hooks on Debian and Ubuntu, a pacman hook on Arch. openSUSE has no hook yet, so its first boot on a new kernel takes a minute or two longer. There's no DKMS: what's built depends on the host's driver as much as on the kernel, and the boot already rebuilds for either.

With GDM, the login screen and your desktop go on the GPU too, the way Ubuntu's does: nvidia-drm on the stand-in, and GNOME on Zink over NVIDIA's Vulkan driver. That covers Fedora Workstation, Debian and Ubuntu with GNOME. Plasma goes on the GPU the same way, with KWin told which card is the GPU's, behind Plasma Login (Fedora's KDE) or SDDM's Wayland login screen. The settings live in `/run/environment.d` for that boot only, so a boot without the GPU gets plain Mesa on the plain screen. If the login screen doesn't light the GPU's screen within 90 seconds, the guest boots again on the plain screen, and later boots with the same driver and kernel start there. Delete `/var/lib/nvfwd/desktop-failed` to try again, or put `desktop=plain` in `/etc/nvfwd/own-install.conf` to keep it plain. Any other display manager, and SDDM with its X11 login screen, stays on the plain screen for now, and there the GPU is for programs: CUDA, Vulkan, NVENC and NVDEC, `nvidia-smi`. On the GPU's desktop, X11 programs get the GPU too, through Xwayland on Zink as in Ubuntu, and a Vulkan program on Wayland needs `ENABLE_NVFWD_WSI=1` to show a window.

The viewer shows the GPU's frames once there are some, and the plain screen until then or when the guest says its desktop is there. The keyboard and mouse are QEMU's either way, and a Linux machine has the relative mouse that capturing it needs. The app's Shut Down is the VM's power button, so the setup makes that button shut down: logind acts on it, GNOME does by itself in a VM, and Plasma is told to in `/etc/xdg/powerdevilrc` unless you have one.

`nvfwd-check` says which parts work, and while the VM runs its row in the app says whether the guest brought its GPU up, and where its desktop is. Every network mode and a shared folder work with the GPU, in the same jail as Ubuntu's. The network card is the plain machine's Intel e1000e. With the machine off, `guesthouse-vm set MACHINE virtio-net on` makes it a virtio card in the same slot, which is several times faster into the guest and costs the host about half at the same rate. Every Linux has the driver, and the card keeps its name where the name comes from the slot. A disc you put in the drive while it runs can't be read in the jail.

Like Ubuntu's, it uses the card setup chose on a PC with more than one, and gets only that card's device files: see [Which card](#which-card).

What's tested: Fedora 45 Workstation and Fedora 45 KDE Plasma, installed by hand, with SELinux enforcing. The setup, `nvfwd-check`, CUDA, Vulkan and `nvidia-smi` all passed. GDM and GNOME, and Plasma Login and Plasma, came up on the GPU in the viewer, with automatic login and without, a Vulkan window and an X11 GL window drew, and Shut Down worked. After `dnf upgrade kernel` the next boot fetched the new kernel's headers and built for it. The build also passed in Debian 13 and Arch containers against their kernel headers. Debian, Ubuntu, Arch and openSUSE haven't run in a real guest yet, and openSUSE not even in a container.

## Flips and adaptive sync

The guest has one monitor, and its frames go to the viewer. A flip ends as the viewer takes the frame, so at the rate of the viewer's monitor, and the monitor's mode follows that rate within a second. With no viewer there, flips end on a grid at the last rate seen, which is `refresh_hz` until a viewer has ticked. The stand-in for `nvidia-modeset` has four module parameters for this; `modinfo nvidia-modeset` lists them, and all but `vrr` can be written in `/sys/module/nvidia_modeset/parameters/` while it runs.

| Parameter | Default | What |
|---|---|---|
| `follow_viewer` | `1` | Flips end as the viewer takes each frame, and the mode follows the viewer's rate. `0` leaves them to the grid |
| `refresh_hz` | `60` | The mode's rate while no viewer has ticked, kept within 1 to 1000. A program in the guest that takes the screen's frames, as a stream does, gets no more than this many a second. Written while the module runs, it is taken within a second once no viewer ticks. `options nvidia-modeset refresh_hz=120` in `/etc/modprobe.d` sets it from boot |
| `log_flips` | `0` | Logs each flip as it is committed and shown, with `vrr` at the end while adaptive sync is on |
| `vrr` | `1` | The connector offers adaptive sync (`vrr_capable`). While the compositor sets `VRR_ENABLED` on the CRTC, a flip with no viewer there ends as soon as its frame is out, never sooner than one frame time of the mode after the last one, instead of at the grid's next point. With a viewer a flip still ends as it takes the frame, and the mode follows a faster viewer but waits for adaptive sync to be off before it follows a slower one. Read once, at load: `nvidia-modeset.vrr=0` on the kernel's command line, or `options nvidia-modeset vrr=0` in a file of your own in `/etc/modprobe.d`, as the setup writes `nvfwd.conf` again |

Nothing changes until a compositor turns adaptive sync on. KDE Plasma does so for a program in full screen when System Settings, Display, Adaptive sync is Automatic, and for everything when it is Always. KWin sets a monitor it has no settings for to Never, and an account that used this monitor before it offered adaptive sync has Never saved, so it stays off until someone chooses otherwise there. GNOME does only with its experimental `variable-refresh-rate` feature. `modetest -M nvidia-drm -c` shows the connector's `vrr_capable`, and `modetest -M nvidia-drm -p` the CRTC's `VRR_ENABLED`.

## An AMD card

It has run on two integrated Radeons so far, mine and a tester's 780M, so a discrete or older card may not work yet; if it doesn't, the guest falls back to Venus or boots without the GPU, and never the NVIDIA path. Reports from real cards are welcome.

A PC with an AMD card, built in or not, can give its 3D to a Linux guest a different way: virtio-gpu's native context. QEMU's virtio GPU passes the guest's amdgpu commands to the host's card through virglrenderer, and the guest runs Mesa's own radeonsi and RADV on it. Nothing of the host's driver goes into the guest. The settings' Card row picks the card on a PC with more than one, and a machine gets either the NVIDIA card or an AMD one, never both. A PC with no NVIDIA card gives new Linux machines its first AMD card.

The host needs nothing but the install script. The release's QEMU is built with OpenGL and carries its own virglrenderer 1.3.0, with Venus and the amdgpu renderer on. It needs libdrm 2.4.121 or newer, which Ubuntu 24.04 and the distros built on it have, and the install script says so if it's older. QEMU is told to use RADV and Mesa's EGL and nothing else, and the jail lets it open the card's render node, list `/dev/dri` and nothing more there. Its frames are read back from the card for the viewer, the same way as the plain screen's.

The guest's side is a Mesa built with `-Damdgpu-virtio=true`, and few distros ship one. Arch does, so it needs nothing. Fedora 44 and 45, Debian sid, and Ubuntu 24.04, 26.04 and 26.10 don't. So the guest builds its own distro's Mesa again, at the version it has, with the distro's own options and that one added, and installs it as the distro's packages with `guesthouse1` on the version. That takes 5 to 10 minutes with 16 cores. A hook in apt or dnf builds it again whenever the distro updates Mesa, and until it's done GL goes through virgl and Vulkan runs on the CPU. The build's progress shows in the machine's row.

- **Ubuntu** does all of this by itself on its first boot.
- **A Linux you installed yourself** runs the same `setup-own.sh` as above, from the image the machine gets, and the setup builds Mesa there and then. Fedora and Debian-based distros are covered. Arch needs no build. openSUSE has no build yet, so it goes on Venus.

If the build fails, or Mesa still isn't on the card after it, the guest says why on its serial port, the row shows it, and the next start is on Venus: Vulkan on the host's RADV through virglrenderer's render server, and GL on virgl. A guest on Venus that later builds a working Mesa goes back to native context on the start after that.

It should work on any card the host's amdgpu driver runs: GCN, Polaris and RDNA 1 to 4. Neither Mesa's virtio path nor virglrenderer looks at the generation. Older GCN cards need the host's `amdgpu.si_support` or `amdgpu.cik_support`, as radeon takes them by default. Only a Radeon 610M, the iGPU of a Ryzen 9000, has been tried.

What's tested, on that iGPU: Ubuntu 26.04 installed by the app and Fedora 45 Workstation installed by hand, SELinux enforcing. In both, radeonsi and RADV were on native context, GNOME ran on the card, and a GL test and a Vulkan render and compute test all passed, with compute as fast as on the host. Both kept it after a reboot, and a Mesa update from the distro was built again by the hook. A build made to fail moved Fedora to Venus, where the same tests passed, and a new build moved it back.

## An Intel card on xe

This is an experiment, and it hasn't run on a card yet: I have no Intel card, so every part was built and tested without one. Reports from real cards are welcome.

An Intel card on the `xe` driver can go the same way as an AMD one: native context, with the guest's own iris and ANV on the host's card, and Venus if that fails. A card on `i915` isn't offered. A new machine never gets an Intel card by itself. The settings' Card row lists it after the AMD cards, marked experimental, and choosing it there is the switch.

Neither half is upstream. virglrenderer has no renderer for xe and Mesa's virtio layer for Intel speaks only i915, so both come from [cmspam's xe-native-context-enablement](https://github.com/cmspam/xe-native-context-enablement), under the MIT licence:

- **The host's half** is [`qemu/virglrenderer-xe.patch`](../../qemu/virglrenderer-xe.patch) on the release's virglrenderer 1.3.0, built with `xe-experimental` beside the amdgpu renderer. A guest on an AMD card is told nothing new by it.
- **The guest's half** is a patch on the Mesa the guest builds for itself, in [`setup/guest/amd/xe`](setup/guest/amd/xe), with `-Dintel-virtio-experimental=true` added to the build. There is one for Mesa 26.2, which Ubuntu 26.04 and Fedora 45 have, and one for 26.3. A Mesa with no patch made for it isn't built, and the guest goes on with Venus. So does Arch, which has no build here, and needs its `vulkan-virtio` package for that. The built packages have `guesthouse1xe` on the version, and that Mesa has AMD's native context too.

The patches' own tracker has reports of it working on a Core i7-13700H's Iris Xe, an Arc B580, an Arc Pro B50 and an Arrow Lake iGPU. On Lunar Lake and Panther Lake it has reports of the host's driver resetting the GPU at the guest's first draw, which leaves the desktop black, so those chips start on Venus. Panther Lake has also worked for the patches' author: `GUESTHOUSE_XE_NATIVE_ANYWAY=1` in the app's environment starts them on native context.

What can go wrong that an AMD card doesn't have: the renderer is new code that takes a guest's calls to the host's kernel driver, and it hasn't had upstream's review. A guest that hangs the GPU can cost the host's desktop a reset of that card.

The host's kernel has to let a guest choose how its memory is cached (`KVM_X86_QUIRK_IGNORE_GUEST_PAT` turned off), which QEMU 11 asks for by itself where the kernel can.

What's tested, without a card: the release's QEMU stage builds the patched virglrenderer with both renderers. The guest's own build script built and installed Ubuntu 26.04's Mesa 26.2.4 and Fedora 45's 26.2.8 with the patch, each in a container of that distro, and the built iris and ANV have the xe code in them. Nothing has drawn a frame.

## Video

NVENC and NVDEC work in a guest. With ffmpeg, H.264, HEVC and AV1 all encode on the card and decode on the card, and the decoded frames match a software decode exactly.

NVENC needs one more control, and it won't open a session without the driver's own answer. So that one call goes to the host, and the device only forwards it at its one size. `allow.txt` has a note on each entry video added.

An RTX 3080 Ti asks four more as NVENC opens a session: the caps in their older form with a pointer, an encoder reading `nvidia-smi` also asks for, and two with no public name. The device holds the smaller one to its 1 byte, and sends the host its own copy of the larger one's question, never the guest's bytes. With them, H.264 and HEVC encode on the card and decode on the card in a CachyOS guest, host driver 620.70.06. These cards have no AV1 encoder.

NVIDIA's limit on encode sessions still holds, because that answer is the driver's. This card stops at 12 on the host, and a guest stops at 12 too. They share the 12: with 8 starting on each side, 12 ran between them. `nvidia-smi` on the host doesn't count a guest's sessions, though.

Sunshine builds from its own source in a guest. Its startup check finds H.264, HEVC and AV1 through Vulkan, capturing with KMS. I haven't streamed to a client yet. Its direct NVENC path doesn't start, as CUDA gives the host's PCI address and the guest has no such card. A client also needs Sunshine's ports, and only SSH is forwarded in NAT mode.

## On a driver I haven't tried

Another point release of the same branch gets a warning and a try. In order, you'd see:

1. The app wants NVIDIA's source at your exact version, and says how to get it.
2. The tables made from that source have to match the ones in the device. If a driver moved a field the device checks, the GPU stays off, as QEMU would need a new build. They're the same at 615.71.09, 615.71.10 and 615.78.08. Branch 620 has tables of its own, made from 620.70.06, and the device picks by the loaded driver's version.
3. The guest builds its modules against your driver. A change there fails the build, which turns the GPU off and names the log.
4. The guest runs CUDA and Vulkan before it calls the GPU on. A call the allow list doesn't have shows up here: the GPU goes off, the plain desktop comes up, and the VM's `calls.log` has a `REFUSED` line for it. A call refused later, from a program the boot doesn't run, reaches that program as an error inside a call that worked, so it only says its own error. `nvfwd-check` names every kind of call the device has turned down since the VM started, which the guest can read in `/proc/driver/nvidia/nvfwd-refused`.
5. The sensor daemon knows the supported branches (615 and 620), so point releases on those branches report sensors too; on an unknown branch `nvidia-smi` shows N/A.

## How far to trust a guest

A Linux guest gets the GPU the way a program of yours does. It can do what your user can do to the card, it sees whole-card sensor and memory readings, and it can slow or crash your GPU session, which takes your desktop with it. It only gets calls on the list, it can only name its own GPU clients, and QEMU runs jailed with no root. As far as I could test, it can't reach QEMU's memory or anyone else's GPU work. A bug in this device only gets QEMU's jail, but a bug in NVIDIA's driver is a bug in your kernel. Treat a guest as being as trusted as you, and don't run one you don't trust.

## Limits

Each is a setting on the device, so `-device nvfwd,...,max-vram=12G`. A value of 0 for the rate turns it off. A machine's video memory cap in the app becomes `max-vram`, and a machine with no cap gets the card's size less what the host keeps, as a Windows guest does.

| Setting | Default | Past it |
|---|---|---|
| `max-call-rate` | 20,000 calls a second | the call waits on its own vCPU |
| `max-call-burst` | 200,000 calls | the same |
| `max-vram` | 8 GiB, and from the app the card less the host's share | out of memory, as on a full card |
| `max-sysmem` | 8 GiB | out of memory |
| `max-objects` | 65,536 | out of resources |
| `max-maps` | 7,168 | mmap fails with ENOMEM |
| `max-uvm` | 32 GiB | mmap fails with ENOMEM |

The defaults come from what a session really does. GNOME with Files and Terminal peaked at 2,902 forwarded calls a second, 920 objects and 241 mappings, and was never made to wait. A desktop with more on it will hold more, and I haven't measured one.

Vulkan needs more than a 2 GiB `max-vram`: at that value pipelines fail to create. Only memory the guest asks for is counted. Page tables and channels use video memory too, and those are held down only by the object limit. Nothing limits GPU time.

## The jail

QEMU runs in the same jail as a Windows guest's: `guesthouse-jail`, with the plan from `linux/app-core/src/vm_args/qemu_jail.rs`, and bubblewrap's namespaces around it where the PC allows them. On top of what any QEMU there gets, it can open the driver's control and UVM nodes and the chosen card's own node and render node, read the driver image and the allow list, and run the sensor daemon (`vm_args/forwarding_jail.rs`). It doesn't get a pid namespace, as in one QEMU's D-Bus display can't let the viewer in, and Landlock keeps it from tracing anything outside anyway. `setarch -L` goes on before the jail, whose filter won't let QEMU change its address layout. The launcher opens its unix sockets for it, the guest's input and the one its frames go out on among them, and the device takes the frames socket with `show-fd`. So it can't make a socket of its own, as a Windows guest's QEMU can't with its sound off, and it can't reach the session bus where the kernel's Landlock can't hold back sockets by path. A PC with no Landlock starts the guest without the GPU, unless the machine may start without a jail. The device won't run as root at all.

QEMU still opens `/dev/nvidia*` itself, and its filter doesn't look at ioctl numbers. The rest of the plan is a small proxy that owns those files and passes them to QEMU over a socket. That proxy has to answer live, as a guest opens a new file for each mapping.

## Tests

`python3 -m unittest discover -s guest/linux/setup/tests -p 'test_*.py'` needs Python and bash.

`make -C guest/linux/tests/device QEMU=/path/to/patched/qemu BUILD=/somewhere` runs the device's checks with no GPU and no VM, under ASan and UBSan. It needs `libasan`, `libubsan` and glib's headers.

`tests/` has small programs for CUDA, Vulkan and OpenGL, and `sensorrate`, which shows that sensor calls wait for the call rate. The CUDA and Vulkan ones count wrong values, and `glbench` writes an image to compare with a run on the host. `cudavec` goes through CUDA's driver API and `cudartcheck` through the CUDA runtime, which is what a program built with `nvcc` uses and which asks the driver for more as it starts. The runtime comes with a CUDA toolkit, not the driver, so on a guest without one `nvfwd-check` skips it and says so.
