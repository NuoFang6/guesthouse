# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
# Usage: guesthouse-logon.ps1 [-Keep] during unattended setup. The Mac prepends
# parameters and logon-secret.ps1. Only the protected copy runs with -FinishSid.
$ErrorActionPreference = 'Stop'
$key = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
$task = 'GuesthouseFinishLogon'
function Stop-SetupLogon {
    Set-ItemProperty -LiteralPath $key -Name AutoAdminLogon -Value '0' -Type String
    foreach ($name in 'DefaultPassword','AutoLogonCount','DefaultUserName','DefaultDomainName','ForceAutoLogon') {
        if ((Get-Item -LiteralPath $key).GetValueNames() -contains $name) {
            Remove-ItemProperty -LiteralPath $key -Name $name
        }
    }
    if (!(Save-LogonSecret -Clear)) { throw 'Cannot clear the setup sign-in secret.' }
}

if ($FinishSid) {
    if (!$Keep) {
        # The unelevated desktop script removes its Run value after the required
        # first-start marker. Read names only. Clean up even if the desktop fails.
        $run = "Registry::HKEY_USERS\$FinishSid\Software\Microsoft\Windows\CurrentVersion\Run"
        try {
            for ($n = 0; $n -lt 150; $n++) {
                $entry = Get-Item -LiteralPath $run -ErrorAction SilentlyContinue
                if ($entry -and $entry.GetValueNames() -notcontains 'GuesthouseFirstStart') { break }
                Start-Sleep -Seconds 1
            }
        } finally { Stop-SetupLogon }
    }
    $answer = Join-Path $env:windir 'Panther\unattend.xml'
    if (Test-Path -LiteralPath $answer -PathType Leaf) {
        $setup = Get-ItemProperty -LiteralPath 'HKLM:\SYSTEM\Setup'
        if ($setup.SystemSetupInProgress -ne 0 -or $setup.OOBEInProgress -ne 0) { exit 1 }
        Remove-Item -LiteralPath $answer -Force
    }
    Unregister-ScheduledTask -TaskName $task -Confirm:$false
    Remove-Item -LiteralPath $PSCommandPath -Force
    exit 0
}

try {
    # Limit the remaining automatic logons even if setup stops before reboot.
    Set-ItemProperty -LiteralPath $key -Name AutoLogonCount -Value 1 -Type DWord
    if ((Move-LeftPassword $key) -eq 'refused') { throw 'Cannot protect the setup password.' }
    $user = [Security.Principal.WindowsIdentity]::GetCurrent()
    $root = Join-Path $env:ProgramFiles 'Guesthouse'
    New-Item -ItemType Directory -Path $root -Force | Out-Null
    $path = Join-Path $root 'guesthouse-logon.ps1'
    foreach ($item in $root,$path) {
        if ((Test-Path -LiteralPath $item) -and ((Get-Item -LiteralPath $item -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw 'Cannot install sign-in cleanup in a redirected path.'
        }
    }
    Copy-Item -LiteralPath $PSCommandPath -Destination $path -Force
    $arguments = '-NoProfile -NonInteractive -ExecutionPolicy Bypass -File "{0}" -FinishSid {1}' -f $path,$user.User.Value
    if ($Keep) { $arguments += ' -Keep' }
    $action = New-ScheduledTaskAction -Execute "$PSHOME\powershell.exe" -Argument $arguments
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $user.Name
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    Register-ScheduledTask -TaskName $task -Action $action -Trigger $trigger -Settings $settings -User SYSTEM -Force | Out-Null
    if ($Keep) { Remove-ItemProperty -LiteralPath $key -Name AutoLogonCount }
} catch {
    Stop-SetupLogon
    exit 1
}
