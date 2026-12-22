# What the host's scripts use of the users' desktops. The agent runs them as SYSTEM, in a session with
# no desktop, so Guesthouse's program asks the agent's service for them, which has the helper in the
# right user's session do it as that user (guesthouse-guest.exe in-session, app/src/in_session.rs).
# Hosts since 0.18.0 dot-source this file and call what is in it, so these names, what they take and
# what they give back stay as they are.

$SessionProgram = Join-Path (Join-Path $env:ProgramFiles 'Guesthouse') 'guesthouse-guest.exe'
$HelperKeys = Join-Path (Join-Path $env:ProgramData 'Guesthouse') 'keys'

# What the program answers to these words, with $Text on its input, both in UTF-8 whatever the guest's
# language. It has no window, so PowerShell wouldn't wait for it by itself. It keeps its own time. Why
# it couldn't be asked is thrown.
function Invoke-InSession([string]$Words, [string]$Text = '') {
    if (-not (Test-Path -LiteralPath $SessionProgram)) { throw 'guesthouse-guest.exe is missing, which the next start of the VM puts back' }
    $start = New-Object Diagnostics.ProcessStartInfo $SessionProgram, "in-session $Words"
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardInput = $true
    $start.RedirectStandardOutput = $true
    $start.StandardOutputEncoding = New-Object Text.UTF8Encoding $false
    $process = [Diagnostics.Process]::Start($start)
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes($Text)
        # A program that takes no input may have ended already.
        try {
            $process.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
            $process.StandardInput.Close()
        } catch [IO.IOException] { $null = $_ }
        $said = $process.StandardOutput.ReadToEnd()
        $process.WaitForExit()
        if ($process.ExitCode -ne 0) { throw "guesthouse-guest.exe doesn't know this ($($process.ExitCode)): update Guesthouse Tools" }
        $said
    } finally { $process.Dispose() }
}

# How work in a session went: when it Ran, the Session, the User it ran as, its exit Code and its
# Output; when it didn't, the Trouble, and whether that was Nobody signed in.
function Invoke-SessionWork([string]$Words, [string]$Text) {
    try { $head, $second, $rest = (Invoke-InSession $Words $Text) -split "`n", 3 }
    catch { $head = 'not'; $second = $_.Exception.Message }
    if ($head -match '^ran (\d+) (-?\d+)$') {
        return [pscustomobject]@{
            Ran = $true; Nobody = $false; Trouble = ''
            Session = [int]$Matches[1]; Code = [int]$Matches[2]; User = $second; Output = $rest
        }
    }
    [pscustomobject]@{ Ran = $false; Nobody = $head -eq 'nobody'; Trouble = $second }
}

# Runs a script, or a line of PowerShell, on the user's desktop as that user, for up to $Seconds.
function Invoke-SessionScript([string]$File, [int]$Seconds = 30) { Invoke-SessionWork "script $Seconds" $File }
function Invoke-SessionCommand([string]$Command, [int]$Seconds = 30) { Invoke-SessionWork "command $Seconds" $Command }

# The account they run as, or nothing with nobody signed in.
function Get-SessionUser {
    $user = try { Invoke-InSession 'user' } catch { $null }
    if ($user) { $user }
}

# Asks something of every session's helper: 'quit', as for a new program.
function Send-SessionRequest([string]$Request) { try { Invoke-InSession $Request } catch { $null = $_ } }

# When a stop and the start after it have to be done, on Windows' own counter, which no change of the
# guest's clock moves: 5 seconds before the host stops waiting, for the way there and back and for
# PowerShell's start.
function New-HelperDeadline([int]$Seconds) {
    $most = if ($Seconds -gt 0) { $Seconds } else { 30 }
    [Diagnostics.Stopwatch]::GetTimestamp() + ($most - 5) * [Diagnostics.Stopwatch]::Frequency
}
function Get-HelperLeft([long]$Deadline) {
    $left = ($Deadline - [Diagnostics.Stopwatch]::GetTimestamp()) * 1000 / [Diagnostics.Stopwatch]::Frequency
    [int][Math]::Max(0, [Math]::Floor($left))
}

# Ends a viewer's helper in whichever session it runs, after $GraceMilliseconds to end by itself.
function Stop-ViewerHelper([string]$Name, [int]$GraceMilliseconds = 0, $Deadline = (New-HelperDeadline 0)) {
    try { [void](Invoke-InSession "stop $Name $GraceMilliseconds $(Get-HelperLeft $Deadline)") } catch { $null = $_ }
}

# Starts one on the user's desktop with a new key. Says 'started' once it listens on its port, with the
# key after it for -Tell, or why it isn't there. -Sta was for the helpers that were scripts.
function Start-ViewerHelper {
    [Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSReviewUnusedParameter', 'Sta')]
    param([string]$Name, [int]$Port, $Deadline = (New-HelperDeadline 0), [switch]$Sta, [switch]$Tell)
    try { Invoke-InSession ("start $Name $Port $(Get-HelperLeft $Deadline)" + $(if ($Tell) { ' tell' })) }
    catch { "not started: $($_.Exception.Message)" }
}

# The key of its last start, for the agent's own questions to it, or nothing.
function Get-ViewerHelperKey([string]$Name) {
    $key = Get-Content -LiteralPath (Join-Path $HelperKeys "$Name.key") -TotalCount 1 -ErrorAction SilentlyContinue
    if ($key) { $key.Trim() }
}
