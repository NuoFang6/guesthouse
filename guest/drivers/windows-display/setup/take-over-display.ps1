# Makes our indirect display the only display. Guesthouse's program does it (guesthouse-guest.exe
# take-over, guest/windows/app/src/take_over.rs): ours is the display whose monitor is the driver's
# (MONITOR\GHS0001, from its EDID), and one on a real GPU has all stay as it is. This has to run in the
# session at the console, as its user, as Windows only lets a session change its own displays.
# Usage: take-over-display.ps1 WIDTH HEIGHT HZ
# It says what it did, with the time, and whatever ran it keeps that: the session's helper in the
# guest's console log, or the host in its own log.
param([int]$Width = 1920, [int]$Height = 1080, [int]$Hz = 60)
$program = Join-Path (Join-Path $env:ProgramFiles 'Guesthouse') 'guesthouse-guest.exe'
if (-not (Test-Path -LiteralPath $program)) { "$(Get-Date -Format s) guesthouse-guest.exe is missing, leaving the displays as they are"; return }
# It has no window, so PowerShell waits for it only where something takes what it says.
& $program take-over $Width $Height $Hz | ForEach-Object { $_ }
if ($LASTEXITCODE -ne 0) { "$(Get-Date -Format s) guesthouse-guest.exe can't take over the displays ($LASTEXITCODE): update Guesthouse Tools" }
