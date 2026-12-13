// SPDX-License-Identifier: GPL-2.0-or-later
//! Guest-side virtio-serial agent scripts installed into Windows and Linux guests.

/// PowerShell agent script running inside Windows guests on `\\.\Global\com.ruxn.guesthouse.agent`.
pub const WIN_AGENT_FILE: &str = "guesthouse-agent.ps1";
/// Installer helper that registers `GuesthouseAgent` scheduled task during first logon.
pub const WIN_INSTALL_FILE: &str = "guesthouse-agent-install.ps1";

/// Python agent daemon running inside Linux guests on `/dev/virtio-ports/com.ruxn.guesthouse.agent`.
pub const LINUX_AGENT_FILE: &str = "guesthouse-guest-agent.py";
/// Systemd unit file installed inside Ubuntu, Debian, and Fedora guests.
pub const LINUX_SERVICE_FILE: &str = "guesthouse-guest-agent.service";

pub const WIN_INSTALL_SCRIPT: &str = r#"# Guesthouse: installs and starts the virtio-serial guest agent task on Windows.
param([string]$Drive)
$ErrorActionPreference = 'Stop'
$dir = 'C:\ProgramData\Guesthouse'
New-Item -ItemType Directory -Force -Path $dir | Out-Null
$src = Join-Path $PSScriptRoot 'guesthouse-agent.ps1'
$dst = Join-Path $dir 'guesthouse-agent.ps1'
Copy-Item -Force $src $dst

$action = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File `"$dst`""
$trigger = New-ScheduledTaskTrigger -AtStartup
$principal = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -RestartCount 99 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit (New-TimeSpan -Days 3650)
Register-ScheduledTask -TaskName 'GuesthouseAgent' -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Force | Out-Null
Start-ScheduledTask -TaskName 'GuesthouseAgent' -ErrorAction SilentlyContinue
'guesthouse: agent installed ok'
"#;

