// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! The Windows guest's side: a start-time task, and the graphics driver's entry it runs.
//!
//! **The start-time task** (`START_TASK_FILE`, kept in Windows as `C:\ProgramData\Guesthouse\
//! guesthouse-start.ps1`) is a scheduled task that Windows runs at every start as SYSTEM, as the
//! other hosts' guest agent is (`guest/windows/setup.ps1`, task `gpupv-agent`), but with no
//! network door: it looks for the disk labelled `RUXN`, and when that holds `GHRUN.TXT` it runs
//! each entry once and writes the entry's result line into `GHSTAT.TXT` beside it, where the Mac
//! reads it. With no disk it waits a while for one (a USB disk can come up after the task starts)
//! and then does nothing. The label is all that names the stick, so a volume from a mounted disc
//! image never counts: a person without administrator rights can mount an ISO labelled `RUXN`, and
//! the task would run its entries as SYSTEM. A USB disk passed through to the machine with that
//! label still counts; only a signed run list would tell the Mac's stick from it. An install from this version registers it at the first logon; a machine
//! installed before it gets it from `ONE_TIME_COMMAND`, run once by the person.
//!
//! **The graphics driver's entry** (`graphics_driver_script`) runs the package's own
//! setup program and does not take its word alone: it checks the driver store holds the version
//! and asks Windows which version the device runs. When the new one is in the store but the device
//! still runs the old one, it says `restart`, the task restarts Windows, and at that start the
//! entry only checks again. A failure says the version Windows still runs, which `pnputil` left in
//! place.

use super::carrier::{GRAPHICS_DRIVER, RUN_FILE};
use super::report::Outcome;
use crate::install::driver;
use crate::install::windows::{STATUS_FILE, STICK_LABEL};

/// The start-time task's script, on the stick and in Windows.
pub const START_TASK_FILE: &str = "guesthouse-start.ps1";

/// The start-time task's version, which it says when it finds a stick. A later one that can do
/// more says a higher number.
pub const START_TASK_VERSION: u32 = 1;

/// How long the task waits for the stick at a start, in seconds. Windows can start the task before
/// it has given the USB disk a letter; with no stick, the task waits this long and ends.
const STICK_WAIT_SECONDS: u32 = 90;

/// How long the task may run before Windows stops it: a driver install takes a minute or two.
const TASK_LIMIT_MINUTES: u32 = 30;

/// The one thing a person types in a Windows machine installed before the start-time task, in
/// PowerShell opened with Run as Administrator, while the app's stick is attached. It installs the
/// task from the stick and runs it once, so the driver waiting there goes in at once.
pub const ONE_TIME_COMMAND: &str = r#"powershell -ExecutionPolicy Bypass -File "$((Get-Volume -FileSystemLabel RUXN).DriveLetter):\guesthouse-start.ps1" -Register"#;

/// PCI identifier of Kosmodrom's display device (PowerShell regex).
const DISPLAY_IDS: &str = r"^PCI\\VEN_1AF4&DEV_10F1(?:&|\\)";

/// Windows' error for a device that runs its old driver until a restart (`CM_PROB_NEED_RESTART`),
/// and `pnputil`'s exit code that says the same (`ERROR_SUCCESS_REBOOT_REQUIRED`).
const NEEDS_RESTART_PROBLEM: u32 = 14;
const RESTART_PENDING_EXIT: u32 = 3010;

/// A PowerShell function, `Get-GuesthouseDriverVersion`, giving the version of the driver the
/// device runs as three numbers (the INF's `DriverVer` has four, a package's version three), or
/// an empty string when there is none.
pub fn driver_version_function() -> String {
    r#"function Get-GuesthouseDriverVersion {
  $device = Get-GuesthouseDisplayDevice
  if (-not $device) { return '' }
  $found = Get-CimInstance Win32_PnPSignedDriver -ErrorAction SilentlyContinue |
    Where-Object { $_.DeviceID -eq $device.PNPDeviceID } | Select-Object -First 1
  if ($found -and ([string]$found.DriverVersion) -match '^(\d+)\.(\d+)\.(\d+)') {
    return '{0}.{1}.{2}' -f $Matches[1], $Matches[2], $Matches[3]
  }
  return ''
}
function Get-GuesthouseDisplayDevice {
  Get-CimInstance Win32_PnPEntity -Filter 'Present = TRUE' -ErrorAction SilentlyContinue |
    Where-Object { $_.PNPDeviceID -match '@DEVICE@' } | Select-Object -First 1
}
"#
    .replace("@DEVICE@", DISPLAY_IDS)
}

