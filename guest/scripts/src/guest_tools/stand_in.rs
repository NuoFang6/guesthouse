//! The parts of Windows that guest-tools.ps1 and handover.ps1 change, as PowerShell functions that keep
//! them in memory: services, scheduled tasks, the registry, processes and signatures. Files are real, in
//! the test's own folder. What is worth telling is in `$did`. A program works unless its bytes say it is
//! broken, and is signed when they say so.

pub(super) const WINDOWS: &str = r##"$ErrorActionPreference = 'Stop'
$global:did = New-Object Collections.ArrayList
$global:registry = @{}
$global:services = @{}
$global:tasks = @{}
$global:processes = New-Object Collections.ArrayList
$global:nextId = 1000

function Add-Did([string]$What) { [void]$global:did.Add($What) }

function Add-FakeProcess([string]$Name, [string]$CommandLine, [int]$Parent, [switch]$Listens) {
    $global:nextId++
    [void]$global:processes.Add([pscustomobject]@{
            ProcessId = $global:nextId; Id = $global:nextId; Name = $Name; CommandLine = $CommandLine
            ParentProcessId = $Parent; Listens = [bool]$Listens; Path = ''
        })
    $global:nextId
}
function Remove-FakeProcess([int]$Id) {
    foreach ($child in @($global:processes | Where-Object ParentProcessId -eq $Id)) { Remove-FakeProcess $child.ProcessId }
    foreach ($process in @($global:processes | Where-Object ProcessId -eq $Id)) { $global:processes.Remove($process) }
}
function Test-Works([string]$Path) {
    (Microsoft.PowerShell.Management\Test-Path -LiteralPath $Path) -and [IO.File]::ReadAllText($Path) -notlike '*broken*'
}

function Test-Path {
    if ("$args" -match 'HKLM:(\S+)') { return $global:registry.ContainsKey("HKLM:$($Matches[1])") }
    Microsoft.PowerShell.Management\Test-Path @args
}
function New-Item {
    if ("$args" -match 'HKLM:(\S+)') { $global:registry["HKLM:$($Matches[1])"] = @{}; return }
    Microsoft.PowerShell.Management\New-Item @args
}
function Get-ItemProperty {
    [CmdletBinding()] param($LiteralPath, $Name)
    $key = $global:registry[$LiteralPath]
    if ($key -and (-not $Name -or $key.ContainsKey($Name))) { [pscustomobject]$key }
}
function New-ItemProperty {
    [CmdletBinding()] param($Path, $Name, $Value, $PropertyType, [switch]$Force)
    if (-not $global:registry.ContainsKey($Path)) { $global:registry[$Path] = @{} }
    $global:registry[$Path][$Name] = $Value
    Add-Did ('{0} {1}={2}' -f $(if ($Path -like '*\Run') { 'run' } else { 'entry' }), $Name, $Value)
}

function Get-Service {
    [CmdletBinding()] param($Name)
    if ($global:services.ContainsKey($Name)) { $global:services[$Name] }
}
function New-Service {
    [CmdletBinding()] param($Name, $BinaryPathName, $DisplayName, $Description, $StartupType)
    $global:services[$Name] = [pscustomobject]@{
        Name = $Name; PathName = $BinaryPathName; StartType = $StartupType; Status = 'Stopped'; ProcessId = 0
    }
    Add-Did "service $Name made, $StartupType"
    $global:services[$Name]
}
function Set-Service {
    [CmdletBinding()] param($Name, $StartupType)
    $global:services[$Name].StartType = $StartupType
}
function Start-Service {
    [CmdletBinding()] param($Name)
    $service = $global:services[$Name]
    if ($service.Status -eq 'Running') { return }
    if ($service.PathName -notmatch '^"([^"]+)"') { throw "the service $Name names no program" }
    $exe = $Matches[1]
    $service.ProcessId = Add-FakeProcess (Split-Path -Leaf $exe) $service.PathName 0
    $service.Status = 'Running'
    if (Test-Works $exe) {
        $agent = Join-Path (Split-Path -Parent $exe) 'guesthouse-guest.exe'
        [void](Add-FakeProcess 'guesthouse-guest.exe' ('"{0}" agent --restart-on-change' -f $agent) $service.ProcessId -Listens)
    }
}
function Stop-Service {
    [CmdletBinding()] param($Name, [switch]$Force)
    $service = $global:services[$Name]
    if (-not $service) { return }
    Remove-FakeProcess $service.ProcessId
    $service.ProcessId = 0
    $service.Status = 'Stopped'
}
function sc.exe {
    $global:LASTEXITCODE = 0
    if ($args[0] -eq 'delete') { $global:services.Remove($args[1]); Add-Did "service $($args[1]) deleted" }
}

