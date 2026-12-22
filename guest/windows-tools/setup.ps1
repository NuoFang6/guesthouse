# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
#
# What Guesthouse Tools' setup does in an x64 Windows guest once its files are in place, and what its
# uninstaller undoes. Run by the setup program (windows/setup built with its `tools` feature), elevated,
# hidden, from the install folder (C:\Program Files\Guesthouse, the guest tools' own); never by hand
# except to repair:
#   powershell -ExecutionPolicy Bypass -File setup.ps1 install
#   powershell -ExecutionPolicy Bypass -File setup.ps1 uninstall
# The install folder holds, beside this script (payload.sh lays it out):
#   guesthouse-guest.exe and the guest tools' scripts, guest-tools.ps1 among them, as a start sends them
#   guesthouse-guest-app.exe, the window app, when the build has one
#   idd\ with the display driver's scripts and settings, and idd\pkg\ with GuesthouseDisplay.dll and .inf,
#     and GuesthouseDisplay.cat when the release made and signed one: the layout the Linux host uses.
#     A build without the driver has nothing in idd\pkg\, and installs the rest.
#   guesthouse-screen-helper.exe, nvapi64.dll: signed copies, which this does not start or place (below)
# install:   refuses a package with a private key in it, and a machine with the Mac's graphics driver
#            setup, which lives inside this folder. Then guest-tools.ps1, with the files from here, as a
#            start runs it: the agent's service, or a hand-over to it, the helper in each session and the
#            window app at sign-in. Then the display driver's own install script, sign-and-install.ps1, as
#            the hosts run it: with a catalog signed by a publisher Windows already trusts the chain of,
#            that publisher goes in Trusted Publishers and nothing else is added; without one, the script
#            signs the build on this machine as it always has. A publisher this run added is written to
#            publisher.txt, so the uninstall takes it out again. A build already installed and working is
#            left as it is. GUESTHOUSE_DISPLAY_DRIVER=off, as Windows setup on an Intel card's machine
#            sets it, leaves the driver out: its host keeps it out there. A driver that won't go in is
#            said and doesn't fail the setup: the host tries again at the machine's next start.
# uninstall: removes a screen helper task that runs the helper from here, and then everything
#            uninstall.ps1 takes out, as Settings > Apps did before this setup: the service, the helpers at
#            sign-in, Guesthouse's tasks, rules and folders, and the display driver, its device, packages
#            and the publisher this added, the same way whichever runs it. Exits 3010 where uninstall.ps1
#            says Windows has to restart to finish taking the driver out.
# The screen helper and the NVAPI wrapper are the host's to use: the Windows host starts the helper with
# a task of its own (windows/host/guest/display.ps1), and the NVAPI wrapper goes in System32 only on an
# NVIDIA card and only while the machine's switch for it is on (linux/app-core/src/actions/guest_files.rs).
# Both take the copies here when they are the ones they would have sent.
# Exit code 0, or 3010 when it worked but Windows has to restart first, or 1 with the reason as the last
# line of setup.log.
param([Parameter(Mandatory)][ValidateSet('install', 'uninstall')][string]$Verb)
$ErrorActionPreference = 'Stop'
$app = $PSScriptRoot
$log = Join-Path $app 'setup.log'
$driver = Join-Path $app 'idd'
$installer = Join-Path $driver 'sign-and-install.ps1'
$takeOver = Join-Path $driver 'install-take-over.ps1'
$package = Join-Path $driver 'pkg'
$catalogName = 'GuesthouseDisplay.cat'
$buildFiles = 'GuesthouseDisplay.dll', 'GuesthouseDisplay.inf'
$hardwareId = 'Root\GuesthouseDisplay'
$publisherFile = Join-Path $app 'publisher.txt'
# The build this installed last, as "BUILD", which is its DLL's and INF's hashes.
$installedFile = Join-Path $driver 'installed.txt'
$helperTask = 'Guesthouse screen helper'
$entryKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\GuesthouseGuestTools'
$macsKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\GuesthouseGraphics'
# What a start sends guest-tools.ps1 with (linux/app-core/src/actions/guest_tools.rs, FILES).
$toolsFiles = 'guesthouse-guest.exe', 'agent.ps1', 'session.ps1', 'helper-link.ps1', 'console.ps1',
    'handover.ps1', 'uninstall.ps1'
# The size the take-over runs at until the host says the machine's own.
$takeOverSize = 1920, 1080, 60
$restartNeeded = 3010
# What uninstall.ps1 says last when Windows has to restart to finish taking the display driver out.
$restartLine = 'Windows has to restart to finish taking the display driver out'