/// The start-time task's script. `-Register` installs it as the task first; the install's first
/// logon and `ONE_TIME_COMMAND` run it so.
pub fn start_task_script() -> String {
    r#"# Guesthouse's start-time task: runs what GHRUN.TXT on the disk labelled RUXN lists, once
# each, and writes each result to GHSTAT.TXT beside it, where the Mac reads it.
param([switch]$Register)
$TaskName = 'GuesthouseStart'
$Folder = Join-Path $env:ProgramData 'Guesthouse'
$Self = Join-Path $Folder '@SELF@'
$StickWaitSeconds = @WAIT@
@SAY@
function Find-Stick {
  for ($i = 0; $i -lt $StickWaitSeconds; $i++) {
    # The Mac attaches the stick as a USB disk. A disc image is not it: anyone signed in may mount
    # an ISO of any label, and what this task runs, it runs as SYSTEM.
    $volume = Get-Volume -FileSystemLabel '@LABEL@' -ErrorAction SilentlyContinue |
      Where-Object { $_.DriveLetter -and $_.DriveType -ne 'CD-ROM' } | Select-Object -First 1
    if ($volume) { return [string]$volume.DriveLetter }
    Start-Sleep -Seconds 1
  }
  return ''
}

if ($Register) {
  New-Item -ItemType Directory -Force -Path $Folder -ErrorAction Stop | Out-Null
}
# Apply the same protection on every start, even with no stick attached.
$dir = $Folder
@LOCK@
if ($Register) {
  if ($PSCommandPath -ne $Self) { Copy-Item -Force $PSCommandPath $Self }
  $action = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument ('-NoProfile -ExecutionPolicy Bypass -File "{0}"' -f $Self)
  $trigger = New-ScheduledTaskTrigger -AtStartup
  $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Minutes @LIMIT@)
  Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger -User 'SYSTEM' -RunLevel Highest -Settings $settings -Force | Out-Null
}

$d = Find-Stick
if (-not $d) { exit 0 }
Say $d 'guesthouse: start task @VERSION@'
# A newer task on the stick takes this one's place from the next start.
$offered = '{0}:\@SELF@' -f $d
if (-not $Register -and (Test-Path $offered) -and (Test-Path $Self)) {
  if ((Get-FileHash $offered).Hash -ne (Get-FileHash $Self).Hash) { Copy-Item -Force $offered $Self }
}
$runFile = '{0}:\@RUN@' -f $d
if (-not (Test-Path $runFile)) { exit 0 }
$said = [System.IO.File]::ReadAllText(('{0}:\@STATUS@' -f $d)).Split("`n") | ForEach-Object { $_.Trim([char]0, [char]13, ' ') }

$restart = $false
foreach ($entry in Get-Content $runFile) {
  $fields = $entry.Split("`t")
  if ($fields.Count -ne 4 -or $fields[0] -ne 'run') { continue }
  $name = $fields[1]
  $file = $fields[2]
  $result = $fields[3]
  if ($name -cnotmatch '^[a-z0-9-]{1,32}$' -or $file -notmatch '^[A-Za-z0-9._-]{1,64}\.ps1$' -or $result -cne "guesthouse: $name") { continue }
  $earlier = @($said | Where-Object { $_.StartsWith("$result ") })
  # A result that is final was said at an earlier start: this entry is done.
  if (@($earlier | Where-Object { $_.StartsWith("$result ok ") -or $_.StartsWith("$result failed ") }).Count -gt 0) { continue }
  $arguments = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', ('{0}:\{1}' -f $d, $file), '-Drive', $d)
  if (@($earlier | Where-Object { $_.StartsWith("$result restart ") }).Count -gt 0) { $arguments += '-AfterRestart' }
  $out = & powershell.exe @arguments 2>$null
  $line = @($out | ForEach-Object { [string]$_ } | Where-Object { $_.StartsWith("$result ") }) | Select-Object -Last 1
  if (-not $line) { $line = "$result failed 0xnoresult" }
  Say $d $line
  if ($line.StartsWith("$result restart ")) { $restart = $true }
}
if ($restart) { shutdown.exe /r /t 10 /c 'Guesthouse restarts Windows to finish putting a driver in.' }
"#
    .replace("@SAY@", &crate::install::windows::say_helper())
    .replace("@LOCK@", crate::guest_channel::scripts::WIN_LOCK_FOLDER)
    .replace("@SELF@", START_TASK_FILE)
    .replace("@WAIT@", &STICK_WAIT_SECONDS.to_string())
    .replace("@LIMIT@", &TASK_LIMIT_MINUTES.to_string())
    .replace("@LABEL@", STICK_LABEL)
    .replace("@VERSION@", &START_TASK_VERSION.to_string())
    .replace("@RUN@", RUN_FILE)
    .replace("@STATUS@", STATUS_FILE)
}

