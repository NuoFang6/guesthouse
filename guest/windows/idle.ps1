# Sent by the host through the agent to read how busy this Windows is. It only reads. The one thing it
# does is have the helper in the user's session read that session's input, as only a program there can
# see it: Guesthouse's program does that where it is asked for idle-input.ps1 (guesthouse-guest.exe
# viewer idle-input), which is no file. A session's helper from before the program has nothing to run
# for it, and the input is then 'failed'.
# Everything it says is in lines of our own, as Windows' words change with its language, and the host
# takes the layout and no word of Windows' own:
#   sessions ok|failed, then s|ID|STATE|STATION for each session, by Windows' numbers and station names
#   power ok|failed, then p|LINE for each line of powercfg's text, each cut short
#   input SECONDS|nobody|failed
#   network BYTES|failed, the bytes a second that came and went on the network cards while the rest was read
# The agent runs this in the scope of its own loop, so no name here may be one of the agent's.
if (-not ('GpupvSessions' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class GpupvSessions {
    [StructLayout(LayoutKind.Sequential)]
    struct Info { public int Id; public IntPtr Station; public int State; }
    [DllImport("wtsapi32.dll", SetLastError = true)]
    static extern bool WTSEnumerateSessions(IntPtr server, int reserved, int version, out IntPtr info, out int count);
    [DllImport("wtsapi32.dll")]
    static extern void WTSFreeMemory(IntPtr memory);
    public static string List() {
        IntPtr info;
        int count;
        if (!WTSEnumerateSessions(IntPtr.Zero, 0, 1, out info, out count)) return null;
        StringBuilder lines = new StringBuilder();
        int size = Marshal.SizeOf(typeof(Info));
        for (int i = 0; i < count; i++) {
            Info one = (Info)Marshal.PtrToStructure(IntPtr.Add(info, i * size), typeof(Info));
            lines.AppendLine("s|" + one.Id + "|" + one.State + "|" + Marshal.PtrToStringUni(one.Station));
        }
        WTSFreeMemory(info);
        return lines.ToString();
    }
}
'@
}

$idleCharsKept = 150
$idleNetMilliseconds = 1000
# The cards' own counts. Loopback is Windows talking to itself, and is none of them.
function Get-IdleTraffic {
    $sum = [long]0
    foreach ($card in [Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces()) {
        if ($card.NetworkInterfaceType -eq 'Loopback' -or $card.OperationalStatus -ne 'Up') { continue }
        $counts = $card.GetIPv4Statistics()
        $sum += $counts.BytesReceived + $counts.BytesSent
    }
    $sum
}
$idleNetWatch = [Diagnostics.Stopwatch]::StartNew()
$idleNetBefore = try { Get-IdleTraffic } catch { $null }
$toolsDir = Join-Path $env:ProgramFiles 'Guesthouse'
$idleHelper = Join-Path $toolsDir 'idle-input.ps1'

try {
    $idleSessions = [GpupvSessions]::List()
    if ($idleSessions) { 'sessions ok'; $idleSessions.TrimEnd() } else { 'sessions failed' }
} catch { 'sessions failed' }

try {
    $idlePower = @(powercfg /requests 2>&1)
    if ($LASTEXITCODE -ne 0 -or $idlePower.Count -eq 0) { 'power failed' } else {
        'power ok'
        foreach ($idleLine in $idlePower) {
            $idleText = "$idleLine"
            'p|' + $idleText.Substring(0, [Math]::Min($idleCharsKept, $idleText.Length))
        }
    }
} catch { 'power failed' }

try {
    . (Join-Path $toolsDir 'session.ps1')
    $res = Invoke-SessionScript -File $idleHelper -Seconds 10
    $secs = ([string]$res.Output).Trim()
    if ($res.Nobody) {
        'input nobody'
    } elseif ($res.Ran -and $secs -match '^\d+$') {
        "input $secs"
    } else {
        'input failed'
    }
} catch { 'input failed' }

try {
    if ($null -eq $idleNetBefore) { 'network failed' } else {
        $idleNetLeft = $idleNetMilliseconds - $idleNetWatch.ElapsedMilliseconds
        if ($idleNetLeft -gt 0) { Start-Sleep -Milliseconds $idleNetLeft }
        $idleNetRate = ((Get-IdleTraffic) - $idleNetBefore) * 1000 / $idleNetWatch.ElapsedMilliseconds
        'network ' + [long][Math]::Max(0, $idleNetRate)
    }
} catch { 'network failed' }
