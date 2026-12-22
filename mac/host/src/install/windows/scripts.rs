// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Guest-side PowerShell scripts for a Windows 11 ARM install: writing status markers back to
//! the `RUXN` stick, installing the graphics driver, virtio-win's drivers and the clipboard's helper
//! at first logon, and saving the single paravirtualized display topology on the first start
//! under the driver.

use super::{STICK_LABEL, driver, marker};
use crate::driver_update::clipboard_parts::Part;
use crate::install::virtio_win;

pub(crate) const SIGN_IN_FILE: &str = "guesthouse-logon.ps1";
pub(crate) const SIGN_IN_SCRIPT: &str = concat!(
    "#Requires -RunAsAdministrator\nparam([switch]$Keep, [string]$FinishSid)\n",
    include_str!("../../../../../guest/windows/logon-secret.ps1"),
    "\n",
    include_str!("guesthouse-logon.ps1"),
);

/// The first logon's script, on the stick beside the driver's files. Windows takes at most 1024
/// characters in a first logon command, and the script is longer: put in the command whole, it
/// made Setup 26300 stop with "Windows could not complete the installation".
pub const FIRST_LOGON_FILE: &str = "guesthouse-first-logon.ps1";

/// The first start's script, run after the driver install reboots Windows: saves our display
/// alone at (0,0) so Windows' basic display adapter does not remain as a second monitor, then
/// reports that the guest came up.
pub const FIRST_START_FILE: &str = "guesthouse-first-start.ps1";

/// Pre-allocated 8.3 status file on the `RUXN` FAT16 stick. Client Windows 11 ARM64 ships no
/// inbox COM1 driver for QEMU's PL011 UART, so the guest writes its marker lines here with
/// write-through I/O and the host reads them directly from the stick image.
pub const STATUS_FILE: &str = "GHSTAT.TXT";

/// Size of the pre-allocated status file in bytes. Fixed at stick creation so the guest only
/// overwrites existing sectors without modifying FAT allocation tables.
pub const STATUS_BYTES: usize = 4096;

/// The clipboard's helper, from `guest/drivers/windows-pvg/clipboard/`: its source, which the guest
/// compiles, and the script that compiles it and has it start at every sign-in. Both go on the stick
/// beside the first logon's script, which runs the install from there.
pub const CLIPBOARD_SOURCE_FILE: &str = "guesthouse-clipboard.cs";
pub const OSMOSE_LOGON_FILE: &str = "guesthouse-osmose-logon.ps1";
pub const REMOVE_FILE: &str = "guesthouse-remove.ps1";
pub const CLIPBOARD_INSTALL_FILE: &str = "guesthouse-clipboard-install.ps1";
const CLIPBOARD_SOURCE: &str = concat!(
    include_str!("../../../../../guest/drivers/windows-pvg/clipboard/guesthouse-clipboard.cs"),
    include_str!("../../../../../guest/drivers/windows-pvg/clipboard/port.cs"),
    include_str!("../../../../../guest/drivers/windows-pvg/clipboard/transfer.cs"),
);
const CLIPBOARD_INSTALL: &str =
    include_str!("../../../../../guest/drivers/windows-pvg/clipboard/guesthouse-clipboard-install.ps1");

/// The clipboard helper's files as they go on the stick: each one's name there and its text.
pub fn clipboard_helper_files() -> [(&'static str, &'static str); 4] {
    [
        (CLIPBOARD_SOURCE_FILE, CLIPBOARD_SOURCE),
        (CLIPBOARD_INSTALL_FILE, CLIPBOARD_INSTALL),
        (REMOVE_FILE, include_str!("guesthouse-remove.ps1")),
        (OSMOSE_LOGON_FILE, include_str!("guesthouse-osmose-logon.ps1")),
    ]
}

