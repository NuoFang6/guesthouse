# Hands the agent over to the service: from the gpupv-agent task of a guest made before the service,
# or to a service program guest-tools.ps1 made from new source. The guesthouse-handover task runs it,
# which guest-tools.ps1 starts, so it goes on once it has stopped the agent that started it. A
# program is taken to work once the agent it started listens on the network, as an agent does once
# it is up. Until then a boot starts the agent from before, wherever this is cut short, and a
# hand-over that fails gives that one back, and says why in handover.log. Once the service has it,
# C:\gpupv goes, as guest-tools.ps1 moved what the service needs out of it first. A test sets the
# folders, the port and how long each wait is.
param(
    [string]$Data = (Join-Path $env:ProgramData 'Guesthouse'),
    [string]$Old = 'C:\gpupv',
    # The service's program from now on; by default the one it has.
    [string]$Program = '',
    [int]$AgentPort = 8765,
    [int]$AnswerSeconds = 3,
    [int]$UpSeconds = 90
)
$ErrorActionPreference = 'Stop'
$folder = Join-Path $env:ProgramFiles 'Guesthouse'
$serviceName = 'GuesthouseAgent'
# A new program is tried under a service of its own, as the service keeps the one it has until then.
$trialName = 'GuesthouseAgentTrial'
$oldTask = 'gpupv-agent'
$handoverTask = 'guesthouse-handover'
$log = Join-Path $Data 'handover.log'

# What it says can't fail what it says it about.
function Write-Line([string]$Text) {
    try { Add-Content -LiteralPath $log -Value "$((Get-Date).ToString('s')) $Text" } catch { }
}

# The agent the task runs: Guesthouse's program, as setup makes the task of a guest whose service could
# not be made, or a script from before the program by -File, or either by the guard below.
function Get-TaskAgent($Task) {
    foreach ($action in @($Task.Actions)) {
        if ("$($action.Execute)" -like '*\guesthouse-guest.exe') { return $action.Execute }
        $arguments = "$($action.Arguments)"
        if ($arguments -match "& '([^']+)'") { return $Matches[1] }
        if ($arguments -match '-File\s+(?:"([^"]+)"|(\S+))') {
            if ($Matches[1]) { return $Matches[1] }
            return $Matches[2]
        }
    }
}

# The program a service runs, from its command line: "PROGRAM" "DATA".
function Get-ServiceProgram([string]$Name) {
    $service = Get-CimInstance Win32_Service -Filter "Name = '$Name'" -ErrorAction SilentlyContinue
    if ($service -and "$($service.PathName)" -match '^"([^"]+)"') { $Matches[1] }
}

# Through WMI, as Windows PowerShell can't hand sc.exe a value with quotes in it whole.
function Set-ServiceProgram([string]$Name, [string]$Exe) {
    $service = Get-CimInstance Win32_Service -Filter "Name = '$Name'"
    $result = Invoke-CimMethod -InputObject $service -MethodName Change -Arguments @{ PathName = ('"{0}" "{1}"' -f $Exe, $Data) }
    if ($result.ReturnValue -ne 0) { throw "the service's program was not set ($($result.ReturnValue))" }
}

# Whether the agent a service started listens on its port, within the time it has, by the clock,
# as each look takes time of its own. The host waits as long as all of this can take.
function Wait-ServiceAgent([string]$Name, [int]$Port) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while ($clock.Elapsed.TotalSeconds -lt $UpSeconds) {
        $service = Get-CimInstance Win32_Service -Filter "Name = '$Name'" -ErrorAction SilentlyContinue
        if ($service -and $service.ProcessId) {
            foreach ($listening in @(Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue)) {
                $owner = Get-CimInstance Win32_Process -Filter "ProcessId = $($listening.OwningProcess)" -ErrorAction SilentlyContinue
                if ($owner -and $owner.ParentProcessId -eq $service.ProcessId) { return $true }
            }
        }
        Start-Sleep -Seconds 1
    }
    $false
}

# The agent the task started, and anything still running its file.
function Stop-TaskAgent([string]$Agent) {
    Stop-ScheduledTask -TaskName $oldTask -ErrorAction SilentlyContinue
    Get-CimInstance Win32_Process -Filter "Name = 'powershell.exe' OR Name = 'guesthouse-guest.exe'" -ErrorAction SilentlyContinue |
        Where-Object { $_.CommandLine -and $_.CommandLine.Contains($Agent) -and
            ($_.Name -eq 'powershell.exe' -or $_.CommandLine -match '"?\s+agent(\s|$)') } |
        ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
}

function Remove-Trial {
    if (-not (Get-Service -Name $trialName -ErrorAction SilentlyContinue)) { return }
    Stop-Service -Name $trialName -Force -ErrorAction SilentlyContinue
    & sc.exe delete $trialName | Out-Null
}

