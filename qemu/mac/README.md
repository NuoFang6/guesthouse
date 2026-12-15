# QEMU for the Mac host

The Mac host runs its machines in QEMU on Hypervisor.framework, with the guest's graphics device in a process of its own, `guesthouse-pvg-host`. QEMU needs a few changes for that. They're the patches in `patches/`, on QEMU's master at commit `6bf90d4fc5027567cb704d7888f5ec792b4ed75a` (2026-11-24, version 11.1.91), applied in order.

| Patch | Author | What |
|---|---|---|
| `0001` to `0004` | Lucas Amaral | Patches 1 to 4 of Mohamed Mediouni's series "[RFC PATCH v8 00/10] vmapple: making it work on the latest macOS host releases" on qemu-devel, 2026-09-16. When a guest touches a device's memory with an instruction Hypervisor.framework doesn't decode for QEMU (an access with no syndrome, such as a load or store of a pair of registers), QEMU used to stop the machine. With these it decodes the instruction itself and carries on. |
| `0006` | s3k000 | `pvg-fwd`, a PCI device that shows the guest what `apple-gfx-pci` shows and forwards its registers and interrupts over a socket to the process that has the device. |
| `0007` | xnixy | `host-loopback=off` for QEMU's user network, the same as `qemu/qemu-host-loopback.patch` for the Linux host. A Linux machine's network has it, so the guest reaches no service on the Mac's loopback through 10.0.2.2. |
| `0008` | xnixy | Holds the decoding of `0001` to `0004` to the access that faulted. The instruction is read again from guest memory after the exit, so each access it makes has to lie in the faulting address's page and go the same way, read or write, or the guest gets a data abort. A failed decode is reported once. |
| `0011` | s3k000 | Makes each vCPU thread ask for latency QoS tier 0 (`THREAD_LATENCY_QOS_POLICY`), with a precedence that keeps its priority at 37. A halted vCPU waits inside Hypervisor.framework, and macOS gives the timeout that wakes it for the guest's timer leeway by the thread's latency QoS: up to a quarter of the wait and 5 ms at tier 1, which QEMU's threads had, an eighth and 1 ms at tier 0. The user-interactive class would give tier 0 too, but the kernel squashes it to user-initiated in a process that is no app. A guest timer 11 ms away fired 2 to 3 ms late, and KDE's compositor missed frames at 60 Hz; now 1 ms. The tier is read back, and a refusal is reported once. |
| `0012` | s3k000 | Kosmodrom for `pvg-fwd`: when the graphics process offers it in its READY, the device gets BAR 4 (a doorbell page the guest writes without waiting, and a page of registers QEMU keeps) and four MSI vectors, the third of them Kosmodrom's. QEMU hands the process the doorbell's read end and, at the guest's SETUP, where the guest put its two pages and the offset between the Mac's clock and the guest's. A process that doesn't offer it gets the device as before. |
| `0013` | s3k000 | `-accel hvf,tso=on`: every processor of the machine runs in the Mac's TSO memory model, x86's ordering of loads and stores (`ACTLR_EL1.EnTSO`, which Hypervisor.framework takes since macOS 15). Off unless asked, and nothing changes then. With it, a guest that translates x86 programs (FEX in a Linux guest) needs no ordering of its own making. The bit is set when a processor is made and again whenever QEMU puts its state into one (a reset, a processor brought up by PSCI), and QEMU ends with a message if the Mac does not take it. The guest's kernel is not held to it: its own write to the register reaches the processor without coming to QEMU. Linux doesn't write it. The app asks for it only for a Linux machine whose `machine.json` says `"tso": true`. |
| `0014` | s3k000 | Gives a discarded range of guest memory back to the Mac. On macOS a shared block with a file, as the guest's `memory-backend-shm` is, could not be discarded at all (no `fallocate` hole punch, and `F_PUNCHHOLE` does not take a shared memory object), so a balloon gave nothing back. Now each resident page of the range is read once through QEMU's mapping (pages only the guest wrote are otherwise not cleaned) and the range is marked `MADV_FREE_REUSABLE` and `MADV_FREE`: the pages leave QEMU's footprint and the Mac takes them when it wants memory. Pages under a live Metal buffer are wired and stay as they are. The app's balloon (`memory_give_back` in a Linux machine's `machine.json`) reports the guest's free memory to it. |
| `0015` | s3k000 | `kosm-only=on` for `pvg-fwd`: a PCI function of an identity of its own, 1af4:10f1, with Kosmodrom's BAR 4 and four MSI vectors and none of the device's registers, for a graphics process that makes no device of Apple's framework (`--kosm-only`). BAR 4 also gets eight registers for the firmware's early framebuffer, so the same small UEFI driver (`mac/pvgfb`) serves both devices. A device without the property is as before. |
| `0016` | Guesthouse | Adds `guesthouse-usb-mic`, a USB Audio Class 1 microphone. The viewer feeds 48 kHz mono signed 16-bit little-endian PCM through its `chardev` property. |
| `0017` | Guesthouse | Adds `guesthouse-usb-camera`, a high-speed USB Video Class webcam. Its `chardev` receives tight 640 × 480 YUY2 frames at 10 fps from the viewer. The controller has eight USB 2 root ports alongside its four USB 3 ports. At full speed, the camera offers 160 × 120. |
| `0018` | Guesthouse | Preserves high-speed xHCI ASAP isochronous transfer cadence across host poll delays of up to 2 ms. |
| `0019` | Guesthouse | Exposes per-backend playback volume and mute over QMP and applies them after the guest codec gain. |
| `0020` | s3k000 | `mtu=` on `-netdev user` sets libslirp’s transmit and receive MTU together. A Linux machine with `"large_mtu": true` gets the same MTU on its VirtIO network card. |
| `0026` | Guesthouse | Batches socket reads for the Windows VideoToolbox port up to 64 KiB when the guest has posted enough receive buffers. The other serial channels keep their original limits. |

Each of the list's patches is as its author sent it, with his name, date, message and sign-off, and none of them is in QEMU yet. Patches 5 to 10 of the series are about QEMU's `apple-gfx` and its machine for macOS guests, which the Mac host doesn't use, so they aren't here. Nor is `apple-gfx` built: the Mac host has no device of Apple's ParavirtualizedGraphics framework. `0005`, `0009` and `0010` were for it and are gone; the numbers of the others stay.

The first four are here because the Windows guest has only ever been run on a QEMU that has them. A Linux guest with our driver runs without them: its register accesses are all single loads and stores.

None of this goes to QEMU. `pvg-fwd`, `0007`, `0008`, `0011`, `0012`, `0013`, `0014` and `0015` have no Signed-off-by for that reason.

## Disk flushes on macOS

Patch `0022` adds `file.full-fsync=on` to `-drive format=raw,...`. A flush for that file asks the drive to empty its write cache with `F_FULLFSYNC`. A failed or unsupported full flush reports an I/O error. The raw format also handles force-unit-access writes in this mode, so the file sees the completed write before deciding whether it needs a flush.

The Mac host leaves the option out for the default `fsync` mode. It uses QEMU's existing `cache.no-flush=on` for `none`, which risks data loss. See the [Mac host settings](../../mac/README.md).

## Building it

```sh
brew install glib pixman libslirp libusb ninja pkgconf
sh qemu/mac/build.sh
sh mac/build-pvg-host.sh
```

`build.sh` fetches that one commit from QEMU's own git, checks it against the commit's hash and its tree's hash before anything else, applies the patches, and builds `qemu-system-aarch64` with Hypervisor.framework, the network, the human monitor and CoreAudio, and none of QEMU's other optional parts. The human monitor is built in for `mouse_set`: every machine has a mouse beside its tablet, for games, and that command says which of the two gets the buttons. The app sends it through the QMP sockets it already has, and no monitor is opened. CoreAudio is what a Linux machine's sound card plays through. The viewer opens the Mac microphone with the user's permission and adds the USB microphone to the guest while sharing is enabled. It takes a few minutes. It writes `target/mac-helpers/`, laid out as `mac/nightly.sh --helpers` takes it:

- `qemu-system-aarch64`, and `guesthouse-pvg-host` from `mac/build-pvg-host.sh`. In the app they go to `Contents/Helpers`.
- `Frameworks/`, the libraries QEMU links that macOS doesn't have (glib and what glib needs). QEMU finds them through its rpaths, in the app's `Contents/Frameworks` and in this folder.
- `Resources/qemu/`, the firmware (`edk2-aarch64-code.fd` and `edk2-aarch64-vars.fd`), where a QEMU in the app finds it, with `licences/` (QEMU's, the firmware's and the libraries') and `SOURCE.txt`, which names the commit, the patches and the libraries' versions.

In the app, QEMU is signed with the hardened runtime and the one entitlement Hypervisor.framework asks for, `com.apple.security.hypervisor` (`mac/Nightly/entitlements/qemu-system-aarch64.entitlements`). The graphics process is signed with the hardened runtime and no entitlements.

`--configure-only` stops after QEMU's configure. `QEMU_SLIRP=disabled` builds without the network, if you don't have libslirp and don't want QEMU to fetch it.

The patches are GPL-2.0-or-later, as the parts of QEMU they change are. QEMU itself is under its own licences, in its `COPYING` and `LICENSE`.

## WebDAV connections

Patch `0023` adds `guestfwd=tcp:server:port-unix-connect:path` on Unix with libslirp 4.2 or newer. Each guest TCP connection opens a separate stream to the same Unix socket. The Mac agent checks for this option in QEMU’s help before starting a shared folder server.

## NVMe transfers

Patch `0024` counts the pages left after the first, possibly partial, page of an NVMe transfer. QEMU reserves the scatter-gather entries once and reads only the physical region page (PRP) entries it needs. For an aligned 32 KiB transfer with 4 KiB pages, PRP1 names the first page and the list supplies seven more addresses (56 bytes). A list that starts partway through a page can still link to a longer list on the next page. Lists of up to 32 entries use a local buffer. The patch leaves the data transfers, disk cache and flush policy unchanged.

## Idle time on Apple silicon

Patch `0025` handles a PSCI CPU_SUSPEND call directly in HVF's X0 and X1 when the vCPU state is current. The controller still returns the same status, and HVC and SMC retain their different rules for advancing the program counter. Tracing the call, single stepping, guest debugging, nested virtualization, TSO and pending register updates use the existing full register transfer.

With the in-kernel interrupt controller, Hypervisor.framework handles ordinary WFI waits. The patch leaves these waits, interrupt delivery and timer deadlines unchanged. A guest using only WFI gets no saving from the PSCI change.

To measure a quiet interval, issue QMP `x-accel-stats` once at each end. It calls each vCPU thread once per query. Compare counters by vCPU index within one run. `thread-cpu-ns` is the host CPU time charged to that thread. `psci-suspend-fast` counts calls handled directly, including rejected parameters. `wfi-ns` is time waiting for interrupts, reported only when supported by the macOS 27 SDK, runtime and virtual interrupt controller. A missing value means unavailable. To express a thread's CPU use as a percentage of one core, divide its CPU time delta by elapsed wall time in the same units and multiply by 100. Do not subtract WFI time from thread CPU time.
