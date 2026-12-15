# SPDX-License-Identifier: GPL-2.0-or-later
# Installs the clipboard's helper for everyone who signs in to this machine. It compiles
# guesthouse-clipboard.cs, from the folder this script is in, with the C# compiler that comes with
# Windows into Program Files, where only an administrator can change it, and names it in the
# machine's Run key, which starts it in each person's own session at sign-in, with their ordinary
# rights. Then it lets those rights open the clipboard's port (below). Run as an administrator: by
# the Mac app's first logon from the install stick, or by a driver update with the new source
# beside it. Exits 1 if the helper could not be installed, and 2 if it is in but its port is not
# open to a person's ordinary rights; the machine works as before either way.
$ErrorActionPreference = 'Stop'
$folder = Join-Path $env:ProgramFiles 'Guesthouse'
$program = Join-Path $folder 'guesthouse-clipboard.exe'
$runKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Run'
try {
    $source = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'guesthouse-clipboard.cs'), [Text.Encoding]::UTF8)
    New-Item -ItemType Directory -Force -Path $folder | Out-Null
    # A helper that runs holds its file. An update stops it; the next sign-in starts the new one.
    Get-Process -Name guesthouse-clipboard -ErrorAction SilentlyContinue | Stop-Process -Force
    Remove-Item -LiteralPath $program -Force -ErrorAction SilentlyContinue
    $references = 'System.Windows.Forms', 'System.Drawing', 'System.Web.Extensions.dll', 'System.Core.dll', 'Microsoft.CSharp.dll'
    Add-Type -TypeDefinition $source -ReferencedAssemblies $references -OutputAssembly $program `
        -OutputType WindowsApplication -IgnoreWarnings
    Set-ItemProperty -Path $runKey -Name GuesthouseClipboard -Value ('"{0}"' -f $program)
} catch {
    exit 1
}

# The port is a device that virtio-win's serial driver makes in its own device setup class (its
# GUID_DEVCLASS_PORT_DEVICE), and Windows gives each port the security that class names. The
# driver's own choice, which Windows writes there when the class has none, lets only SYSTEM and
# administrators in, and an administrator's ordinary programs run without that right, so the
# helper was refused. This keeps those two and lets the people signed in at the machine
# (INTERACTIVE, which takes in Remote Desktop) read and write, and nobody else. Windows keeps it
# across restarts and updates of the serial driver, and each port made after this has it.
$portClass = [Guid]'6FDE7547-1B65-48ae-B628-80BE62016026'
$portSecurity = 'D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;IU)'
$port = '\\.\Global\com.ruxn.guesthouse.clipboard'
$interactive = 'S-1-5-4'

Add-Type -Namespace Guesthouse -Name Port -MemberDefinition @'
[DllImport("setupapi.dll", SetLastError = true, CharSet = CharSet.Unicode)]
public static extern bool SetupDiSetClassRegistryPropertyW(ref Guid classGuid, uint property,
    byte[] value, uint size, string machine, IntPtr reserved);
[DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
public static extern Microsoft.Win32.SafeHandles.SafeFileHandle CreateFileW(string name,
    uint access, uint share, IntPtr security, uint creation, uint flags, IntPtr template);
[DllImport("advapi32.dll", SetLastError = true)]
public static extern bool GetKernelObjectSecurity(Microsoft.Win32.SafeHandles.SafeFileHandle handle,
    uint wanted, byte[] descriptor, uint size, out uint needed);
'@

# Whether the port, as it is now, lets the people signed in read and write it: $null when there
# is no port to look at.
function Test-OpenToPeople {
    $READ_CONTROL = 0x20000; $OPEN_EXISTING = 3; $DACL_SECURITY_INFORMATION = 4
    $handle = [Guesthouse.Port]::CreateFileW($port, $READ_CONTROL, 0, [IntPtr]::Zero, $OPEN_EXISTING, 0, [IntPtr]::Zero)
    if ($handle.IsInvalid) { return $null }
    try {
        $descriptor = New-Object byte[] 4096
        $size = 0
        $read = [Guesthouse.Port]::GetKernelObjectSecurity($handle, $DACL_SECURITY_INFORMATION, $descriptor, 4096, [ref]$size)
        if (-not $read) { return $false }
    } finally {
        $handle.Close()
    }
    $granted = 0L
    foreach ($ace in (New-Object Security.AccessControl.RawSecurityDescriptor $descriptor, 0).DiscretionaryAcl) {
        if ($ace.AceQualifier -eq 'AccessAllowed' -and $ace.SecurityIdentifier.Value -eq $interactive) {
            $granted = $granted -bor ([int64]$ace.AccessMask -band 0xFFFFFFFFL)
        }
    }
    # Windows keeps the rights either as they were asked for (generic) or as a file's.
    $GENERIC_READ = 0x80000000L; $GENERIC_WRITE = 0x40000000L
    $FILE_GENERIC_READ = 0x120089L; $FILE_GENERIC_WRITE = 0x120116L
    $reads = ($granted -band $GENERIC_READ) -or (($granted -band $FILE_GENERIC_READ) -eq $FILE_GENERIC_READ)
    $writes = ($granted -band $GENERIC_WRITE) -or (($granted -band $FILE_GENERIC_WRITE) -eq $FILE_GENERIC_WRITE)
    return [bool]($reads -and $writes)
}

try {
    $SPCRP_SECURITY_SDS = 0x18
    $value = [Text.Encoding]::Unicode.GetBytes($portSecurity + [char]0)
    $set = [Guesthouse.Port]::SetupDiSetClassRegistryPropertyW([ref]$portClass, $SPCRP_SECURITY_SDS,
        $value, $value.Length, $null, [IntPtr]::Zero)
    if (-not $set) { exit 2 }

    # A port made before has the old security until its serial device makes it again, so each
    # serial device with a port restarts now, while no helper holds the port.
    $ports = @(Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue |
        Where-Object { $_.InstanceId -like ('{{{0}}}\*' -f $portClass) })
    $serialDevices = @($ports | ForEach-Object {
        (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_Parent).Data
    } | Sort-Object -Unique)
    foreach ($device in $serialDevices) { & pnputil.exe /restart-device $device | Out-Null }

    # The class's word is not taken alone: when there is a port, it must be open to people. It is
    # made again within moments of the restart. Without one (no serial driver running yet) there
    # is nothing to look at, and the port gets the class's security when it is made.
    $open = Test-OpenToPeople
    for ($try = 1; $try -lt 10 -and $null -eq $open -and $serialDevices.Count -gt 0; $try++) {
        Start-Sleep -Milliseconds 500
        $open = Test-OpenToPeople
    }
    if ($open -eq $false) { exit 2 }
} catch {
    exit 2
}
exit 0