/// Everything the clipboard needs on the install stick: the helper's files and the scripts of
/// the clipboard's two update entries, which the first logon runs so the Mac hears that both went
/// in (`driver_update::clipboard_parts`).
pub fn clipboard_files() -> Vec<(&'static str, String)> {
    let mut files: Vec<(&'static str, String)> =
        clipboard_helper_files().into_iter().map(|(name, text)| (name, text.to_owned())).collect();
    for part in Part::ALL {
        files.push((part.entry().file, part.script()));
    }
    files
}

/// virtio-win's INFs the first logon gives `pnputil` itself, as a PowerShell list: all but the
/// serial ports', which its update entry puts in and checks.
fn virtio_infs() -> String {
    let quoted: Vec<String> = virtio_win::DRIVERS
        .iter()
        .filter(|driver| driver.inf != virtio_win::SERIAL.inf)
        .map(|driver| format!("'{}'", driver.inf))
        .collect();
    quoted.join(", ")
}

/// The clipboard's entries' scripts as a PowerShell list, in the order the first logon runs them.
fn clipboard_entries() -> String {
    let quoted: Vec<String> = Part::ALL.iter().map(|part| format!("'{}'", part.entry().file)).collect();
    quoted.join(", ")
}

/// Keep trying at sign-in until the display is verified. Both the script and its registration
/// belong to the installing account so its ordinary desktop session can remove them.
const FIRST_START_RUN_KEY: &str = r"HKCU:\Software\Microsoft\Windows\CurrentVersion\Run";

/// PowerShell helper function `Say` that appends a marker line to `GHSTAT.TXT` on the stick
/// (flushing straight through to disk) and also tries COM1 in case a serial driver exists.
pub(crate) fn say_helper() -> String {
    format!(
        r#"function Say([string]$Drive, [string]$Line, [switch]$Required) {{
  $sent = $false
  if ($Drive) {{
    try {{
      $path = '{{0}}:\{status}' -f $Drive
      $bytes = [System.Text.Encoding]::UTF8.GetBytes($Line + "`n")
      $fs = New-Object System.IO.FileStream($path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::ReadWrite, [System.IO.FileShare]::ReadWrite, {size}, [System.IO.FileOptions]::WriteThrough)
      try {{
        $buf = New-Object byte[] $fs.Length
        $n = $fs.Read($buf, 0, $buf.Length)
        $pos = [Array]::IndexOf($buf, [byte]0)
        if ($pos -lt 0) {{ $pos = $n }}
        if ($pos + $bytes.Length -le $buf.Length) {{
          $fs.Position = $pos
          $fs.Write($bytes, 0, $bytes.Length)
          $fs.Flush($true)
          $sent = $true
        }}
      }} finally {{
        $fs.Close()
      }}
      try {{ Write-VolumeCache -DriveLetter $Drive }} catch {{}}
    }} catch {{}}
  }}
  try {{
    $p = New-Object System.IO.Ports.SerialPort COM1,115200
    $p.Open()
    $p.WriteLine($Line)
    $sent = $true
    $p.Close()
  }} catch {{}}
  if ($Required -and -not $sent) {{ throw 'Could not report first start to Guesthouse' }}
}}
"#,
        status = STATUS_FILE,
        size = STATUS_BYTES,
    )
}

/// The first logon's command in `autounattend.xml`: find the stick and run its script.
/// Uses `-f` formatting because `(Get-Volume).DriveLetter` is `[System.Char]` in PowerShell,
/// where `$d + '...'` throws a type conversion error.
pub(super) fn first_logon_command() -> String {
    format!(
        "$d = (Get-Volume -FileSystemLabel {label}).DriveLetter; \
         if ($d) {{ & ('{{0}}:\\{file}' -f $d) }} else {{ \
         try {{ $p = New-Object System.IO.Ports.SerialPort COM1,115200; $p.Open(); \
         $p.WriteLine('{failed} 0xstick'); $p.Close() }} catch {{}} }}",
        label = STICK_LABEL,
        file = FIRST_LOGON_FILE,
        failed = marker::DRIVER_FAILED,
    )
}

/// Keeps the display from turning off. A virtual machine's display saves nothing by it, and a
/// press of the power button while it is off is spent waking it, so the app's Shut Down did not
/// shut Windows down (measured on Windows 11 ARM). The same as `guest/windows/setup.ps1` sets.
const DISPLAY_STAYS_ON: &str = "\
powercfg /change monitor-timeout-ac 0
powercfg /change monitor-timeout-dc 0
# Fast startup resumes the last session at the next start, and the start-time task then does not run.
Set-ItemProperty 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Power' -Name HiberbootEnabled -Value 0 -Type DWord";

