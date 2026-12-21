# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
# Usage in Windows PowerShell 5.1: .\Profile-App.ps1 -Exe 'C:\Games\Demo.exe' -ArgumentList @('-windowed', 'Map One')
# Use -OutputRoot 'D:\Profiles' to choose the parent of the fresh capture folder.
# Live: .\Profile-App.ps1 -Exe 'C:\Games\Demo.exe' -LiveDirectory 'Z:\Run01' -LiveSeconds 300
# Add -LiveEngine Godot for FPS from the launched game's stdout.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string] $Exe,
    [string[]] $ArgumentList = @(),
    [string] $OutputRoot = "$env:LOCALAPPDATA\Kosmodrom\Profiles",
    [switch] $CheckRenderer,
    [switch] $LiveProcessCost,
    [switch] $LiveGpu,
    [ValidateNotNullOrEmpty()][string] $LiveDirectory,
    [ValidateSet('Godot')][string] $LiveEngine,
    [ValidateRange(1,3600)][int] $LiveSeconds = 300,
    [ValidateRange(1,64)][int] $LiveMiB = 32,
    [ValidateRange(1,4096)][int] $LiveRawMiB = 1024
)

$ErrorActionPreference = 'Stop'
if ($LiveDirectory) {
    if ($CheckRenderer) { throw 'Use CheckRenderer separately from live capture.' }
    $exchange = Get-Item -LiteralPath $LiveDirectory -Force
    if ($exchange -isnot [IO.DirectoryInfo]) { throw 'LiveDirectory must be an existing empty directory.' }
    if (!('KosmLiveProfile' -as [type])) {
        Add-Type -Path (Join-Path $PSScriptRoot 'LiveProfile.cs')
    }
    if ($LiveEngine -and ![KosmLiveProfile].GetMethod('StartGodot')) {
        throw 'Use the matching LiveProfile.cs and start a fresh PowerShell window.'
    }
} elseif ($LiveGpu -or $LiveProcessCost -or $LiveEngine -or $PSBoundParameters.ContainsKey('LiveSeconds') -or $PSBoundParameters.ContainsKey('LiveMiB') -or
          $PSBoundParameters.ContainsKey('LiveRawMiB')) {
    throw 'Specify LiveDirectory to enable live export.'
}

# Keep progress visible on the information stream and out of the success pipeline.
function Write-ProfileStatus([string] $Text) {
    Write-Information -MessageData $Text -InformationAction Continue
}

# Windows PowerShell's ProcessStartInfo accepts a single command line.
# Double backslashes before a quote or the closing delimiter for the CRT.
function ConvertTo-KosmArgument([string] $Value) {
    if ($Value.Contains([char]0)) { throw 'An argument contains a NUL character.' }
    if ($Value.Length -gt 0 -and $Value -notmatch '[\s"]') { return $Value }
    $escaped = $Value -replace '(\\*)"', '$1$1\"' -replace '(\\+)$', '$1$1'
    return '"' + $escaped + '"'
}

$file = Get-Item -LiteralPath $Exe
if ($file -isnot [IO.FileInfo] -or $file.Extension -ne '.exe') {
    throw 'Specify a path to an existing .exe file.'
}
if ($OutputRoot -notmatch '^[a-z]:[\\/]') {
    throw 'OutputRoot must be an absolute path on a local drive.'
}
$root = [IO.Path]::GetFullPath($OutputRoot)
$drive = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($root))
if ($drive.DriveType -notin 'Fixed', 'Removable') {
    throw 'Choose a local fixed or removable drive for OutputRoot.'
}
$leaf = (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 12)
$folder = [IO.Path]::Combine($root, $leaf)
if ($folder.Length -gt 220) { throw 'Choose a shorter OutputRoot. The capture folder limit is 220 characters.' }

$start = [Diagnostics.ProcessStartInfo]::new()
$start.UseShellExecute = $false
$start.FileName = $file.FullName
$start.WorkingDirectory = $file.DirectoryName
if ($LiveEngine -eq 'Godot') {
    $start.RedirectStandardOutput = $true
    # Put engine options before any "--" separating game-specific arguments.
    $hasFps = $false
    foreach ($arg in $ArgumentList) {
        if ($arg -ceq '--' -or $arg -ceq '++') { break }
        if ($arg -ceq '--print-fps') { $hasFps = $true; break }
    }
    if (!$hasFps) {
        $ArgumentList = @('--print-fps') + $ArgumentList
    }
}
$quoted = foreach ($value in $ArgumentList) { ConvertTo-KosmArgument $value }
$start.Arguments = $quoted -join ' '
# Remove inherited driver overrides only in the environment for this launch.
foreach ($key in @($start.EnvironmentVariables.Keys)) {
    if ($key -match '^(RUXNUMD_|RUXN_CAPTURE_|RUXN_LOG_|RUXN_SHADER_DUMP$|RUXN_PASS_PROFILE$|RUXN_RESIDENCY_STATS$)') {
        $start.EnvironmentVariables.Remove($key)
    }
}
$start.EnvironmentVariables['RUXNUMD_PROFILE_DIR'] = $folder
$start.EnvironmentVariables['RUXNUMD_FRAME_STATS'] = '1'