# The setup program writes to the same file between this script's lines, so each line is written
# sharing the file and tried again if it's busy. A line that can't be written is lost: the log is
# never a reason to fail.
function Say([string]$line) {
    $bytes = [System.Text.Encoding]::UTF8.GetBytes("$(Get-Date -Format s) $line`r`n")
    for ($try = 0; $try -lt 20; $try++) {
        try {
            $file = [System.IO.File]::Open($log, [System.IO.FileMode]::Append, [System.IO.FileAccess]::Write, [System.IO.FileShare]::ReadWrite)
            try { $file.Write($bytes, 0, $bytes.Length) } finally { $file.Dispose() }
            return
        } catch { Start-Sleep -Milliseconds 50 }
    }
}

# The thumbprint of whoever signed the build's catalog, when Windows reads that signature as valid.
function Get-CatalogSigner {
    $file = Join-Path $package $catalogName
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { return $null }
    $signature = Get-AuthenticodeSignature -LiteralPath $file
    if ($signature.Status -ne 'Valid' -or -not $signature.SignerCertificate) { return $null }
    $signature.SignerCertificate.Thumbprint
}

# Our display devices, by the hardware ID the INF and sign-and-install.ps1 give them.
function Get-DisplayDevices {
    @(Get-PnpDevice -Class Display -ErrorAction SilentlyContinue | Where-Object {
            (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_HardwareIds -ErrorAction SilentlyContinue).Data -contains $hardwareId
        })
}

# Whether a task's action runs a program from this folder.
function Test-RunsFrom([string]$Folder, $Task) {
    $inside = $Folder.TrimEnd('\') + '\'
    foreach ($action in @($Task.Actions)) {
        if ("$($action.Execute)".Trim('"').StartsWith($inside, [StringComparison]::OrdinalIgnoreCase)) { return $true }
    }
    $false
}

# The build in pkg\, by its DLL's and INF's hashes.
function Get-DriverBuild {
    $hashes = foreach ($name in $buildFiles) { (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $package $name)).Hash }
    $hashes -join '-'
}

# Whether this build carries the display driver. One made where the driver can't be built, as a Linux
# PC's own build is, has none, and the rest is installed without it.
function Test-BuildHasDriver {
    Test-Path -LiteralPath (Join-Path $package $buildFiles[0]) -PathType Leaf
}

# What guest-tools.ps1 said was done, or why it wasn't: the answers a start takes for a guest whose tools
# are this build's, or are on their way to it through a hand-over.
function Test-ToolsAnswer([string]$Answer) {
    foreach ($done in 'tools installed', 'tools current', 'agent updated', 'handing over', 'handover running') {
        if ($Answer.StartsWith($done)) { return $true }
    }
    $false
}

