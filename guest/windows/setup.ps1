# Runs as SYSTEM at the end of Windows setup. It installs the agent through Guesthouse Tools' setup,
# stops the machine going to sleep, and puts the driver where the guest looks
# for it. finish.ps1 does the part that needs the account.
$ErrorActionPreference = 'Continue'
$program = Join-Path $env:ProgramFiles 'Guesthouse'
$data = Join-Path $env:ProgramData 'Guesthouse'
New-Item -ItemType Directory -Force $program, $data, (Join-Path $data 'cap') | Out-Null
Copy-Item (Join-Path $PSScriptRoot 'token.txt') (Join-Path $data 'token.txt') -Force
Copy-Item (Join-Path $PSScriptRoot 'setmode.ps1') (Join-Path $program 'setmode.ps1') -Force
# Only SYSTEM and administrators may change what is in Guesthouse's folders, as SYSTEM runs it. The
# host sends the same script at every start, after the sign-in step it uses.
. (Join-Path $PSScriptRoot 'logon-secret.ps1')
& (Join-Path $PSScriptRoot 'guest-rights.ps1')
New-NetFirewallRule -DisplayName 'gpupv-agent' -Direction Inbound -Protocol TCP -LocalPort 8765 -RemoteAddress 10.0.2.2 -Action Allow | Out-Null
# Guesthouse's program, which is the agent, the service that runs it and the helper in each session,
# with the uninstaller, the window app and the display driver where the build has one: Guesthouse
# Tools' setup installs them all, signed or not, and its signature is only logged. A machine on an
# Intel card is set up without the driver, which its host keeps out. A setup that is missing or fails
# is said in setup.log and in tools-setup.txt, which the host's check after the install reads, and
# nothing installs the tools in its place. A guest whose service could not be made runs the program as
# the agent from a task at each boot, from the setup's copy or else the disc's own, so its host can
# still reach it and say why, and a start hands it over to the service once it can.
$setupLog = Join-Path $data 'setup.log'
$toolsSetup = Join-Path $PSScriptRoot 'guesthouse-tools-setup.exe'
$toolsFailure = $null
if (-not (Test-Path -LiteralPath $toolsSetup)) {
    $toolsFailure = 'the install disc has no guesthouse-tools-setup.exe'
} else {
    $signature = Get-AuthenticodeSignature -LiteralPath $toolsSetup
    if ($signature.Status -eq 'Valid') {
        "Guesthouse Tools' setup is signed by $($signature.SignerCertificate.Subject)" | Out-File -Append $setupLog
    } else {
        "Guesthouse Tools' setup is not validly signed ($($signature.Status)), and runs all the same" | Out-File -Append $setupLog
    }
    if (Test-Path -LiteralPath (Join-Path $PSScriptRoot 'display-driver-off')) { $env:GUESTHOUSE_DISPLAY_DRIVER = 'off' }
    try {
        $run = Start-Process -FilePath $toolsSetup -ArgumentList '--silent', '--log', ('"{0}"' -f (Join-Path $data 'tools-setup.log')) -Wait -PassThru -ErrorAction Stop
        if ($run.ExitCode -notin 0, 3010) { $toolsFailure = "it ended with $($run.ExitCode), and tools-setup.log says why" }
    } catch {
        $toolsFailure = "it did not start: $($_.Exception.Message)"
    }
}
$toolsResult = if ($toolsFailure) { "FAILED: Guesthouse Tools' setup: $toolsFailure" } else { "Guesthouse Tools' setup: done" }
$toolsResult | Out-File (Join-Path $data 'tools-setup.txt')
$toolsResult | Out-File -Append $setupLog
if (-not (Get-Service -Name 'GuesthouseAgent' -ErrorAction SilentlyContinue)) {
    $agent = Join-Path $program 'guesthouse-guest.exe'
    if (-not (Test-Path -LiteralPath $agent)) { Copy-Item (Join-Path $PSScriptRoot 'guesthouse-guest.exe') $agent -Force }
    $action = New-ScheduledTaskAction -Execute $agent -Argument 'agent'
    $trigger = New-ScheduledTaskTrigger -AtStartup
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit 0
    Register-ScheduledTask -TaskName 'gpupv-agent' -Action $action -Trigger $trigger -User 'SYSTEM' -RunLevel Highest -Settings $settings -Force | Out-Null
}
powercfg /change standby-timeout-ac 0
powercfg /change monitor-timeout-ac 0
powercfg /hibernate off
# The largest firmware mode wins with this, and the app picks that with the VGA memory size.
bcdedit /set '{current}' highestmode on
# Windows looks here for the driver's user-mode half, under the name the daemon gives it. The disc
# has one maker's driver, in a folder named for the maker.
$stores = @{ nvidia = 'nv_dispi.inf_amd64_gpupv'; amd = 'amdxc.inf_amd64_gpupv'; intel = 'iigd_dch.inf_amd64_gpupv' }
foreach ($maker in $stores.Keys) {
    $from = Join-Path $PSScriptRoot $maker
    if (-not (Test-Path $from)) { continue }
    $store = Join-Path 'C:\Windows\System32\HostDriverStore\FileRepository' $stores[$maker]
    New-Item -ItemType Directory -Force $store | Out-Null
    robocopy $from $store /E /NP /NFL /NDL /NJH /NJS
    # The loaders and runtime the driver's INF would put in the system folders, which the app lists.
    $list = Join-Path $store 'system-files.txt'
    $placer = Join-Path $PSScriptRoot 'nv-files.ps1'
    if ($maker -eq 'intel' -and (Test-Path $list) -and (Test-Path $placer)) {
        & $placer $list -StoreFolder $stores[$maker] | Out-File (Join-Path $data 'system-files.log')
    }
}
# A machine on an Intel card asks Intel's Direct3D 12 driver to load its classic module, so that what
# a test run shows doesn't depend on the driver's own choice. 2 is the value said to do that, and
# nothing here has confirmed it.
if (Test-Path (Join-Path $PSScriptRoot 'intel')) {
    $intelKey = 'HKLM:\SOFTWARE\INTEL\IGFX\D3D12'
    New-Item -Path $intelKey -Force | Out-Null
    New-ItemProperty -Path $intelKey -Name 'EnableTrinity' -PropertyType DWord -Value 2 -Force | Out-Null
}
# Remote Desktop and SSH, as the machine was made. The host puts each script on the disc with the
# machine's choice above it, and leaves out the script for one nobody chose.
foreach ($name in 'remote-desktop.ps1', 'ssh.ps1') {
    $script = Join-Path $PSScriptRoot $name
    if (Test-Path $script) { & $script | Out-File -Append (Join-Path $data 'remote-access.log') }
}
# virtio-win's serial driver, for the agent's own port, when the disc has it. A start sends it to a
# guest that has none, as serial-driver.ps1 does there.
$serialDriver = Join-Path $PSScriptRoot 'windows-serial-driver'
if (Test-Path (Join-Path $serialDriver 'vioser.inf')) {
    $serialFolder = Join-Path $data 'serial-driver'
    New-Item -ItemType Directory -Force $serialFolder | Out-Null
    Copy-Item (Join-Path $serialDriver '*') $serialFolder -Force
    pnputil.exe /add-driver (Join-Path $serialFolder 'vioser.inf') /install | Out-File (Join-Path $data 'serial-driver.log')
}
if (Get-ScheduledTask -TaskName 'gpupv-agent' -ErrorAction SilentlyContinue) {
    Start-ScheduledTask -TaskName 'gpupv-agent'
} else {
    Start-Service -Name 'GuesthouseAgent'
}
'setup done' | Out-File -Append $setupLog