[void][IO.Directory]::CreateDirectory($root)
[void](New-Item -ItemType Directory -Path $folder)
Write-ProfileStatus "Kosmodrom profile folder $folder"
if ($LiveDirectory) {
    Write-ProfileStatus "Live export for up to $LiveSeconds seconds, $LiveMiB MiB sent or $LiveRawMiB MiB read."
    Write-ProfileStatus "To stop export, create STOP in the exchange directory or here: $folder"
    Write-Warning 'Local UMD logs keep growing until the game and its children exit. Check disk space before playing.'
    $live = [KosmLiveProfile]::new($folder, $exchange.FullName, $LiveSeconds,
                                   ([long]$LiveMiB * 1MB), ([long]$LiveRawMiB * 1MB))
    $process = $null
    try {
        $process = [Diagnostics.Process]::Start($start)
        if ($LiveEngine -eq 'Godot') { $live.StartGodot($process) }
        else { $live.Start($process.Id) }
        Write-ProfileStatus "Started PID $($process.Id). Watching this launch and inherited profiles, including after launcher exit."
        $nextGpu = [DateTime]::UtcNow
        $sampleGpu = $LiveGpu.IsPresent
        while ($true) {
            if ($LiveProcessCost) { $more = $live.Poll($process) }
            else { $more = $live.Poll() }
            if (!$more) { break }
            if ($sampleGpu -and [DateTime]::UtcNow -ge $nextGpu -and !$process.HasExited) {
                # The guest can have no counters at all on a virtual adapter.
                # A missing engine is different from a measured idle engine.
                $peak = -1
                try {
                    $engines = Get-CimInstance -ClassName Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine `
                        -Filter "Name LIKE 'pid_$($process.Id)_%'" -OperationTimeoutSec 2 -ErrorAction Stop
                    foreach ($engine in $engines) {
                        if ($engine.Name.StartsWith("pid_$($process.Id)_") -and
                            $null -ne $engine.UtilizationPercentage -and $engine.UtilizationPercentage -le 100) {
                            $peak = [Math]::Max($peak, [int]$engine.UtilizationPercentage)
                        }
                    }
                } catch {
                    $sampleGpu = $false
                }
                if (!$process.HasExited -and !$live.Gpu($process.Id, $peak)) { break }
                $nextGpu = [DateTime]::UtcNow.AddSeconds(2)
            }
            Start-Sleep -Milliseconds 100
        }
        Write-ProfileStatus "Live export ended ($($live.Reason)), $($live.RawBytes) local bytes read."
        if ($live.RawBytes -eq 0) { Write-Warning 'No UMD data. Verify the driver and process inheritance.' }
        if ($live.Reason -eq 'staging_closed') {
            Write-Warning 'Packet staging closed. Check the Mac receiver for confirmation of a requested stop.'
        } elseif ($live.Reason -notin 'stop', 'time_limit') { throw "Incomplete export ($($live.Reason))." }
        if ($process.HasExited) { exit $process.ExitCode }
        Write-ProfileStatus 'The application is still running. Its exit status is unknown.'
    } finally {
        try { $live.Dispose() }
        finally {
            if ($process) {
                # The game still owns the other end of the redirected pipe.
                # Keep draining it locally after STOP without publishing data.
                if ($LiveEngine -eq 'Godot' -and !$process.HasExited) {
                    Write-ProfileStatus 'Export closed. Leave this window open until the game exits to drain stdout.'
                    $process.WaitForExit()
                }
                $process.Dispose()
            }
        }
    }
    return
}
$process = [Diagnostics.Process]::Start($start)
try {
    Write-ProfileStatus "Waiting for $($file.Name) (PID $($process.Id)). Child programs can inherit the profile settings."
    if ($CheckRenderer -and !$process.WaitForExit(2000)) {
        try {
            # Only the launched process. Omit paths, window titles and arguments.
            $process.Refresh()
            $sample = @('Sample 1', "ProcessName : $($process.ProcessName)", "Id : $($process.Id)")
            $sample += @($process.Modules.ModuleName | Where-Object {
                $_ -match '^(ruxnumd(32)?|winemetal(32)?|d3d(9|10|10warp|11|12)|dxgi|SDL[23]|opengl32|vulkan-1)\.dll$'
            })
            [IO.File]::WriteAllLines([IO.Path]::Combine($folder, 'APPS.TXT'), [string[]]$sample)
        } catch {
            Write-Warning 'Graphics module sample unavailable. Waiting for the application to exit.'
        }
    }
    $process.WaitForExit()
    $code = $process.ExitCode
} finally {
    $process.Dispose()
}

$logs = [IO.Directory]::GetFiles($folder, 'umd-*.log')
Write-ProfileStatus "$($file.Name) exited with code $code. Found $($logs.Length) UMD log(s)."
if (!$logs.Length) {
    Write-Warning 'No UMD log yet. A launcher may hand off to another process. Check for a profiling-capable Kosmodrom driver and a D3D11 or D3D12 workload.'
} else {
    # Each UMD keeps its own new file open for writing. OpenRead asks for
    # shared reads only, so a live writer produces a sharing violation.
    foreach ($log in $logs) {
        try {
            [IO.File]::OpenRead($log).Dispose()
        } catch [IO.IOException] {
            if (($_.Exception.GetBaseException().HResult -band 0xffff) -eq 32) {
                Write-Warning 'A profile file is still in use. A child process may still be recording.'
            } else {
                Write-Warning "Could not check the profile file $log"
            }
            break
        }
    }
}
Write-ProfileStatus 'Only the requested EXE was awaited. If a game or child is still running, close it before copying this folder.'
Write-ProfileStatus 'On the host, run kosm-apps on the copied folder.'
if ($CheckRenderer) {
    Write-ProfileStatus 'For the optional graphics module sample, use kosm-apps --renderer on that folder.'
}
exit $code