# Has Windows write what the service runs to the disk now. Left to itself it writes the registry some
# time later than a file's removal, and a power cut in between left the service with a program that was
# gone, and the host with no agent to mend the guest through.
function Save-ServiceProgram {
    $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey("SYSTEM\CurrentControlSet\Services\$serviceName", $true)
    if (-not $key) { throw "the service $serviceName is not in the registry" }
    try {
        # Flush only writes out a key that this object has set something in.
        $key.SetValue('ImagePath', $key.GetValue('ImagePath', $null, 'DoNotExpandEnvironmentNames'), $key.GetValueKind('ImagePath'))
        $key.Flush()
    } finally { $key.Dispose() }
}

# The service's programs from before, and the old folder. A file still in use keeps it, and a later
# start takes it away.
function Remove-Before([string]$OldFolder) {
    Get-ChildItem -LiteralPath $folder -Filter 'guesthouse-agent*' -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -ne $Program } |
        ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue }
    if (Test-Path -LiteralPath $OldFolder) { Remove-Item -LiteralPath $OldFolder -Recurse -Force -ErrorAction SilentlyContinue }
}

# The request that started this answers first.
Start-Sleep -Seconds $AnswerSeconds
$task = Get-ScheduledTask -TaskName $oldTask -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $Program) { $Program = Get-ServiceProgram $serviceName }
if ($task) {
    # The service starts by hand until its agent has listened, and the task's agent runs at a boot
    # only while the service doesn't start with Windows, so wherever this is cut short, one runs.
    $handed = $false
    try {
        $taskAgent = Get-TaskAgent $task
        if (-not $taskAgent) { throw "the $oldTask task runs no agent this knows" }
        # PowerShell only waits for a program that has no console when it reads what that says.
        $how = if ($taskAgent -like '*.exe') { ' agent | Out-Null' }
        $guard = "-NoProfile -ExecutionPolicy Bypass -Command `"if ((Get-Service $serviceName -ea 0).StartType -eq 'Automatic') {{ exit }}; & '{0}'{1}`"" -f $taskAgent, $how
        Set-ScheduledTask -TaskName $oldTask -Action (New-ScheduledTaskAction -Execute 'powershell.exe' -Argument $guard) | Out-Null
        Stop-TaskAgent $taskAgent
        if ((Get-Service -Name $serviceName).Status -ne 'Stopped') { Stop-Service -Name $serviceName -Force }
        if ((Get-ServiceProgram $serviceName) -ne $Program) { Set-ServiceProgram $serviceName $Program }
        Set-Service -Name $serviceName -StartupType Manual
        Start-Service -Name $serviceName
        if (-not (Wait-ServiceAgent $serviceName $AgentPort)) { throw "the service's agent did not listen within $UpSeconds s" }
        Set-Service -Name $serviceName -StartupType Automatic
        $handed = $true
    } catch {
        $why = $_.Exception.Message
        try {
            Stop-Service -Name $serviceName -Force -ErrorAction SilentlyContinue
            Set-Service -Name $serviceName -StartupType Disabled -ErrorAction SilentlyContinue
            Start-ScheduledTask -TaskName $oldTask
        } catch { $why += "; the task did not start: $($_.Exception.Message)" }
        Write-Line "FAILED: $why; the task runs the agent"
    }
    # From here the service has the agent, and the task's guard keeps it from starting another.
    if ($handed) {
        Save-ServiceProgram
        Unregister-ScheduledTask -TaskName $oldTask -Confirm:$false -ErrorAction SilentlyContinue
        Remove-Before $Old
        Write-Line 'handed over'
    }
} elseif ($Program -and (Get-ServiceProgram $serviceName) -ne $Program) {
    # The service keeps its program, and starts with Windows, until the new one's agent has listened.
    # The program it had stays until the service's own agent has listened with the new one.
    $had = Get-ServiceProgram $serviceName
    $proven = $false
    try {
        Remove-Trial
        if ((Get-Service -Name $serviceName).Status -ne 'Stopped') { Stop-Service -Name $serviceName -Force }
        New-Service -Name $trialName -BinaryPathName ('"{0}" "{1}"' -f $Program, $Data) -DisplayName 'Guesthouse agent (trial)' `
            -StartupType Manual | Out-Null
        Start-Service -Name $trialName
        if (-not (Wait-ServiceAgent $trialName $AgentPort)) { throw "the new program's agent did not listen within $UpSeconds s" }
        Remove-Trial
        Set-ServiceProgram $serviceName $Program
        Start-Service -Name $serviceName
        if (-not (Wait-ServiceAgent $serviceName $AgentPort)) { throw "the service's agent did not listen with the new program within $UpSeconds s" }
        $proven = $true
    } catch {
        $why = $_.Exception.Message
        Remove-Trial
        try {
            if ($had -and (Get-ServiceProgram $serviceName) -ne $had) {
                Stop-Service -Name $serviceName -Force -ErrorAction SilentlyContinue
                Set-ServiceProgram $serviceName $had
            }
            Start-Service -Name $serviceName
        } catch { $why += "; the service did not start: $($_.Exception.Message)" }
    }
    if ($proven) {
        Save-ServiceProgram
        Remove-Before $Old
        Write-Line 'handed over'
    } else {
        Write-Line "FAILED: $why; the service runs the program it had"
    }
}
Unregister-ScheduledTask -TaskName $handoverTask -Confirm:$false -ErrorAction SilentlyContinue
