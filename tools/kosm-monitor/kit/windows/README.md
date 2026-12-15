# Windows game profiles

Copy Profile-App.ps1 and LiveProfile.cs together to a local folder in the Windows guest. Run Windows PowerShell there as the user who plays the game. Use a fresh PowerShell window when updating these files. Launch only a trusted program. Adjust the two paths below for the game and the new session folder printed by the Mac.

~~~powershell
.\Profile-App.ps1 -Exe 'C:\Games\Demo.exe' -LiveDirectory 'Z:\Session' -LiveProcessCost
~~~

- Add -LiveGpu for optional Windows GPU engine samples. Windows may lack the counters. Sampling can affect performance.
- Add -LiveEngine Godot only for Godot titles that accept --print-fps. The launcher reads the game's standard output until exit. Only matching FPS values are sent.
- For an offline profile omit all Live options. Add -CheckRenderer for an optional graphics module sample. Profiles in the local Kosmodrom folder under LOCALAPPDATA can include child processes.
- The default export limits are five minutes, 32 MiB sent and 1 GiB read. The receiver started from Finder allows ten minutes including setup. The export only sends selected driver data, process identifiers and the optional counters. Keep the shared folder private.
- Stopping export leaves local driver logging active until all profiled processes exit. Logs can grow large. Watch free space and close the game before copying the folder. Profiling starts with the process and cannot attach to a running game.
