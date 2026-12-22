# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
# Usage: first action of the limited Guesthouse Osmose logon task.
# Retire only plain links to the old Desktop helper, in this user's Startup.
# Never resolve user shortcuts in the elevated installer or run a target here.
$ErrorActionPreference = 'Stop'
try {
    $user = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
    if ($user.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { exit 0 }
    $startup = [Environment]::GetFolderPath('Startup')
    $desktop = [Environment]::GetFolderPath('DesktopDirectory')
    if (!$startup -or !$desktop) { exit 0 }
    $targets = @((Join-Path $desktop 'GuesthouseOsmose.exe'), (Join-Path $desktop 'GuesthouseAppWindows.exe'))
    $session = [Diagnostics.Process]::GetCurrentProcess().SessionId
    $shell = New-Object -ComObject WScript.Shell
    foreach ($file in Get-ChildItem -LiteralPath $startup -Filter '*.lnk' -File) {
        if ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) { continue }
        try {
            $link = $shell.CreateShortcut($file.FullName)
            $target = $link.TargetPath
            if ($link.Arguments -or $target -notin $targets) { continue }
            $backup = Join-Path $env:LOCALAPPDATA 'Guesthouse\Previous Startup'
            [void][IO.Directory]::CreateDirectory($backup)
            $saved = Join-Path $backup $file.Name
            if (Test-Path -LiteralPath $saved) { $saved = Join-Path $backup (([Guid]::NewGuid().ToString()) + '.lnk') }
            [IO.File]::Move($file.FullName, $saved)
            # Explorer may have opened the old copy before the task started.
            foreach ($old in @(Get-Process -Name GuesthouseOsmose,GuesthouseAppWindows -ErrorAction SilentlyContinue)) {
                if ($old.SessionId -eq $session -and $old.Path -eq $target) {
                    $old.Kill()
                    [void]$old.WaitForExit(2000)
                }
            }
        } catch { continue }
    }
} catch {}
# A missing or unreadable shortcut never prevents the managed task's next action.
exit 0
