# Windows 11 ARM64 KMDF Kosm-Bus v1.0 Driver Suite

Paravirtual Windows 11 ARM64 kernel drivers for the Kosm-Bus v1.0 PCIe hub
(`PCI\VEN_1AF4&DEV_10F2&SUBSYS_4B425258`), pairing cleanly with `ruxnwddm` on
Profil B Function 0 (`1af4:10f1`).

## Profil B PCIe Slot Table

| Function | PCI ID | Subsystem ID | Driver | Role |
|---|---|---|---|---|
| `00:06.0` (or `00:10.0`) | `1af4:10f1` | — | `ruxnwddm.sys` | Kosmodrom WDDM GPU & Display |
| `00:06.1` (or `00:10.1`) | `1af4:10f2` | `5258:4b42` (`SUBSYS_4B425258`) | `kosmbus.sys` | Kosm-Bus v1.0 PCIe Hub FDO |

`inf/kosmbus.inf` matches `PCI\VEN_1AF4&DEV_10F2&SUBSYS_4B425258` independently
of slot address (covering both `00:06.1` and `00:10.1`) and enables up to 32
MSI-X vectors (`MSISupported = 1`, `MessageNumberLimit = 32`).

## Architecture

- **`kosmbus.sys`** (`src/kosmbus_core.c`) — KMDF PCIe Bus FDO:
  - Maps **BAR 0** (512 KiB Device/Uncached MMIO via `MmMapIoSpaceEx(..., PAGE_READWRITE | PAGE_NOCACHE)`)
    for global control registers, the 16-entry Service Directory (`0x1000..0x13FF`),
    per-service 16 KiB doorbell pages (`0x04000..0x43FFF`), and MSI-X tables.
  - Maps **BAR 4** (64 MiB default, clamped via `KOSM_BUS_REG_SHM_BAR4_SIZE`, Normal
    Write-Back via `MmMapIoSpaceEx(..., PAGE_READWRITE)`) for ARM64 atomic SPSC rings.
  - Validates `KOSM_BUS_MAGIC` (`"KBUS"`), negotiates 64-bit global features, asserts
    `KOSM_BUS_STATUS_GUEST_OK`, connects up to 32 MSI-X message interrupts, handles
    Admin vector `0` epoch updates, and enumerates dynamic KMDF child PDOs
    (`KOSMBUS\INPUT`, `KOSMBUS\FS`, `KOSMBUS\STREAM`, `KOSMBUS\NET`, `KOSMBUS\AUDIO`,
    `KOSMBUS\MEMCTRL`) exposing `GUID_KOSMBUS_INTERFACE_STANDARD`.
- **`kosminput.sys`** (`src/kosm_input_hid.c`) — Virtual HID Framework (VHF) child FDO (`KOSMBUS\INPUT`):
  - Consumes BAR 4 Input SPSC ring (`+0x00000000`, 64 KiB, MSI-X 4) and emits
    composite HID reports: Keyboard (Usage Page `0x07`), Relative Mouse (`0x01`),
    and Absolute Digitizer/Tablet (`0x0D`, `0..32767`).
- **`kosmstream.sys`** (`src/kosm_stream_win.c`) — Multiplexed Stream child FDO (`KOSMBUS\STREAM`):
  - Exposes Win32 overlapped device interfaces matching Linux `/dev/kosm/{agent,clipboard,drop,vdec,apps}`:
    - `\\.\KosmAgent` (Ch 0, TX 512 KiB / RX 512 KiB, MSI-X 10)
    - `\\.\KosmClipboard` (Ch 1, TX 1 MiB / RX 1 MiB, MSI-X 11)
    - `\\.\KosmDrop` (Ch 2, TX 256 KiB / RX 4 MiB, MSI-X 12)
    - `\\.\KosmVdec` (Ch 3, isolated 4 MiB slice, TX 2 MiB / RX 1 MiB, MSI-X 13)
    - `\\.\KosmApps` (Ch 4, TX 512 KiB / RX 512 KiB, MSI-X 14)