/// What the first logon runs: report system installed, keep the display on, register the
/// start-time task (`driver_update::windows_task`), run the
/// package's setup program, check the driver is in Windows' driver store, install virtio-win's
/// drivers and the clipboard's helper that are on the stick, queue `FIRST_START_FILE` in
/// the account’s sign-in key, and reboot. The display and the task come before the driver, so a driver that fails
/// still leaves a machine that shuts down from the app and can take a newer driver at a later
/// start. Test signing is turned on in the answer file's `specialize` pass, one
/// start earlier: it takes effect only at the next start, and without it Windows refuses the
/// driver (0xE0000243). The setup turns it on again for a guest that was set up by hand.
/// What the first logon runs with default remote access (both off).
pub fn first_logon_script() -> String {
    first_logon_script_with(crate::install::remote_access::RemoteAccess::default())
}

pub fn first_logon_script_with(access: crate::install::remote_access::RemoteAccess) -> String {
    logon_script(access, false, false)
}

pub(crate) fn logon_script(
    access: crate::install::remote_access::RemoteAccess,
    express: bool,
    keep: bool,
) -> String {
    let sign_in = if express {
        String::new()
    } else {
        let option = if keep { " -Keep" } else { "" };
        format!(
            r#"& powershell -NoProfile -ExecutionPolicy Bypass -File ("{{0}}:\{SIGN_IN_FILE}" -f $d){option}
if ($LASTEXITCODE -ne 0) {{ Say $d '{} 0xlogon'; exit 1 }}
"#,
            marker::DRIVER_FAILED
        )
    };
    let remote = crate::install::remote_access::windows_script(access);
    let remote_block = if remote.is_empty() { String::new() } else { format!("\n{remote}") };
    format!(
        r#"{say}
$d = [string](Get-Volume -FileSystemLabel {label}).DriveLetter
if (-not $d) {{ Say '' '{failed} 0xstick'; exit 1 }}
Say $d '{installed}'
{sign_in}{display_stays_on}{remote_block}
# The start-time task, which later puts newer drivers in from a stick the Mac attaches.
& powershell -NoProfile -ExecutionPolicy Bypass -File ("{{0}}:\{start_task}" -f $d) -Register
# Check registration in the elevated session. A failed registration can still print a task version.
$task = Get-ScheduledTask -TaskName GuesthouseStart -ErrorAction SilentlyContinue
if ($task -and $task.State -ne 'Disabled') {{ Say $d 'guesthouse: update task ready' }}
# The driver's setup: it trusts a test-signed package's certificate and turns test signing on by
# itself, and says the driver's own failure code on the serial port.
$code = (Start-Process -FilePath ("{{0}}:\{setup}" -f $d) -ArgumentList '--silent' -Wait -PassThru).ExitCode
if ($code -ne 0) {{
  Say $d ('{failed} 0x{{0:x8}}' -f $code)
  exit 1
}}
# The package's word is not taken alone: the driver must be in Windows' driver store.
if (-not (Get-ChildItem "$env:windir\System32\DriverStore\FileRepository" -Directory -Filter '{inf}_*')) {{
  Say $d '{failed} 0xnostore'
  exit 1
}}
# virtio-win's network driver, when the stick carries it.
foreach ($name in {virtio_infs}) {{
  $virtioInf = ('{{0}}:\{{1}}' -f $d, $name)
  if (Test-Path $virtioInf) {{
    pnputil /add-driver $virtioInf /install | Out-Null
  }}
}}
# The serial ports' driver and the clipboard's helper, through the entries a later update runs,
# so their result lines tell the Mac both are in. The machine works without them, so their
# failing stops nothing.
foreach ($name in {clipboard_entries}) {{
  $said = @(& powershell -NoProfile -ExecutionPolicy Bypass -File ('{{0}}:\{{1}}' -f $d, $name) -Drive $d 2>$null |
    ForEach-Object {{ [string]$_ }} | Where-Object {{ $_.StartsWith('{says}') }}) | Select-Object -Last 1
  if ($said) {{ Say $d $said }}
}}
$agentInstaller = ('{{0}}:\{agent_install}' -f $d)
if (Test-Path $agentInstaller) {{
  $said = @(& powershell -NoProfile -ExecutionPolicy Bypass -File $agentInstaller -Drive $d 2>$null |
    ForEach-Object {{ [string]$_ }} | Where-Object {{ $_.StartsWith('{says}') }}) | Select-Object -Last 1
  if ($said) {{ Say $d $said }}
}}
try {{
  $path = Join-Path $env:LOCALAPPDATA '{first_start}'
  Copy-Item -Force ("{{0}}:\{first_start}" -f $d) $path -ErrorAction Stop
  if (-not (Test-Path '{run_key}')) {{ New-Item -Path '{run_key}' -ErrorAction Stop | Out-Null }}
  Set-ItemProperty -Path '{run_key}' -Name GuesthouseFirstStart -Value ('powershell -NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File "{{0}}"' -f $path) -ErrorAction Stop
}} catch {{
  Say $d '{failed} 0xfirststart'
  exit 1
}}
Say $d '{ok}'
shutdown /r /t 5
"#,
        say = say_helper(),
        display_stays_on = DISPLAY_STAYS_ON,
        label = STICK_LABEL,
        setup = driver::SETUP,
        inf = driver::INF,
        virtio_infs = virtio_infs(),
        clipboard_entries = clipboard_entries(),
        agent_install = crate::guest_channel::scripts::WIN_INSTALL_FILE,
        says = marker::GUEST_SAYS,
        installed = marker::SYSTEM_INSTALLED,
        ok = marker::DRIVER_INSTALLED,
        failed = marker::DRIVER_FAILED,
        first_start = FIRST_START_FILE,
        run_key = FIRST_START_RUN_KEY,
        start_task = crate::driver_update::windows_task::START_TASK_FILE,
    )
}

