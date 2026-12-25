# Guesthouse's own screen in a Windows guest: the display driver the viewer's picture comes from,
# and the helper that gives the viewer's keys and pointer to Windows. report.ps1 runs this as SYSTEM
# at every start, and Send-Line is its. The host puts all of it in C:\Guesthouse\display before each
# start: this script, the helper, and, when it has a build of the driver, pkg\ with its DLL and INF,
# vdd_settings.xml and sign-and-install.ps1, whose top says what its certificate means. Where Guesthouse
# Tools has installed the same helper or the same build in C:\Program Files\Guesthouse, signed, the host
# gives none of it, and this uses the installed one: the driver's folder there is idd\, with its own
# sign-and-install.ps1 and the release's catalog. With no-driver.txt beside this script, the guest is on
# Guesthouse's own VMM, which shows the screen itself, and only the helper is set up.
$displayFolder = 'C:\Guesthouse\display'
$installed = Join-Path $env:ProgramFiles 'Guesthouse'
$installedDriver = Join-Path $installed 'idd'
$driverFiles = 'GuesthouseDisplay.dll', 'GuesthouseDisplay.inf'
# The build that was installed, or tried: "BUILD installed" or "BUILD tried N".
$displayMark = Join-Path $displayFolder 'installed.txt'
$displayLog = Join-Path $displayFolder 'install.log'
$displayHardwareId = 'Root\GuesthouseDisplay'
# A build that won't go in is tried at this many starts, then left.
$displayTries = 3
$helperProgram = Join-Path $displayFolder 'guesthouse-screen-helper.exe'
if (-not (Test-Path -LiteralPath $helperProgram)) { $helperProgram = Join-Path $installed 'guesthouse-screen-helper.exe' }
$helperTask = 'Guesthouse screen helper'
# One helper as SYSTEM, which keeps another in whichever session has the screen, so the viewer
# reaches the sign-in screen and Windows' own questions too.
$helperArguments = '--follow-session'

# The folder the driver is installed from, with pkg\ in it: the one the host gave, or the installed one.
function Get-DriverFolder {
    foreach ($folder in $displayFolder, $installedDriver) {
        $given = (Test-Path -LiteralPath (Join-Path $folder 'sign-and-install.ps1')) -and (Test-Path -LiteralPath (Join-Path $folder 'vdd_settings.xml'))
        foreach ($name in $driverFiles) { $given = $given -and (Test-Path -LiteralPath (Join-Path (Join-Path $folder 'pkg') $name)) }
        if ($given) { return $folder }
    }
}

# A build is its DLL and INF: a new one has a new name here, and is installed over the old.
function Get-DisplayBuild([string]$Folder) {
    $hashes = foreach ($name in $driverFiles) {
        (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path (Join-Path $Folder 'pkg') $name)).Hash
    }
    $hashes -join '-'
}

# Whether the driver's device is here and working.
function Test-DisplayDevice {
    $ours = Get-PnpDevice -Class Display -ErrorAction SilentlyContinue | Where-Object {
        $_.Status -eq 'OK' -and
            (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_HardwareIds -ErrorAction SilentlyContinue).Data -contains $displayHardwareId
    }
    [bool]$ours
}

# Installs the build the host gave, once: gives what to say of it.
function Install-Display {
    $folder = Get-DriverFolder
    if (-not $folder) {
        if (Test-DisplayDevice) { return 'driver in place; the host gave none' }
        return 'no driver: the host had none to give'
    }
    $build = Get-DisplayBuild $folder
    $was = @("$(Get-Content -LiteralPath $displayMark -TotalCount 1 -ErrorAction SilentlyContinue)" -split '\s+')
    $same = $was.Count -ge 2 -and $was[0] -eq $build
    if ($same -and $was[1] -eq 'installed' -and (Test-DisplayDevice)) { return 'driver in place' }
    # Guesthouse Tools' setup writes the build it installed, as this does.
    $setupInstalled = "$(Get-Content -LiteralPath (Join-Path $installedDriver 'installed.txt') -TotalCount 1 -ErrorAction SilentlyContinue)".Trim()
    if ($setupInstalled -eq $build -and (Test-DisplayDevice)) {
        Set-Content -LiteralPath $displayMark -Value "$build installed" -Encoding ascii
        return 'driver in place, from Guesthouse Tools'
    }
    $tries = if ($same -and $was[1] -eq 'tried' -and $was.Count -eq 3) { [int]$was[2] } else { 0 }
    if ($tries -ge $displayTries) { return "driver not installed, after $tries tries: see $displayLog" }
    Set-Content -LiteralPath $displayMark -Value "$build tried $($tries + 1)" -Encoding ascii
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $folder 'sign-and-install.ps1') $folder *> $displayLog
    if (-not (Test-DisplayDevice)) { return "driver not installed (try $($tries + 1) of $displayTries): see $displayLog" }
    Set-Content -LiteralPath $displayMark -Value "$build installed" -Encoding ascii
    'driver installed'
}