- **`kosmnet.sys`** (`src/kosm_net_ndis.c`) — NetAdapterCx / NDIS 6.80 child FDO (`KOSMBUS\NET`):
  - Multi-queue (2..4 TX/RX queue pairs) over BAR 4 Net slice (`+0x02a10000`, 16 MiB),
    MTU up to 32768 (max 65521), MAC from `struct kosm_net_header`, MSI-X RX/TX DPCs
    (`16..23`), checksum/TSO offloads, and batched TX doorbells.
- **`kosmaudio.sys`** (`src/kosm_audio_wave.c`) — WaveRT / PortCls child FDO (`KOSMBUS\AUDIO`):
  - 48 kHz 16-bit stereo (and optional 32-bit float) PCM playback/capture over BAR 4
    Audio slice (`+0x03a10000`, 2 MiB, MSI-X 24/25), lock-free atomic mixer volume/mute
    sync (`mixer_volume`/`mixer_muted`), and 500 ms silence auto-stop matching host
    `mac/kosm-bus-host/src/audio.rs`.

## MSI-X Vector Map

| Vectors | Service | Role |
|---|---|---|
| `0` | Admin | Host epoch / reset / clock notifications (`kosmbus.sys`) |
| `1..3` | GPU | Reserved for GPU hub signaling |
| `4..5` | Input | Virtual HID input ring wakeup (`kosminput.sys`) |
| `6..9` | FS | Reply ring (`6`) and FSEvents async notify (`8`) |
| `10..15` | Stream | Agent (`10`), Clipboard (`11`), Drop (`12`), VDEC (`13`), Apps (`14`) |
| `16..23` | Net | RX queues 0..3 (`16..19`), TX queues 0..3 (`20..23`) |
| `24..25` | Audio | Playback (`24`) and Capture (`25`) |
| `26` | MemCtrl | Host memory pressure notifications |

## Building

### Host Syntax-Check & C11 ABI Verification (no WDK required)

```sh
sh guest/drivers/windows-kosm-bus/build.sh --syntax-check
```

Compiles all five driver source files with `/usr/bin/clang -std=c11 -Wall -Wextra -Werror`
against the self-contained stubs in `test/wdk_stub/` and executes `test/abi_test.c` to
verify every `include/kosm_bus_proto.h` structure size and field offset.

### ARM64 Cross-Build with Windows WDK

Requires the same WDK/SDK layout documented in `guest/drivers/windows-pvg/BUILDING.md`
(WDK 10.0.28000 for ARM64 + `lld-link`, plus optional `SIGN_CERT`/`SIGN_KEY` for `osslsigncode`):

```sh
sh guest/drivers/windows-kosm-bus/build.sh ROOT
# or with an explicit WDK path:
WDK_ROOT=/path/to/wdk/c sh guest/drivers/windows-kosm-bus/build.sh out/
```

Outputs `kosmbus.sys`, `kosminput.sys`, `kosmstream.sys`, `kosmnet.sys`, `kosmaudio.sys`,
and `inf/*.inf` into `ROOT/build/windows-kosm-bus/`.

## Installation on Windows 11 ARM64

1. Generate and sign `kosmbus.cat` covering the `.sys` and `.inf` files with the same
   test/production certificate used for `ruxnwddm` (on Windows: `New-FileCatalog -CatalogVersion 2.0`
   and `Set-AuthenticodeSignature`).
2. Enable test-signing if using a self-signed certificate (`bcdedit /set testsigning on`) and
   import the public certificate into `LocalMachine\Root` and `LocalMachine\TrustedPublisher`.
3. Install the bus and child service INFs from an elevated PowerShell prompt:

```powershell
pnputil /add-driver .\kosmbus.inf .\kosminput.inf .\kosmstream.inf .\kosmnet.inf .\kosmaudio.inf /install
```

4. Verify in Device Manager that **Guesthouse Kosm-Bus Paravirtual PCIe Hub** binds cleanly
   alongside **Guesthouse Kosmodrom Display** (`ruxnwddm`) and enumerates child services
   matching the host's advertised `HOST_FEATURES`.
