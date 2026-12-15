# Kosmodrom Monitor

On the Mac press Command-K in Guesthouse and choose **Kosmodrom Monitor**. Double-click **Kosmodrom Monitor.command** in Finder. The launcher uses Python 3.9 or later, Terminal, the Mac folder chooser and your default browser. It opens no listener. The live and application dashboards use German labels.

## Start with one game

1. Choose **Show Windows launcher**. Copy the files in the [Windows folder](windows/README.md) to a local folder in the Windows guest. Use a Kosmodrom driver that supports per-process profiles. Close the game before profiling.
2. Choose **Live monitor**. Choose a private writable folder already shared with just that guest. Keep the report folder outside the entire share. The monitor creates a new session directory and prints its name in Terminal. If there is no share, use the offline procedure below.
3. In Windows start the game with the launcher, pointing it at the **new session directory** as seen by Windows. The dashboard updates every two seconds. To stop early, reopen the monitor, choose **Stop live export** and select that session directory. This requests an export stop. The game and local logging can continue.
4. After the game and any children close, open **Saved reports** to search the local catalogue by game, date or report type. Open it again after a new capture to refresh the list. A complete live session ends with stop or time_limit and zero partial lines. Live events use guest read time and Mac receipt time. Replaying a recording does not recover the original times.

With no share, run the launcher without a live directory. Copy the finished local profile folder to the Mac. Choose **Application profile** or **Compare two profiles** and select the copied folders in order. The filterable report groups processes by EXE and driver architecture. It can show different programs with the same filename together.

## What the numbers mean

- The game may query both D3D11 and D3D12. Look for actual draw activity. A rejected query or fallback alone cannot identify the cause of an incorrect picture.
- Godot FPS comes from the root process when requested. Each D3D12 timing sample measures a single gap between Present calls. The driver skips samples. Those timings cannot measure visible FPS.
- Optional CPU and RAM show the launched process's share of guest CPU capacity and its working set. GPU reports the busiest available Windows GPU engine for that PID. Many virtual adapters expose no such counters. A missing value says nothing about Metal utilization.
- **Mac frame changes** needs a separate local window.log containing timed centre hashes and two sequence numbers. Check the moving scene first. The tool reads hashes only, so an overlay can change the result. A gap means the measurement is incomplete. An unchanged centre can also be a static scene.

Reports stay in the local Kosmodrom Reports folder in your home directory. Before sharing any report, review program names, process IDs, scene labels and diagnostics. Delete the report, exchange and Windows profile folders when no longer needed. No report is sent automatically.

## Command line

From this directory use Python 3 in isolated mode. The report command validates already captured Kosmodrom benchmark logs. No command starts a VM or installs a driver.

~~~sh
python3 -IB kosm-live watch /path/to/share/session /path/to/new-run --open-dashboard
python3 -IB kosm-live stop /path/to/share/session
python3 -IB kosm-live compare /path/to/run1 /path/to/run2 > games.html
python3 -IB kosm-apps /path/to/profile --html > profile.html
python3 -IB kosm-apps --compare /path/to/before /path/to/after --html > changes.html
python3 -IB kosm-bench game-diagnose /path/to/profile
python3 -IB kosm-bench fps /path/to/capture --frames 100 400 --json
python3 -IB kosm-bench report /path/to/benchmark.log
~~~

Live export is selective. The first example of each allocation group is retained. For a full application report use the original completed logs. Offline input is limited to 128 profiles of up to 1 GiB each and 64 KiB per line. Benchmark and frame logs are capped at 32 MiB. A frame window can cover at most one hour.