function New-ScheduledTaskAction {
    [CmdletBinding()] param($Execute, $Argument)
    [pscustomobject]@{ Execute = $Execute; Arguments = $Argument }
}
function New-ScheduledTaskSettingsSet {
    [CmdletBinding()] param([switch]$AllowStartIfOnBatteries, [switch]$DontStopIfGoingOnBatteries, $ExecutionTimeLimit)
}
function Get-ScheduledTask {
    [CmdletBinding()] param($TaskName)
    if ($TaskName) { return $global:tasks[$TaskName] }
    @($global:tasks.Values)
}
function Register-ScheduledTask {
    [CmdletBinding()] param($TaskName, $Action, $User, $RunLevel, $Settings, [switch]$Force)
    $global:tasks[$TaskName] = [pscustomobject]@{ TaskName = $TaskName; TaskPath = '\'; State = 'Ready'; Actions = @($Action); ProcessId = 0 }
    $global:tasks[$TaskName]
}
function Set-ScheduledTask {
    [CmdletBinding()] param($TaskName, $TaskPath, $Action)
    $global:tasks[$TaskName].Actions = @($Action)
    $global:tasks[$TaskName]
}
function Unregister-ScheduledTask {
    [CmdletBinding(SupportsShouldProcess)] param($TaskName)
    $global:tasks.Remove($TaskName)
}
# Only the agent's task has a process here: the test runs the hand-over's itself.
function Start-ScheduledTask {
    [CmdletBinding()] param($TaskName)
    $task = $global:tasks[$TaskName]
    Add-Did "task $TaskName started"
    if ($TaskName -ne 'gpupv-agent') { return }
    $action = $task.Actions[0]
    $task.State = 'Running'
    $task.ProcessId = Add-FakeProcess (Split-Path -Leaf $action.Execute) ('"{0}" {1}' -f $action.Execute, $action.Arguments) 1 -Listens
}
function Stop-ScheduledTask {
    [CmdletBinding()] param($TaskName)
    $task = $global:tasks[$TaskName]
    if ($task) { Remove-FakeProcess $task.ProcessId; $task.State = 'Ready' }
}

function Get-CimInstance {
    [CmdletBinding()] param($ClassName, $Filter)
    if ($ClassName -eq 'Win32_Service') {
        if ($Filter -match "^Name = '([^']+)'$") { return $global:services[$Matches[1]] }
        throw "a filter the test doesn't know: $Filter"
    }
    if ($Filter -match '^ProcessId = (\d+)$') { $id = [int]$Matches[1]; return $global:processes | Where-Object ProcessId -eq $id }
    $wanted = @([regex]::Matches($Filter, "Name = '([^']+)'") | ForEach-Object { $_.Groups[1].Value })
    $global:processes | Where-Object { $_.Name -in $wanted }
}
function Invoke-CimMethod {
    [CmdletBinding()] param($InputObject, $MethodName, $Arguments)
    if ($MethodName -ne 'Change') { throw "a method the test doesn't know: $MethodName" }
    $InputObject.PathName = $Arguments.PathName
    [pscustomobject]@{ ReturnValue = 0 }
}
function Get-NetTCPConnection {
    [CmdletBinding()] param($LocalPort, $State)
    $global:processes | Where-Object Listens | ForEach-Object { [pscustomobject]@{ OwningProcess = $_.ProcessId } }
}
function Get-Process {
    [CmdletBinding()] param($Name, $Id)
    $global:processes | Where-Object { ($Name -and $_.Name -like "$Name.exe") -or ($Id -and $_.ProcessId -eq $Id) }
}
function Stop-Process {
    [CmdletBinding()] param($Id, [switch]$Force)
    Remove-FakeProcess $Id
}
function Get-AuthenticodeSignature {
    [CmdletBinding()] param($FilePath)
    [pscustomobject]@{ Status = $(if ([IO.File]::ReadAllText($FilePath) -like 'signed*') { 'Valid' } else { 'NotSigned' }) }
}

# What a step did and how it left the guest, one fact a line.
function Write-Guest([string]$Step, $Answer) {
    "== $Step"
    "answer: $Answer"
    foreach ($line in $global:did) { "did: $line" }
    $global:did.Clear()
    $folder = Join-Path $env:ProgramFiles 'Guesthouse'
    if (Microsoft.PowerShell.Management\Test-Path -LiteralPath $folder) {
        foreach ($name in @(Get-ChildItem -LiteralPath $folder -Name | Sort-Object)) { "file: $name" }
    }
    foreach ($name in @($global:services.Keys | Sort-Object)) {
        $service = $global:services[$name]
        [void]($service.PathName -match '^"([^"]+)"')
        "service: $name $(Split-Path -Leaf $Matches[1]) $($service.StartType) $($service.Status)"
    }
    foreach ($name in @($global:tasks.Keys | Sort-Object)) {
        foreach ($action in $global:tasks[$name].Actions) { "task: $name $($action.Execute) $($action.Arguments)" }
    }
    foreach ($process in $global:processes) { "runs: $($process.CommandLine)" }
}

# A start's request, as the host sends it, with $files and $version.
function Invoke-Start($files, [string]$version) {
    Write-Guest 'start' ((& { . $guestTools }) -join '|')
}
# The services' keys as .NET gives them, for a script that has Windows write one to the disk: with what
# the service runs, and the services' programs that are there at that moment.
$global:localMachine = [pscustomobject]@{} | Add-Member -PassThru ScriptMethod OpenSubKey {
    param($Path, $Writable)
    $service = $global:services[(Split-Path -Leaf $Path)]
    if (-not $service) { return }
    $key = [pscustomobject]@{ Service = $service }
    $key | Add-Member ScriptMethod GetValue { $this.Service.PathName }
    $key | Add-Member ScriptMethod GetValueKind { 'ExpandString' }
    $key | Add-Member ScriptMethod SetValue { param($Name, $Value) $this.Service.PathName = $Value }
    $key | Add-Member ScriptMethod Flush {
        $programs = @(Get-ChildItem -LiteralPath (Join-Path $env:ProgramFiles 'Guesthouse') -Filter 'guesthouse-agent-*.exe' -Name)
        [void]($this.Service.PathName -match '^"([^"]+)"')
        Add-Did "$(Split-Path -Leaf $Matches[1]) on the disk beside $($programs -join ' ')"
    }
    $key | Add-Member ScriptMethod Dispose { }
    $key
}
# The task guest-tools.ps1 made for the hand-over, run by its own arguments, with waits a test can take.
# No function can stand in for .NET's registry, so the script is given one in its place.
function Invoke-Handover {
    $arguments = $global:tasks['guesthouse-handover'].Actions[0].Arguments
    if ($arguments -notmatch '-File "([^"]+)" -Data "([^"]+)" -Old "([^"]+)" -Program "([^"]+)"$') { throw "the hand-over's task runs $arguments" }
    if ((Split-Path -Leaf $Matches[1]) -ne 'handover.ps1') { throw "the hand-over's task runs $($Matches[1])" }
    $text = [IO.File]::ReadAllText($handover).Replace('[Microsoft.Win32.Registry]::LocalMachine', '$global:localMachine')
    & ([scriptblock]::Create($text)) -Data $Matches[2] -Old $Matches[3] -Program $Matches[4] -AnswerSeconds 0 -UpSeconds 1
    Write-Guest 'hand-over' (Get-Content -LiteralPath (Join-Path $Matches[2] 'handover.log') -Tail 1)
}
"##;
