# guesthouse-kosm-panel

Open **Kosmodrom** from the Linux app menu or the Windows 11 ARM64 Start menu in a Guesthouse guest on macOS. Both versions use GPUI and the Guesthouse window components in `shared/ui`, follow the desktop's appearance, and use the same navy and turquoise K icon.

On Linux, the `kosm-mesa` driver package includes the panel, its desktop entry, the helper and its polkit action. The panel shows driver status, monitors a running 3D program and lets you change graphics routing, FEX and supported Steam settings. See [The Kosmodrom window](../../drivers/linux-pvg/README.md#the-kosmodrom-window).

The Windows graphics-driver package installs the app under `%ProgramFiles%\Guesthouse\Kosmodrom` and creates a Start menu shortcut for all users. The panel reads the Kosmodrom display adapter's Plug and Play status, driver service and version, and current display mode. **Display** opens Windows Settings for resolution, scaling and supported HDR. **Graphics** opens per-app graphics preferences. Use **Look again** to refresh the adapter details after making a change. **Monitor** is the second page.

## Monitor

The **Monitor** page shows how a running 3D program draws, in a Linux and in a Windows guest alike: the program and its API, pictures a second with a graph of the frame times, what it takes of the processors and the memory, the driver, what the driver could not do for it, a compatibility report, and the Mac's GPU share for the whole machine where the Mac reports it. `guesthouse-kosm-panel --page monitor` opens the window on it. The page looks at the guest only while it is shown, four times a second, and starts nothing.

Where the numbers come from, with no administrator and no switch set before the program starts:

| Number | Linux guest | Windows guest |
|---|---|---|
| Pictures and frame times | The driver's record of the program: `$XDG_RUNTIME_DIR/kosmodrom/feed-PID-API`, written by Kosmodrom's Vulkan driver at each present | The section `Local\KosmodromFeed-PID-API`, written by `ruxnumd.dll` at each Direct3D 10/11 and 12 present |
| Program and API | This account's processes in `/proc` and their mapped libraries | Programs with a window and their loaded modules |
| Processor and memory | `/proc/stat`, `/proc/meminfo`, `/proc/PID/stat` and `status` | `GetSystemTimes`, `GlobalMemoryStatusEx`, `GetProcessTimes`, the working set |
| Missing graphics features | The record's notes | The record's notes: table entries the driver has no code for |
| Mac's GPU | The word `gpu_busy_sample` of Kosmodrom's device page, mapped read-only through the render node | The same word through `D3DKMTEscape` |

The record is `guest/drivers/windows-pvg/kosm_monitor_feed.h`: 10 496 bytes of shared memory per process and API. The driver owns the counters. The overlay publisher uses one previously reserved word at byte 140 as a heartbeat. The record size and all counter offsets are unchanged. A program started with `KOSM_MONITOR=0` in its environment writes none. A program whose driver is older than the record still shows its API, processor and memory; the page then says that it has no frame times, and shows no number in their place. `sh tests/kosm/check-monitor-feed.sh` checks the reader against the drivers' writer.

**Diagnostics package.** "Show contents…" makes the package in memory and lists what is in it; "Write file" writes exactly that as `kosmodrom-diagnostics-DATE-TIME.json` (UTC) into `Documents/Kosmodrom` of the account. Nothing is sent anywhere. A program is in it by its file name alone: no arguments, no folders, no window contents.

### In-game overlay

Choose a corner and click **Show overlay** on the Monitor page. The overlay starts off. **Hide overlay** stops it while the game keeps running. On Windows and X11, **Ctrl+Shift+F10** also hides it if the shortcut is available. Under Wayland, assign a global shortcut to `guesthouse-kosm-panel --toggle-overlay` in the desktop settings. Wayland gives the compositor control over global keys. The shortcut command accepts an optional corner, for example `--toggle-overlay bottom-right`.

The button starts `guesthouse-kosm-panel --in-game` with `top-left`, `top-right`, `bottom-left` or `bottom-right`. The older `--overlay` spelling also works. This background process has no window. It follows the active 3D program and publishes opaque pixels four times a second. The driver draws those pixels directly into the game image, including in full screen. This requires a driver with in-game overlay support and its monitor feed enabled. The 288 × 144 panel needs an image at least that large. A dash means the measurement is unavailable.

Linux uses a tmpfs file beside the feed, replaced by rename. Windows uses a session section named `Local\KosmodromOverlay-PID-API` with a sequence counter. Both use the layout in `guest/drivers/windows-pvg/kosm_monitor_overlay.h`. The driver checks the heartbeat in the existing feed before opening either. If the publisher dies, its heartbeat expires after three seconds. Run `sh tests/kosm/check-monitor-feed.sh PATH_TO_MESA` to check both header copies and the bounds tests.

| File | What it is |
|---|---|
| `src/main.rs` | Opens the guest's panel. On Linux, prints the status on stdout and the error on stderr if opening a window fails |
| `src/guest.rs` | What the guest is, read only: Kosmodrom's state (sysfs `kosm`), the graphics device by its PCI ids, the driver package's version, the driver files, FEX, FEX's rule, and the status page's rows |
| `src/conf.rs` | `/etc/guesthouse/graphics.conf` read and written back as `route.c` reads it (`guest/drivers/linux-pvg/package/mesa-pkg/route.c`), each rule with its comments |
| `src/fex.rs` | FEX's rule, and FEX's Vulkan thunk for one program in the account's `~/.fex-emu/AppConfig`; a file the panel did not write is left alone |
| `src/steam.rs` | Plasma's `guesthouse-steam-quiet` switch |
| `src/root.rs` | `pkexec kosm-panel-helper graphics` and `fex on\|off`, and what the helper's end means |
| `src/window.rs` | The GPUI window: its size, its app id, the desktop's button layout |
| `src/view.rs` | The view: what is shown, what each control does, the text fields' keys. Looking and asking root run off the window's thread |
| `src/pages.rs` | The Linux window's pages: Status, Monitor, Programs, x86-64 programs |
| `src/tabs.rs` | The strip of the pages' names, for both windows |
| `src/monitor/model.rs` | What the monitor knows: programs, APIs, frame times and their statistics, usage, the driver |
| `src/monitor/feed.rs` | The driver's record read from its bytes, and followed from look to look |
| `src/monitor/collect.rs` | The `Backend` a guest system looks through, and the collector that makes snapshots of its looks and picks the program |
| `src/monitor/linux.rs` | The Linux backend |
| `src/monitor/win.rs`, `win_names.rs`, `win_gpu.rs` | The Windows backend, its rules for module and program names, and its way to the device page |
| `src/monitor/gpu.rs` | The Mac's GPU share from Kosmodrom's device page |
| `src/monitor/report.rs` | The compatibility report: findings from what was measured |
| `src/monitor/bundle.rs` | The diagnostics package |
| `src/monitor/page.rs` | The Monitor page, a view both windows show |
| `src/monitor/overlay.rs`, `overlay_linux.rs`, `overlay_windows.rs`, `hud.rs` | Draw and publish the overlay, handle shortcuts and manage its lifetime |
| `src/windows.rs` | The Windows window: its Graphics page (adapter query, display status, links to Windows Settings) and the Monitor page |
| `src/field.rs` | A one-line text field in the shared window's look, on `guesthouse_ui::line_edit` |

Run the panel's tests from the workspace root with

```sh
cargo test -p guesthouse-kosm-panel
```

On Linux it needs GPUI's development files (`guest/drivers/linux-pvg/package/vm-packages.sh` lists them), and `cargo build --release -p guesthouse-kosm-panel` makes `target/release/guesthouse-kosm-panel`. `guest/drivers/linux-pvg/package/vm-panel.sh` is how the package builds it.

For a native Windows build, use an ARM64 MSVC toolchain and the Windows SDK. From the workspace root, run

```sh
cargo build --release --locked --target aarch64-pc-windows-msvc -p guesthouse-kosm-panel
```

The executable is `target/aarch64-pc-windows-msvc/release/guesthouse-kosm-panel.exe`. Its embedded icon is also the running window's taskbar icon.