/// The graphics driver's entry for a package of `version`: says exactly one line beginning with
/// `guesthouse: graphics-driver`, in the words `report` reads.
pub fn graphics_driver_script(version: &str) -> String {
    r#"# Guesthouse: puts the graphics driver package on this disk into Windows, for the start-time task.
param([string]$Drive, [switch]$AfterRestart)
$Want = '@WANT@'
$Result = '@RESULT@'
# Fast startup resumes the last session instead of starting Windows, and then this task does not
# run at the next start the Mac makes for a driver: off, as a new machine has it.
Set-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Power' -Name HiberbootEnabled -Value 0 -Type DWord -ErrorAction SilentlyContinue
@VERSION_FUNCTION@
function Get-DeviceProblem {
  $device = Get-GuesthouseDisplayDevice
  if ($device) { return [int]$device.ConfigManagerErrorCode }
  return -1
}
function Test-InStore {
  $store = Join-Path $env:windir 'System32\DriverStore\FileRepository'
  foreach ($folder in Get-ChildItem $store -Directory -Filter '@INF@_*' -ErrorAction SilentlyContinue) {
    $inf = Get-Content -Raw -ErrorAction SilentlyContinue (Join-Path $folder.FullName '@INF@')
    if ($inf -match ('(?m)^\s*DriverVer\s*=\s*[^,]*,\s*' + [regex]::Escape($Want) + '(\.\d+)?\s*$')) { return $true }
  }
  return $false
}

if ($AfterRestart) {
  $now = Get-GuesthouseDriverVersion
  if ($now -eq $Want -and (Get-DeviceProblem) -eq 0) { "$Result @OK@ $Want" }
  else { ("$Result @FAILED@ 0xnotloaded $now").TrimEnd() }
  exit 0
}
$code = (Start-Process -FilePath ('{0}:\@SETUP@' -f $Drive) -ArgumentList '--silent' -Wait -PassThru).ExitCode
$now = Get-GuesthouseDriverVersion
if ($code -ne 0 -and $code -ne @RESTART_EXIT@) {
  ("$Result @FAILED@ 0x{0:x8} $now" -f $code).TrimEnd()
  exit 0
}
if (-not (Test-InStore)) {
  ("$Result @FAILED@ 0xnostore $now").TrimEnd()
  exit 0
}
$problem = Get-DeviceProblem
if ($now -eq $Want -and $code -ne @RESTART_EXIT@ -and $problem -eq 0) { "$Result @OK@ $Want" }
elseif ($problem -eq @NEEDS_RESTART@ -or $code -eq @RESTART_EXIT@ -or $now -ne $Want) { "$Result @RESTART@ $Want" }
else { ("$Result @FAILED@ 0xproblem$problem $now").TrimEnd() }
"#
    .replace("@WANT@", version)
    .replace("@RESULT@", &GRAPHICS_DRIVER.result_line())
    .replace("@VERSION_FUNCTION@", &driver_version_function())
    .replace("@INF@", driver::INF)
    .replace("@SETUP@", driver::SETUP)
    .replace("@RESTART_EXIT@", &RESTART_PENDING_EXIT.to_string())
    .replace("@NEEDS_RESTART@", &NEEDS_RESTART_PROBLEM.to_string())
    .replace("@OK@", outcome_word(&Outcome::Installed { version: None }))
    .replace("@RESTART@", outcome_word(&Outcome::NeedsRestart { version: String::new() }))
    .replace("@FAILED@", outcome_word(&Outcome::Failed { code: String::new(), still: None }))
}

/// The word a result line uses for an outcome, so the script and `report` cannot drift apart.
fn outcome_word(outcome: &Outcome) -> &'static str {
    match outcome {
        Outcome::Installed { .. } => "ok",
        Outcome::NeedsRestart { .. } => "restart",
        Outcome::Failed { .. } => "failed",
    }
}

#[cfg(test)]
mod tests;