/// What runs on the first start after the driver install reboots Windows: makes `ruxnwddm`'s
/// output (hybrid or standalone Kosmodrom) the only active display at (0,0) and saves that topology to
/// Windows' display database. A sign-in helper also restores it when a resize reactivates
/// BasicDisplay alongside the guest output. The first start then reports the driver's version as Windows has it and `guesthouse: first start ok`.
pub fn first_start_script() -> String {
    format!(
        r#"{say}
$code = @'
{display_source}
'@
$d = [string](Get-Volume -FileSystemLabel {label} -ErrorAction SilentlyContinue).DriveLetter
try {{
  Add-Type -TypeDefinition $code -ReferencedAssemblies System.Windows.Forms,System.Drawing -Language CSharp -ErrorAction Stop
  for ($i = 1; ; $i++) {{
    try {{ [GhDispCfg]::SaveSolo(); break }}
    catch {{
      if ($i -ge 60) {{ throw }}
      Start-Sleep -Seconds 2
    }}
  }}
}} catch {{
  $reason = $_.Exception.GetBaseException().Message -replace '[\r\n]+', ' '
  Say $d ('{display_failed} ' + $reason)
  exit 1
}}
{version_function}$version = Get-GuesthouseDriverVersion
if ($version) {{ Say $d ('{version_line} ' + $version) }}
if (Get-CimInstance Win32_NetworkAdapter -Filter "ServiceName='netkvm' AND ConfigManagerErrorCode=0" -ErrorAction SilentlyContinue) {{
  Say $d 'guesthouse: network ready'
}}
Say $d '{first_start}' -Required
Remove-ItemProperty -Path '{run_key}' -Name GuesthouseFirstStart -ErrorAction Stop
Remove-Item -LiteralPath $PSCommandPath -Force
"#,
        display_source = include_str!("../../../../../guest/drivers/windows-pvg/release/GuesthouseResize.cs"),
        say = say_helper(),
        label = STICK_LABEL,
        first_start = marker::FIRST_START,
        display_failed = marker::DISPLAY_FAILED,
        run_key = FIRST_START_RUN_KEY,
        version_function = crate::driver_update::windows_task::driver_version_function(),
        version_line = crate::driver_update::report::version_line_start(),
    )
}
