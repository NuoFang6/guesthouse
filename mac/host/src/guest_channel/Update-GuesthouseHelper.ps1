# Usage: powershell.exe -File lean.ps1 -Data lean.json -Status lean-status.log (SYSTEM)
param([string]$Data, [string]$Status)
$ErrorActionPreference = 'Stop'
# Both version-1 agents return Get-Content -Raw through ConvertTo-Json. Windows
# PowerShell can serialize the provider metadata as well as the text. Leave
# their reply file absent so they return the literal empty string instead.
# Keep the diagnostic beside it. Direct callers still get their chosen file.
if ($Status -eq 'C:\ProgramData\Guesthouse\Lean\lean-status.log') { $Status += '.update' }
function Say([string]$text) { Set-Content -LiteralPath $Status -Value "guesthouse: helper $text" -Encoding UTF8 }

# Never reuse a user-created file, even inside a directory that now has the right ACL.
function Write-New([string]$path, [string]$text) {
    $stream = [IO.File]::Open($path, 'CreateNew', 'Write', 'None')
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes(([string][char]0xfeff + $text))
        $stream.Write($bytes, 0, $bytes.Length)
    } finally { $stream.Dispose() }
}

function Assert-Private([string]$path) {
    $acl = Get-Acl -LiteralPath $path
    $sid = [Security.Principal.SecurityIdentifier]
    $trusted = @('S-1-5-18', 'S-1-5-32-544')
    $rules = $acl.GetAccessRules($true, $true, $sid)
    if (((Get-Item -LiteralPath $path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        $acl.GetOwner($sid).Value -notin $trusted -or $rules.Count -ne 2) { throw "unsafe $path" }
    if ($rules[0].IdentityReference.Value -eq $rules[1].IdentityReference.Value) { throw "missing principal on $path" }
    foreach ($rule in $rules) {
        if ($rule.IdentityReference.Value -notin $trusted -or $rule.AccessControlType -ne 'Allow' -or
            $rule.FileSystemRights -ne 'FullControl') { throw "unsafe ACL on $path" }
    }
}

try {
    $dst = 'C:\ProgramData\Guesthouse\guesthouse-agent.ps1'
    if ([IO.File]::ReadAllText($dst) -match '(?m)^\$helperVersion = \d+') { Say 'refused'; exit 1 }
    $text = [IO.File]::ReadAllText($Data).TrimEnd([char[]]"`r`n") + "`n"
    $tokens = $null; $errors = $null
    [void][Management.Automation.Language.Parser]::ParseInput($text, [ref]$tokens, [ref]$errors)
    if ($errors.Count -gt 0 -or $text -notmatch '(?m)^\$helperVersion = @VERSION@\s*$') { Say 'refused'; exit 1 }
    # Use the same Task Scheduler interface as the restart worker. Loading the
    # ScheduledTasks CIM module here holds up the old helper's only port.
    $scheduler = New-Object -ComObject Schedule.Service
    $scheduler.Connect()
    $folder = $scheduler.GetFolder('\')
    if (!$folder.GetTask('GuesthouseAgent')) { throw 'missing helper task' }
    foreach ($task in $folder.GetTasks(1)) { # include hidden tasks
        if ($task.Name -eq 'GuesthouseAgentRestart') { throw 'update in progress' }
    }
    foreach ($path in @('C:\ProgramData\Guesthouse', $dst)) {
        if ((Get-Item -LiteralPath $path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "unsafe $path" }
    }
    $dir = 'C:\Program Files\GuesthouseAgentUpdate'
    $acl = New-Object Security.AccessControl.DirectorySecurity
    $acl.SetSecurityDescriptorSddlForm('D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)')
    [void][IO.Directory]::CreateDirectory($dir, $acl)
    Assert-Private $dir
    if (Test-Path "$dir\pending") { throw 'unresolved previous update' }
    $new = Join-Path $dir 'guesthouse-agent.ps1.new'
    $restart = Join-Path $dir 'restart.ps1'
    foreach ($file in @($new, $restart, "$dir\confirmed", "$dir\cancelled")) {
        [IO.File]::Delete($file)
    }
    Write-New $new $text
    Assert-Private $new
    if ((Get-FileHash -LiteralPath $new -Algorithm SHA256).Hash -ne '@SHA256@') { throw 'helper hash mismatch' }

    # Only this independent task stops the agent or changes its file. An interrupted attempt
    # with a pending marker goes straight to recovery at the next boot.
    $worker = @'
$ErrorActionPreference = 'Stop'
$dir = $PSScriptRoot
$dst = 'C:\ProgramData\Guesthouse\guesthouse-agent.ps1'
$new = "$dir\guesthouse-agent.ps1.new"
$old = "$dir\guesthouse-agent.ps1.old"
$pending = "$dir\pending"
$confirmed = "$dir\confirmed"
$cancelled = "$dir\cancelled"
# Reuse one Scheduler connection while waiting for the task to stop or
# start. Importing the ScheduledTasks CIM module in this second PowerShell
# process delays both the swap and recovery on small guests.
$scheduler = New-Object -ComObject Schedule.Service
$scheduler.Connect()
$folder = $scheduler.GetFolder('\')
$agentTask = $folder.GetTask('GuesthouseAgent')
function State {
    switch ([int]$agentTask.State) {
        3 { 'Ready' }
        4 { 'Running' }
        default { 'Other' }
    }
}
function Stopped {
    # IgnoreNew is the default policy. Do not lose the start to a retiring
    # instance even when the registered task already reports Ready.
    ((State) -eq 'Ready') -and ($agentTask.GetInstances(0).Count -eq 0)
}
function Stop-Helper {
    if (Stopped) { return }
    $agentTask.Stop(0)
    for ($i = 0; $i -lt 50; $i++) {
        Start-Sleep -Milliseconds 200
        if (Stopped) { return }
    }
    throw 'helper did not stop'
}
function Start-Helper {
    # Never launch a failing candidate repeatedly. Running only proves the
    # scheduler launched PowerShell, so watch for an early exit below.
    $null = $agentTask.Run($null)
    for ($i = 0; $i -lt 10; $i++) {
        Start-Sleep -Milliseconds 200
        if ((State) -eq 'Running') { return }
    }
    throw 'helper did not start'
}
try {
    if (!(Test-Path $pending) -and !(Test-Path $cancelled) -and !(Test-Path $confirmed)) {
        # Allow the scheduling process to finish writing its reply. Usually
        # it has already exited by the time this PowerShell starts.
        $caller = Get-Process -Id @CALLER@ -ErrorAction SilentlyContinue
        if ($caller) { [void]$caller.WaitForExit(2000) }
        if ((Get-FileHash -LiteralPath $new -Algorithm SHA256).Hash -ne '@SHA256@') { throw 'helper changed' }
        [IO.File]::Copy($dst, $old, $true)
        [IO.File]::WriteAllText($pending, '@VERSION@')
        Stop-Helper
        [IO.File]::Replace($new, $dst, "$dir\previous")
        Start-Helper
        $watch = [Diagnostics.Stopwatch]::StartNew()
        # Count from the candidate's start so a slow scheduler never takes
        # time away from the Mac's confirmation window. Recover early on exit.
        while ($watch.Elapsed.TotalSeconds -lt 60) {
            if ([IO.File]::Exists($confirmed)) { break }
            if (Stopped) { break }
            Start-Sleep -Milliseconds 250
        }
    }
} finally {
    # Compete with confirm_helper for the same rename. Only one can win.
    if (Test-Path $pending) {
        try { [IO.File]::Move($pending, $cancelled) }
        catch { if (!(Test-Path $confirmed)) { throw } }
    }
    if (Test-Path $cancelled) {
        try {
            [IO.File]::Copy($old, $new, $true)
            [IO.File]::Replace($new, $dst, "$dir\failed")
            Stop-Helper
        } finally { Start-Helper }
    }
    [IO.File]::Delete($new)
    [IO.File]::Delete("$dir\previous")
    [IO.File]::Delete("$dir\failed")
    $folder.DeleteTask('GuesthouseAgentRestart', 0)
}
'@
    Write-New $restart ($worker.Replace('@CALLER@', [string]$PID))
    Assert-Private $restart
    $definition = $scheduler.NewTask(0)
    $definition.Settings.DisallowStartIfOnBatteries = $false
    $definition.Settings.StopIfGoingOnBatteries = $false
    $definition.Principal.RunLevel = 1 # TASK_RUNLEVEL_HIGHEST
    $null = $definition.Triggers.Create(8) # TASK_TRIGGER_BOOT for recovery
    $action = $definition.Actions.Create(0) # TASK_ACTION_EXEC
    $action.Path = 'powershell.exe'
    $action.Arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$restart`""
    # TASK_CREATE only. Never replace a recovery task registered in the meantime.
    $restartTask = $folder.RegisterTaskDefinition('GuesthouseAgentRestart', $definition, 2, 'SYSTEM', $null, 5)
    $null = $restartTask.Run($null)
    Say 'scheduled'
} catch {
    Say ('failed ' + $_.Exception.Message)
    exit 1
}