pub const WIN_AGENT_SCRIPT: &str = concat!(
    r#"# Guesthouse: lightweight virtio-serial guest agent (no listening network ports).
param([switch]$GpuBusy)
$ErrorActionPreference = 'Continue'
$portName = '\\.\Global\com.ruxn.guesthouse.agent'
$dropRoot = 'C:\ProgramData\Guesthouse\DropStaging'
$drops = @{}

$code = @'
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using Microsoft.Win32.SafeHandles;

public static class GhVioPort {
    const uint GENERIC_READ = 0x80000000;
    const uint GENERIC_WRITE = 0x40000000;
    const uint OPEN_EXISTING = 3;
    const uint FILE_FLAG_OVERLAPPED = 0x40000000;
    const int ERROR_CANT_WAIT = 554;
    const int ERROR_OPERATION_ABORTED = 995;
    const int ERROR_NO_SYSTEM_RESOURCES = 1450;

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern SafeFileHandle CreateFileW(string name, uint access, uint share, IntPtr sa, uint disp, uint flags, IntPtr tmpl);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool CancelIoEx(SafeFileHandle handle, IntPtr overlapped);

    static int Win32Error(IOException e) { return e.HResult & 0xFFFF; }

    public static FileStream Open(string path) {
        var h = CreateFileW(path, GENERIC_READ | GENERIC_WRITE, 0, IntPtr.Zero, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, IntPtr.Zero);
        if (h.IsInvalid) throw new IOException("virtio-serial open failed: " + Marshal.GetLastWin32Error());
        return new FileStream(h, FileAccess.ReadWrite, 1, true);
    }

    public static string ReadLine(FileStream port, List<byte> pending, int probeMs) {
        var buf = new byte[65536];
        while (true) {
            int nl = pending.IndexOf((byte)'\n');
            if (nl >= 0) {
                var lineBytes = pending.GetRange(0, nl).ToArray();
                pending.RemoveRange(0, nl + 1);
                return Encoding.UTF8.GetString(lineBytes).TrimEnd('\r');
            }
            if (pending.Count > 1048576) throw new IOException("guest agent request line too long");
            IAsyncResult ar;
            try {
                ar = port.BeginRead(buf, 0, buf.Length, null, null);
            } catch (IOException e) {
                int code = Win32Error(e);
                if (code == ERROR_NO_SYSTEM_RESOURCES || code == ERROR_CANT_WAIT) { Thread.Sleep(150); continue; }
                throw;
            }
            bool done = ar.AsyncWaitHandle.WaitOne(probeMs);
            if (!done) CancelIoEx(port.SafeFileHandle, IntPtr.Zero);
            int n = 0;
            try {
                n = port.EndRead(ar);
            } catch (OperationCanceledException) {
                n = 0;
            } catch (IOException e) {
                int code = Win32Error(e);
                if (code == ERROR_OPERATION_ABORTED) n = 0;
                else if (code == ERROR_NO_SYSTEM_RESOURCES || code == ERROR_CANT_WAIT) { Thread.Sleep(150); continue; }
                else throw;
            }
            if (n == 0) {
                if (done) throw new IOException("virtio-serial port closed");
                continue;
            }
            for (int i = 0; i < n; i++) pending.Add(buf[i]);
        }
    }

    public static void WriteLine(FileStream port, string text) {
        var bytes = Encoding.UTF8.GetBytes(text + "\n");
        var sw = Stopwatch.StartNew();
        int at = 0;
        while (at < bytes.Length) {
            int chunk = Math.Min(32768, bytes.Length - at);
            try {
                port.Write(bytes, at, chunk);
                at += chunk;
            } catch (IOException e) {
                if (Win32Error(e) != ERROR_CANT_WAIT || sw.ElapsedMilliseconds >= 5000) throw;
                Thread.Sleep(50);
            }
        }
        port.Flush();
    }

    [StructLayout(LayoutKind.Sequential)]
    struct LASTINPUTINFO { public uint cbSize; public uint dwTime; }
    [DllImport("user32.dll")]
    static extern bool GetLastInputInfo(ref LASTINPUTINFO info);

    public static long IdleSeconds() {
        var info = new LASTINPUTINFO { cbSize = (uint)Marshal.SizeOf(typeof(LASTINPUTINFO)) };
        if (!GetLastInputInfo(ref info)) return -1;
        uint now = (uint)Environment.TickCount;
        return (now - info.dwTime) / 1000;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct WTS_SESSION_INFO { public uint SessionId; public string pWinStationName; public int State; }
    [DllImport("wtsapi32.dll", SetLastError = true)]
    static extern bool WTSEnumerateSessionsW(IntPtr server, uint reserved, uint version, out IntPtr ppSessionInfo, out uint count);
    [DllImport("wtsapi32.dll")]
    static extern void WTSFreeMemory(IntPtr memory);

    public static string Sessions() {
        IntPtr ptr; uint count;
        if (!WTSEnumerateSessionsW(IntPtr.Zero, 0, 1, out ptr, out count)) return "";
        try {
            var sb = new StringBuilder();
            int sz = Marshal.SizeOf(typeof(WTS_SESSION_INFO));
            for (uint i = 0; i < count; i++) {
                var row = (WTS_SESSION_INFO)Marshal.PtrToStructure(IntPtr.Add(ptr, (int)(i * sz)), typeof(WTS_SESSION_INFO));
                sb.AppendLine(row.SessionId + "|" + row.State + "|" + (row.pWinStationName ?? ""));
            }
            return sb.ToString();
        } finally { WTSFreeMemory(ptr); }
    }
}

'@
$logPath = 'C:\ProgramData\Guesthouse\agent.log'
function Write-AgentLog([string]$msg) {
    try {
        if ((Test-Path $logPath) -and ((Get-Item $logPath).Length -gt 262144)) {
            $tail = (Get-Content -Raw -ErrorAction SilentlyContinue $logPath)
            if ($tail -and $tail.Length -gt 65536) {
                Set-Content -Path $logPath -Value $tail.Substring($tail.Length - 65536) -Encoding UTF8
            }
        }
        $ts = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss')
        Add-Content -Path $logPath -Value "[$ts] $msg" -Encoding UTF8
    } catch {}
}

function Get-RuxnDriverVersion {
    try {
        $vc = Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue | Where-Object {
            $_.PNPDeviceID -like 'PCI\VEN_1AF4&DEV_10F1*'
        } | Select-Object -First 1
        if ($vc -and $vc.DriverVersion) { return [string]$vc.DriverVersion }
        $device = Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue | Where-Object {
            $_.InstanceId -like 'PCI\VEN_1AF4&DEV_10F1*'
        } | Select-Object -First 1
        if ($device) {
            $version = Get-PnpDeviceProperty -InstanceId $device.InstanceId -KeyName 'DEVPKEY_Device_DriverVersion' -ErrorAction SilentlyContinue
            if ($version.Data) { return [string]$version.Data }
        }
    } catch {}
    return ''
}

try { Add-Type -TypeDefinition $code -Language CSharp } catch { Write-AgentLog ("Add-Type: " + $_.Exception.Message) }

function Active-DesktopDir {
    try {
        $owner = (Get-CimInstance Win32_Process -Filter "Name='explorer.exe'" | Select-Object -First 1).GetOwner()
        if ($owner.User) {
            $prof = Get-CimInstance Win32_UserProfile | Where-Object { $_.LocalPath -like "*\$($owner.User)" } | Select-Object -First 1
            if ($prof -and (Test-Path (Join-Path $prof.LocalPath 'Desktop'))) {
                return (Join-Path $prof.LocalPath 'Desktop')
            }
        }
    } catch {}
    return [Environment]::GetFolderPath('Desktop')
}

# Load the same reader that can be run interactively, without entering its CLI loop.
. {
"#,
    include_str!("Get-GuesthouseGpu.ps1"),
    r#"} -Library
function Handle-Request($req) {
    $op = [string]$req.op
    switch ($op) {
        'hello' {
            $drv = Get-RuxnDriverVersion
            $r = @{ ok = $true; guest = 'windows'; version = 1 }
            if ($drv) { $r['driver_version'] = $drv }
            return $r
        }
        'resources' {
            $sample = @{ ok = $true }
            $cpu = Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'" -ErrorAction SilentlyContinue
            if ($null -ne $cpu.PercentProcessorTime) { $sample.cpu_percent = [double]$cpu.PercentProcessorTime }
            $os = Get-CimInstance Win32_OperatingSystem -ErrorAction SilentlyContinue
            if ($null -ne $os.FreePhysicalMemory -and $os.TotalVisibleMemorySize -gt 0) {
                $sample.memory_total_bytes = [uint64]$os.TotalVisibleMemorySize * 1024
                $sample.memory_used_bytes = $sample.memory_total_bytes - [uint64]$os.FreePhysicalMemory * 1024
            }
            $gpu = Get-GuestGpuPercent
            if ($null -ne $gpu) { $sample.gpu_percent = $gpu; $sample.gpu_source = $script:gpuSource }
            return $sample
        }
        'logs' {
            $out = @()
            foreach ($p in @('C:\Windows\Temp\guesthouse-driver.log', 'C:\ProgramData\Guesthouse\agent.log')) {
                if (Test-Path $p) {
                    $txt = (Get-Content -Raw -ErrorAction SilentlyContinue $p)
                    if ($txt) {
                        if ($txt.Length -gt 65536) { $txt = $txt.Substring($txt.Length - 65536) }
                        $out += @{ name = (Split-Path $p -Leaf); text = $txt }
                    }
                }
            }
            return @{ ok = $true; logs = $out }
        }
        'report' {
            # A problem report: the host sends guest/windows/report.ps1, the one every host has its
            # guest run, and takes its parts apart itself, so a newer host's script runs here as it is.
            $text = ''
            if ($req.script) {
                $text = & ([scriptblock]::Create([string]$req.script)) 2>$null | Out-String -Width 4096
            }
            # Within what the host reads of one answer, once JSON has escaped it.
            if ($text.Length -gt 300000) { $text = $text.Substring(0, 300000) }
            return @{ ok = $true; text = $text }
        }
        'idle' {
            $secs = [GhVioPort]::IdleSeconds()
            $power = try { (powercfg /requests | Out-String) } catch { '' }
            $sessions = try { [GhVioPort]::Sessions() } catch { '' }
            return @{ ok = $true; input_seconds = $secs; power = $power; sessions = $sessions }
        }
        'drop_begin' {
            $id = [string]$req.id
            $name = Split-Path ([string]$req.name) -Leaf
            if (-not $id -or -not $name) { return @{ ok = $false; error = 'Missing file name.' } }
            $temp = Join-Path $dropRoot ($id + '.part')
            $fs = [System.IO.File]::Create($temp)
            $drops[$id] = @{ fs = $fs; temp = $temp; name = $name }
            return @{ ok = $true }
        }
        'drop_chunk' {
            $d = $drops[[string]$req.id]
            if (-not $d) { return @{ ok = $false; error = 'Unknown transfer.' } }
            $bytes = [Convert]::FromBase64String([string]$req.data)
            $d.fs.Write($bytes, 0, $bytes.Length)
            return @{ ok = $true }
        }
        'drop_end' {
            $id = [string]$req.id
            $d = $drops[$id]
            if (-not $d) { return @{ ok = $false; error = 'Unknown transfer.' } }
            $d.fs.Close()
            $drops.Remove($id)
            $destDir = Active-DesktopDir
            if (-not $destDir) { $destDir = 'C:\Users\Public\Desktop' }
            New-Item -ItemType Directory -Force -Path $destDir | Out-Null
            Move-Item -Force $d.temp (Join-Path $destDir $d.name)
            return @{ ok = $true; path = (Join-Path $destDir $d.name) }
        }
        'set_remote_access' {
            if ($null -ne $req.PSObject.Properties['remote_desktop']) {
                $on = [bool]$req.remote_desktop
                Set-ItemProperty -Path 'HKLM:\System\CurrentControlSet\Control\Terminal Server' -Name 'fDenyTSConnections' -Value ($(if ($on) { 0 } else { 1 }))
                if ($on) { Enable-NetFirewallRule -DisplayGroup 'Remote Desktop' -ErrorAction SilentlyContinue }
                else { Disable-NetFirewallRule -DisplayGroup 'Remote Desktop' -ErrorAction SilentlyContinue }
            }
            if ($null -ne $req.PSObject.Properties['ssh']) {
                $on = [bool]$req.ssh
                $svc = Get-Service sshd -ErrorAction SilentlyContinue
                if ($svc) {
                    Set-Service -Name sshd -StartupType ($(if ($on) { 'Automatic' } else { 'Disabled' }))
                    if ($on) { Start-Service sshd } else { Stop-Service sshd -Force -ErrorAction SilentlyContinue }
                } elseif ($on) {
                    return @{ ok = $false; error = 'OpenSSH Server is not installed in Windows.' }
                }
            }
            return @{ ok = $true }
        }
        'set_account' {
            $act = [string]$req.action
            $user = [string]$req.account
            $pw = ConvertTo-SecureString ([string]$req.password) -AsPlainText -Force
            if ($act -eq 'create') {
                New-LocalUser -Name $user -Password $pw -PasswordNeverExpires | Out-Null
                Add-LocalGroupMember -Group 'Administrators' -Member $user -ErrorAction SilentlyContinue
            } else {
                Set-LocalUser -Name $user -Password $pw
            }
            return @{ ok = $true }
        }
        'apply_lean' {
            $script = [string]$req.script
            $data = [string]$req.data
            $dir = 'C:\ProgramData\Guesthouse\Lean'
            New-Item -ItemType Directory -Force -Path $dir | Out-Null
            $dataFile = Join-Path $dir 'lean.json'
            $statusFile = Join-Path $dir 'lean-status.log'
            Remove-Item -LiteralPath $statusFile -ErrorAction SilentlyContinue
            Set-Content -Path $dataFile -Value $data -Encoding UTF8
            $ps = Join-Path $dir 'lean.ps1'
            Set-Content -Path $ps -Value $script -Encoding UTF8
            & powershell -NoProfile -ExecutionPolicy Bypass -File $ps -Data $dataFile -Status $statusFile | Out-Null
            $out = if (Test-Path $statusFile) { Get-Content -Raw -ErrorAction SilentlyContinue $statusFile } else { '' }
            return @{ ok = $true; output = $out }
        }
        'set_scan_exclusions' {
            $folders = @($req.folders)
            $current = @((Get-MpPreference -ErrorAction SilentlyContinue).ExclusionPath)
            foreach ($old in $current) { if ($old) { Remove-MpPreference -ExclusionPath $old -ErrorAction SilentlyContinue } }
            foreach ($f in $folders) { if ($f) { Add-MpPreference -ExclusionPath ([string]$f) -ErrorAction Stop } }
            return @{ ok = $true }
        }
        'list_scan_exclusions' {
            $current = @((Get-MpPreference -ErrorAction SilentlyContinue).ExclusionPath | Where-Object { $_ })
            return @{ ok = $true; folders = $current }
        }
        default { return @{ ok = $false; error = "Unknown operation: $op" } }
    }
}

if ($GpuBusy) {
    try {
        $percent = Get-GuestGpuPercent
        if ($null -eq $percent) { 'Unavailable'; exit 1 }
        '{0:F2}%' -f $percent
    } finally { if ('GhKosmGpu' -as [type]) { [GhKosmGpu]::Close() } }
    exit 0
}

New-Item -ItemType Directory -Force -Path $dropRoot | Out-Null
Write-AgentLog 'agent starting'
while ($true) {
    $stream = $null
    try {
        $stream = [GhVioPort]::Open($portName)
        $pending = New-Object 'System.Collections.Generic.List[byte]'
        Write-AgentLog 'port opened'
        while ($true) {
            $line = [GhVioPort]::ReadLine($stream, $pending, 500)
            if (-not $line.Trim()) { continue }
            $resp = try {
                $obj = ConvertFrom-Json $line
                Handle-Request $obj
            } catch {
                @{ ok = $false; error = $_.Exception.Message }
            }
            [GhVioPort]::WriteLine($stream, (ConvertTo-Json $resp -Depth 6 -Compress))
        }
    } catch {
        Write-AgentLog ("port loop error: " + $_.Exception.Message)
        Start-Sleep -Seconds 1
    } finally {
        if ($stream) { try { $stream.Dispose() } catch {} }
    }
}
"#
);

pub const LINUX_SERVICE: &str = "\
[Unit]
Description=Guesthouse virtio-serial guest agent
After=systemd-udev-settle.service

[Service]
Type=simple
ExecStart=/usr/bin/python3 /usr/local/sbin/guesthouse-guest-agent.py
Restart=always
RestartSec=2

[Install]
WantedBy=multi-user.target
";

pub const LINUX_AGENT_SCRIPT: &str = r#"#!/usr/bin/env python3
import base64, glob, json, mmap, os, pwd, shutil, struct, subprocess, sys, time

PORT = "/dev/virtio-ports/com.ruxn.guesthouse.agent"
STAGING = "/run/guesthouse-drop"
drops = {}

# Kosmodrom's read-only device page is shared by every render context in a VM.
# The Metal helper publishes one aligned 64-bit GPU1 sample per second.
kosm_sequences = {}

def kosm_gpu_sample(page):
    header = struct.unpack_from("<4I", page, 0)
    magic, version, epoch, state = header
    if magic != 0x31524b4b or version >> 16 != 1 or state != 1:
        return None
    word, = struct.unpack_from("<Q", page, 272)
    basis_points = word & 0xffff
    if word >> 32 != 0x31555047 or basis_points > 10000:
        return None
    if header != struct.unpack_from("<4I", page, 0):
        return None
    return epoch, (word >> 16) & 0xffff, basis_points / 100.0

def gpu_percent():
    busy = []
    for path in glob.glob("/sys/class/drm/card[0-9]*/device/gpu_busy_percent"):
        try:
            with open(path) as f:
                value = int(f.read().strip())
            if 0 <= value <= 100:
                busy.append(value)
        except (OSError, ValueError):
            continue
    for node in glob.glob("/sys/class/drm/renderD[0-9]*"):
        if os.path.basename(os.path.realpath(os.path.join(node, "device/driver"))) != "pvg":
            continue
        try:
            with open("/dev/dri/" + os.path.basename(node), "rb", buffering=0) as f:
                with mmap.mmap(f.fileno(), 4096, flags=mmap.MAP_SHARED,
                               prot=mmap.PROT_READ, offset=1 << 44) as page:
                    sample = kosm_gpu_sample(page)
        except (OSError, ValueError, OverflowError):
            sample = None
        if sample is None:
            kosm_sequences.pop(node, None)
            continue
        epoch, seq, percent = sample
        now = time.monotonic()
        previous = kosm_sequences.get(node)
        if previous is None or previous[:2] != (epoch, seq):
            kosm_sequences[node] = (epoch, seq, now)
        elif now - previous[2] > 3:
            continue
        busy.append(percent)
    return max(busy, default=None)

def desktop_dir():
    for entry in pwd.getpwall():
        if entry.pw_uid >= 1000 and os.path.isdir(os.path.join(entry.pw_dir, "Desktop")):
            return os.path.join(entry.pw_dir, "Desktop"), entry.pw_uid, entry.pw_gid
    return "/tmp", 0, 0

def handle(req):
    op = req.get("op", "")
    if op == "hello":
        reply = {"ok": True, "guest": "linux", "version": 1}
        try:
            with open("/var/lib/guesthouse/driver-version", encoding="ascii") as f:
                reply["driver_version"] = f.read(64).strip()
        except (OSError, UnicodeError):
            pass
        return reply
    if op == "resources":
        with open("/proc/stat") as f:
            # guest and guest_nice already contribute to user and nice.
            ticks = [int(n) for n in f.readline().split()[1:9]]
        with open("/proc/meminfo") as f:
            mem = {key: int(rest.split()[0]) * 1024
                   for key, rest in (line.split(":", 1) for line in f)}
        sample = {"ok": True, "cpu_total_ticks": sum(ticks),
                  "cpu_busy_ticks": sum(ticks) - ticks[3] - ticks[4],
                  "memory_total_bytes": mem["MemTotal"]}
        if "MemAvailable" in mem:
            sample["memory_used_bytes"] = mem["MemTotal"] - mem["MemAvailable"]
        gpu = gpu_percent()
        if gpu is not None:
            sample["gpu_percent"] = gpu
        return sample
    if op == "logs":
        out = []
        for path in ("/var/log/guesthouse/setup.log", "/var/log/syslog"):
            if os.path.isfile(path):
                with open(path, "r", errors="replace") as f:
                    out.append({"name": os.path.basename(path), "text": f.read()[-65536:]})
        return {"ok": True, "logs": out}
    if op == "idle":
        return {"ok": True, "nobody_logged_in": False}
    if op == "drop_begin":
        tid = str(req.get("id", ""))
        name = os.path.basename(str(req.get("name", "")))
        if not tid or not name:
            return {"ok": False, "error": "Missing file name."}
        tmp = os.path.join(STAGING, tid + ".part")
        drops[tid] = (open(tmp, "wb"), tmp, name)
        return {"ok": True}
    if op == "drop_chunk":
        tid = str(req.get("id", ""))
        item = drops.get(tid)
        if not item:
            return {"ok": False, "error": "Unknown transfer."}
        item[0].write(base64.b64decode(req.get("data", "")))
        return {"ok": True}
    if op == "drop_end":
        tid = str(req.get("id", ""))
        item = drops.pop(tid, None)
        if not item:
            return {"ok": False, "error": "Unknown transfer."}
        f, tmp, name = item
        f.close()
        dest_dir, uid, gid = desktop_dir()
        dest = os.path.join(dest_dir, name)
        shutil.move(tmp, dest)
        os.chown(dest, uid, gid)
        return {"ok": True, "path": dest}
    if op == "set_remote_access":
        if "ssh" in req:
            on = bool(req["ssh"])
            subprocess.run(["systemctl", "enable" if on else "disable", "--now", "ssh"], check=False)
            subprocess.run(["systemctl", "enable" if on else "disable", "--now", "sshd"], check=False)
        return {"ok": True}
    if op == "set_account":
        user = str(req.get("account", ""))
        pw = str(req.get("password", ""))
        act = str(req.get("action", "password"))
        if act == "create":
            subprocess.run(["useradd", "-m", "-s", "/bin/bash", user], check=True)
        subprocess.run(["chpasswd"], input=f"{user}:{pw}\n".encode(), check=True)
        return {"ok": True}
    return {"ok": False, "error": f"Unknown operation: {op}"}

if sys.argv[1:] == ["--gpu-busy"]:
    gpu = gpu_percent()
    if gpu is None:
        sys.exit("No GPU utilization counter available.")
    print(f"{gpu:.2f}%")
    sys.exit(0)

os.makedirs(STAGING, exist_ok=True)
while True:
    try:
        with open(PORT, "r+b", buffering=0) as port:
            buf = b""
            while True:
                chunk = port.read(4096)
                if not chunk:
                    # An idle host disconnects between requests. Keep the port open
                    # so QEMU can deliver the first bytes of the next connection.
                    if not os.path.exists(PORT):
                        break
                    buf = b""
                    time.sleep(0.25)
                    continue
                buf += chunk
                while b"\n" in buf:
                    line, buf = buf.split(b"\n", 1)
                    s = line.decode("utf-8", errors="replace").strip()
                    if not s:
                        continue
                    try:
                        resp = handle(json.loads(s))
                    except Exception as exc:
                        resp = {"ok": False, "error": str(exc)}
                    port.write((json.dumps(resp) + "\n").encode("utf-8"))
    except OSError:
        time.sleep(2)
"#;