# The guest tools, as a start sends them, with the files from here and this setup's version, which the
# setup program has written in the entry by now. guest-tools.ps1 finds them in place and writes nothing
# over them; it makes the service's copies of the program and the rest.
function Install-GuestTools {
    # guest-tools.ps1 reads $files, $version and $refresh from here, as it does from a start's lines.
    [Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSUseDeclaredVarsMoreThanAssignments', '')]
    param()
    $files = @{}
    foreach ($name in $toolsFiles) { $files[$name] = [IO.File]::ReadAllBytes((Join-Path $app $name)) }
    $version = "$((Get-ItemProperty -LiteralPath $entryKey -ErrorAction SilentlyContinue).DisplayVersion)"
    $refresh = $null
    $answer = "$(& (Join-Path $app 'guest-tools.ps1') | Select-Object -Last 1)".Trim()
    Say "The guest tools: $answer"
    if (-not (Test-ToolsAnswer $answer)) { throw "The agent's service was not set up: $answer" }
}

# Gives Windows the driver, unless this build is in and working already. Says whether Windows has to
# restart first. Throws what went wrong, which the caller only says.
function Install-Driver {
    foreach ($needed in @($installer, $takeOver, (Join-Path $driver 'vdd_settings.xml')) + @($buildFiles | ForEach-Object { Join-Path $package $_ })) {
        if (-not (Test-Path -LiteralPath $needed -PathType Leaf)) { throw "$needed is not there" }
    }
    $build = Get-DriverBuild
    $device = Get-DisplayDevices | Select-Object -First 1
    $was = "$(Get-Content -LiteralPath $installedFile -TotalCount 1 -ErrorAction SilentlyContinue)".Trim()
    if ($was -eq $build -and $device -and $device.Status -eq 'OK') {
        Say 'Windows has this display driver already, and its device is working'
        return $false
    }
    $signer = Get-CatalogSigner
    $trusted = $signer -and (Test-Path -LiteralPath "Cert:\LocalMachine\TrustedPublisher\$signer")
    if (-not $signer) { Say 'The build has no catalog signed for release: it is signed on this machine, as the hosts do it' }

    # Its own PowerShell, as the hosts run it: it reads its folder from its argument and says each step.
    # What it writes to its error stream is read as lines too, which Windows PowerShell would otherwise
    # turn into a stop here.
    $ErrorActionPreference = 'Continue'
    $said = @(& powershell.exe -NoProfile -ExecutionPolicy Bypass -File $installer $driver 2>&1 | ForEach-Object { "$_" })
    $ErrorActionPreference = 'Stop'
    foreach ($line in $said) { if ($line.Trim()) { Say "  $($line.Trim())" } }
    $text = $said -join "`n"
    if ($signer -and -not $trusted -and $text -match 'no root added' -and (Test-Path -LiteralPath "Cert:\LocalMachine\TrustedPublisher\$signer")) {
        Set-Content -LiteralPath $publisherFile -Value $signer -Encoding ascii
        Say "The catalog's publisher ($signer) is trusted on this machine; no root was added and no key made"
    }
    if ($text -notmatch '(?m)^update True') {
        $last = @($said | Where-Object { $_ -match '^(update|create|hwid|register) ' } | Select-Object -Last 1)
        throw "Windows did not take it ($(if ($last) { $last } else { 'no answer from sign-and-install.ps1' }))"
    }
    $device = Get-DisplayDevices | Select-Object -First 1
    if (-not $device -or $device.Status -ne 'OK') {
        $state = if ($device) { "$($device.Status), problem $([int]$device.ConfigManagerErrorCode)" } else { 'no device' }
        throw "Windows has it, and its device is not working: $state"
    }
    Set-Content -LiteralPath $installedFile -Value $build -Encoding ascii
    Say 'Windows has the display driver, and its device is working'
    # The helper at the console makes it the display at the size the host gives at its next start, and
    # until then at this one. A size the host gave before stays.
    if (-not (Test-Path -LiteralPath (Join-Path $env:ProgramData 'Guesthouse\take-over.txt'))) {
        Say "  $(& $takeOver @takeOverSize)"
    }
    $text -match 'reboot True'
}

function Install {
    if (Get-ChildItem -LiteralPath $app -Recurse -File | Where-Object { $_.Extension -in '.pfx', '.p12', '.pvk', '.key', '.snk' }) {
        throw 'The package has a private key in it, which no package may carry'
    }
    if ((Test-Path -LiteralPath $macsKey) -or (Test-Path -LiteralPath (Join-Path $app 'Graphics'))) {
        throw 'This machine has Guesthouse Graphics, a Mac''s; Guesthouse Tools is for a machine on a Linux or Windows PC'
    }
    Install-GuestTools
    if ($env:GUESTHOUSE_DISPLAY_DRIVER -eq 'off') {
        Say 'The display driver stays out of Windows, as asked: this machine''s PC keeps it out'
        return
    }
    if (-not (Test-BuildHasDriver)) {
        Say 'This build of Guesthouse Tools has no display driver, so Windows stays on its basic display'
        return
    }
    $restart = $false
    try { $restart = Install-Driver } catch {
        Say "The display driver did not go in: $($_.Exception.Message). Guesthouse tries again at the machine's next start"
    }
    if ($restart) {
        Say 'Windows has to restart before it uses the display driver'
        exit $restartNeeded
    }
}

function Uninstall {
    $task = Get-ScheduledTask -TaskName $helperTask -ErrorAction SilentlyContinue
    if ($task -and (Test-RunsFrom $app $task)) {
        Stop-ScheduledTask -InputObject $task -ErrorAction SilentlyContinue
        Unregister-ScheduledTask -InputObject $task -Confirm:$false
        Say 'The screen helper''s task is removed'
    }
    $restart = $false
    # The rest is what Settings > Apps removes: its own PowerShell, which ends what runs from Guesthouse's
    # folders but this and what started it, and says last when Windows has to restart.
    $remover = Join-Path $app 'uninstall.ps1'
    if (Test-Path -LiteralPath $remover) {
        $ErrorActionPreference = 'Continue'
        $said = @(& powershell.exe -NoProfile -ExecutionPolicy Bypass -File $remover -Quiet 2>&1 | ForEach-Object { "$_" })
        $ErrorActionPreference = 'Stop'
        foreach ($line in $said) { if ($line.Trim()) { Say "  $($line.Trim())" } }
        $restart = $said -contains $restartLine
    }
    if ($restart) { exit $restartNeeded }
}

try {
    Say "setup.ps1 $Verb"
    if ($Verb -eq 'install') { Install } else { Uninstall }
    exit 0
} catch {
    Say "FAILED: $($_.Exception.Message)"
    exit 1
}