# Has the helper start with Windows, as SYSTEM, and starts it now. A task of another program or
# with other words is made again, and what it was running is stopped first.
function Set-DisplayHelper {
    if (-not (Test-Path -LiteralPath $helperProgram)) { return 'no helper: the host had none to give' }
    $task = Get-ScheduledTask -TaskName $helperTask -ErrorAction SilentlyContinue
    $right = $task -and $task.Actions.Count -eq 1 -and $task.Actions[0].Execute -eq $helperProgram -and
        $task.Actions[0].Arguments -eq $helperArguments -and $task.Principal.UserId -eq 'SYSTEM'
    if (-not $right) {
        if ($task) { Stop-ScheduledTask -TaskName $helperTask -ErrorAction SilentlyContinue }
        Get-Process -Name 'guesthouse-screen-helper' -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
        $action = New-ScheduledTaskAction -Execute $helperProgram -Argument $helperArguments
        $trigger = New-ScheduledTaskTrigger -AtStartup
        $principal = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
        $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 999 `
            -RestartInterval (New-TimeSpan -Minutes 1) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
        Register-ScheduledTask -TaskName $helperTask -Action $action -Trigger $trigger -Principal $principal `
            -Settings $settings -Force | Out-Null
    }
    # Running already, it stays: the task starts no second one.
    Start-ScheduledTask -TaskName $helperTask
    if ($right) { 'helper in place' } else { 'helper set to start with Windows' }
}

# What the screen stands on now, in a line: the driver's device, the monitors Windows has, and the
# helper. A viewer that waits for the screen is explained by this.
function Get-DisplayState {
    $devices = @(Get-PnpDevice -Class Display -ErrorAction SilentlyContinue | Where-Object {
        (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_HardwareIds -ErrorAction SilentlyContinue).Data -contains $displayHardwareId
    } | ForEach-Object { "$($_.Status) problem $([int]$_.ConfigManagerErrorCode)" })
    $monitors = @(Get-PnpDevice -Class Monitor -PresentOnly -ErrorAction SilentlyContinue |
        ForEach-Object { "$(($_.InstanceId -split '\\')[1]) $($_.Status)" })
    $helpers = @(Get-Process -Name 'guesthouse-screen-helper' -ErrorAction SilentlyContinue | ForEach-Object { "session $($_.SessionId)" })
    $task = Get-ScheduledTask -TaskName $helperTask -ErrorAction SilentlyContinue
    $last = if ($task) { '0x{0:x}' -f ($task | Get-ScheduledTaskInfo).LastTaskResult } else { 'none' }
    "device: $(if ($devices) { $devices -join ', ' } else { 'none' }); monitors: $($monitors -join ', '); " +
        "helper task: $(if ($task) { $task.State } else { 'none' }), last result $last, running in: $($helpers -join ', ')"
}

if (Test-Path -LiteralPath (Join-Path $displayFolder 'no-driver.txt')) { Send-Line 'display: only the helper, as the VMM shows the screen' }
else { try { Send-Line "display: $(Install-Display)" } catch { Send-Line "display: driver failed: $($_.Exception.Message)" } }
try { Send-Line "display: $(Set-DisplayHelper)" } catch { Send-Line "display: helper failed: $($_.Exception.Message)" }
Start-Sleep -Seconds 3
try { Send-Line "display: $(Get-DisplayState)" } catch { Send-Line "display: state unknown: $($_.Exception.Message)" }
$helperLog = Join-Path $env:ProgramData 'Guesthouse\screen-helper-session.log'
foreach ($line in @(Get-Content -LiteralPath $helperLog -Tail 4 -ErrorAction SilentlyContinue)) { Send-Line "display: helper said: $line" }
