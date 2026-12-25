# guesthouse-kosm-panel

Open **Kosmodrom** from the Linux app menu or the Windows 11 ARM64 Start menu in a Guesthouse guest on macOS. Both versions use GPUI and the Guesthouse window components in `shared/ui`, follow the desktop's appearance, and use the same navy and turquoise K icon.

On Linux, the `kosm-mesa` driver package includes the panel, its desktop entry, the helper and its polkit action. The panel shows driver status, checks graphics APIs and runs an installed GravityMark benchmark, monitors a running 3D program and lets you change graphics routing, FEX and supported Steam settings. See [The Kosmodrom window](../../drivers/linux-pvg/README.md#the-kosmodrom-window).

The Windows graphics-driver package installs the app under `%ProgramFiles%\Guesthouse\Kosmodrom` and creates a Start menu shortcut for all users. The panel reads the Kosmodrom display adapter's Plug and Play status, driver service and version, and current display mode. **Display** opens Windows Settings for resolution, scaling and supported HDR. **Graphics** opens per-app graphics preferences. Use **Look again** to refresh the adapter details after making a change. **Performance** and **Monitor** are the other pages.

## Performance

The **Performance** page shows the Mac's chip and guest summary, checks which graphics APIs work on Kosmodrom, starts a user-installed copy of GravityMark, and compares this Mac's newest result with earlier saved runs and built-in reference measurements. `guesthouse-kosm-panel --page performance` opens the window on it. Probing, discovery and file reads run off the window's thread when the page is first shown and on **Look again**, and never while a benchmark is running.

- **What is asked and how:** The chip name (`kosm_caps.name`) comes from Kosmodrom's read-only device page; guest OS, processors, memory and the active Kosmodrom driver's bare version come from the guest system (when Kosmodrom's driver is not active, the heading says "Kosmodrom driver not active" and runs save without a driver). Each graphics API (`Direct3D 12`, `Vulkan`, `Direct3D 11`, `OpenGL`) is asked in a short-lived child process (`guesthouse-kosm-panel --probe-api WORD`, 10-second timeout with a 2-second kill wait and a 12-second watchdog inside the child, 4 KiB JSON cap) and each row updates as soon as its probe finishes, so a driver that crashes or hangs only affects its own row. On Linux, Direct3D 12 and Direct3D 11 are shown as translated through Proton into Vulkan without running a probe.
- **GravityMark is not shipped:** Kosmodrom does not bundle or download Tellusim's GravityMark. **Open the website** opens `https://gravitymark.tellusim.com/` only when clicked. On Linux, run the installer (`GravityMark_1.89_arm64.run`) in your home or Downloads folder; Kosmodrom searches `$HOME`, `~/Applications`, `~/Downloads` and `/opt` for a `GravityMark*` folder holding `bin/GravityMark.arm64` and `data.zip`. On Windows, it searches `%ProgramFiles%\GravityMark`, `%ProgramFiles(x86)%\GravityMark` and `%LOCALAPPDATA%\Programs\GravityMark`.
- **Preset and running:** `1920 × 1080` windowed, VSync off, temporal antialiasing on, `200,000` asteroids, sensors off, about 3 minutes (`-fullscreen 0 -vsync 0 -temporal 1 -width 1920 -height 1080 -asteroids 200000 -fps 1 -info 1 -sensors 0 -benchmark 1 -close 1 -times FILE`). Each run belongs to a dedicated thread (Linux `PR_SET_PDEATHSIG`, Windows job object with `KILL_ON_JOB_CLOSE`), refreshes chip and driver facts once per run or queue before starting GravityMark, reads the first and last 512 KiB of logs past 1 MiB, takes a complete result even when a limit ends a hung exit, and stops without blocking the window's thread. When more than one API is offered, **Run all** runs them one after another in the order of the choices with a 5-second pause between runs; **Stop** ends the whole sequence, and any API that fails or crashes is noted in the warning notice while the rest continue. Only runs that finish at the standard preset and GravityMark version are compared; a run whose window was resized reports that it isn't compared, and a failed run saves nothing. Vulkan runs in full screen (`-fullscreen 1`) on a Windows desktop no taller than the preset plus a title bar: Windows would cut the window there, and GravityMark cancels a benchmark whose window changes its size. A run that cancelled itself is ended after five seconds, with its reason.
- **How results are shown:** **This Mac** is the newest saved result matching the Mac chip currently read from the device page; while the chip is unknown or missing, no result is labelled **This Mac**, and the rate in the Graphics APIs rows is this chip's only. The newest saved result of each other chip (and any result saved without a chip) stands as **Your earlier result** in a softer accent colour. Each bar shows the mean rate and names its bare driver version; under it stand the typical rate (`1 / median frame delta` from `-times`, when present), 1% low rate, score, date (omitted when before 2026-01-01 or later than tomorrow), and for reference bars the guest's processors and memory. When typical and mean rates are more than a quarter apart and the entry has no note of its own, the note line flags uneven frame pacing. When this chip has comparable results for two or more driver versions on an API, a **Driver history** card below the comparison lists up to 5 drivers newest first (by file order) with each change against the row below it (within 5% shown as "about the same").
- **Where results lie and sharing:** Saved results live in `$XDG_STATE_HOME/kosmodrom/benchmarks.json` (defaulting to `~/.local/state/kosmodrom/benchmarks.json`) on Linux and `%LOCALAPPDATA%\Kosmodrom\benchmarks.json` on Windows, keeping at most the last 200 entries in file order; old files without `median_fps` still load cleanly. Unreadable or newer-format files are left untouched and reported by file name; only foreign files are moved aside to `benchmarks.json.old` (`.old.1` through `.old.9`), and a result that could not be saved stays in the page for this session with a warning. Nothing is sent anywhere. **Forget my results** asks once and removes that file if it belongs to Kosmodrom. **Copy results** enables once both system facts and driver probe answers are ready and puts a plain-text summary (heading line, graphics APIs with versions or reasons, and this chip's newest result of each API, with no user name, host name or path) on the clipboard.
- **Adding a reference result:** Run GravityMark with a released Kosmodrom driver (bare version, e.g. `0.4.4` or `0.1.25`), the guest's default settings and the standard preset above, one run per entry. **Copy results** gives the measured mean, typical (`median_fps`), 1% low (`low_fps`) and score directly from the finished run. Add `fps`, `median_fps`, `low_fps`, `score`, UTC `unix` timestamp, guest shape (`vcpus`, `memory_gib`, `gpu_cores`) and any limiting `note` (such as a display refresh cap) to `assets/benchmarks.json`, then run `cargo test -p guesthouse-kosm-panel` to validate the file.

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
| `src/pages.rs` | The Linux window's pages: Status, Performance, Monitor, Programs, x86-64 programs |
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
| `src/performance/model.rs` | What the Performance page knows: API support, guest facts, benchmark preset and results |
| `src/performance/support.rs`, `support_wire.rs`, `support_vulkan.rs`, `support_linux.rs`, `support_windows.rs`, `support_wgl.rs` | Probes each graphics API in a child process with timeout and capped JSON output |
| `src/performance/system.rs`, `system_windows.rs` | Reads the Mac's chip name from the device page and the guest's OS, CPUs, memory and driver |
| `src/performance/gravitymark.rs`, `gravitymark_run.rs`, `gravitymark_proc.rs`, `gravitymark_tests.rs`, `gravitymark_run_tests.rs`, `times.rs` | Finds an installed GravityMark copy, runs it on a dedicated thread with OS child-lifetime guards and limits, reads head+tail logs and summarizes `-times` (mean, median, 1% low) |
| `src/performance/queue.rs` | Sequential "Run all" queue state machine and failure summary |
| `src/performance/results.rs`, `results_tests.rs` | Loads, appends (capped at 200 by file order), rotates foreign files aside and forgets this account's saved `benchmarks.json` |
| `src/performance/reference.rs`, `assets/benchmarks.json` | Built-in reference measurements and comparability helpers |
| `src/performance/format.rs`, `format_tests.rs`, `chart.rs`, `chart_tests.rs`, `share.rs` | Pure presentation logic (driver version, date bounds, API rows, elapsed bar, comparison bars, driver history, clipboard summary and tests) |
| `src/performance/cards.rs`, `cards_comparison.rs`, `page.rs`, `page_run.rs`, `page_state.rs` | The Performance page, its cards, look/run state and run orchestration, shared by both windows |
| `src/windows.rs` | The Windows window: its Graphics page (adapter query, display status, links to Windows Settings), Performance page and Monitor page |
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
