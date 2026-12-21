# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
# Usage: pwsh -NoProfile -File test_export.ps1 NEW_DIRECTORY
param([Parameter(Mandatory = $true)][string] $Out)
$ErrorActionPreference = 'Stop'
$kit = Join-Path $PSScriptRoot 'kit'
$tokens = $null
$errors = $null
[void][System.Management.Automation.Language.Parser]::ParseFile(
    (Join-Path $kit 'windows/Profile-App.ps1'), [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw $errors }
Add-Type -Path (Join-Path $kit 'windows/LiveProfile.cs')
$root = New-Item -ItemType Directory -Path $Out
$source = New-Item -ItemType Directory -Path (Join-Path $root 'input')
$share = New-Item -ItemType Directory -Path (Join-Path $root 'packets')
$process = [Diagnostics.Process]::GetCurrentProcess()
$live = [KosmLiveProfile]::new($source.FullName, $share.FullName, 15, 1048576, 4194304)
try {
    $live.Start($process.Id)
    if (!$live.Gpu($process.Id, -1)) { throw $live.Reason }
    if (!$live.Gpu($process.Id, 53)) { throw $live.Reason }
    $log = Join-Path $source "umd-$PID-0x1234.log"
    [IO.File]::WriteAllText($log, "umd process v=1 pid=$PID umd=arm64 exe=Example.exe`n")
    Start-Sleep -Milliseconds 1050
    if (!$live.Poll($process)) { throw $live.Reason }
    Start-Sleep -Milliseconds 1050
    if (!$live.Poll($process)) { throw $live.Reason }
    [IO.File]::AppendAllText($log, ("ignored`n" * 140000) +
        "umd12 frame 1 (15000 us since the last): draws 5, execute 1`n")
    $live.EndAfterExit()
    if ($live.Reason -ne 'stop' -or $live.RawBytes -ne (Get-Item $log).Length) { throw 'incomplete read' }
} finally {
    $process.Dispose()
    $live.Dispose()
}
