# Sent by the host through the agent after helper-stop.ps1, whose $helperName and $helperDeadline it
# goes on with: starts that viewer's helper in the user's session, as that user, with a new key, which
# only it and the agent have (session.ps1's Start-ViewerHelper). The helpers are Guesthouse's own
# program, guesthouse-guest.exe viewer NAME, which the session's helper runs where it is asked for the
# script of that name in Guesthouse's folder; no such script is there, and the host sends none.
#
# A guest whose tools the host couldn't bring up to date has a session's helper from before, which
# would run that script: it says so, and the host says to update Guesthouse Tools, which each start
# tries. Once the program serves, what the hosts sent for the helpers before goes.
#
# The files' and the app windows' helpers listen for the host on a port of their own, which Windows'
# Windows Firewall restricts access to the host end of the user-mode link, and the host receives
# their key. They run with the user's ordinary rights: a program the user starts from the app then has
# no more rights than one started from the Start menu. What needs an administrator, the driver's
# modes, the agent does for the window size's (window-size-ask.ps1). In a scope of its own, as the
# agent runs this among its own names.
& {
    $program = Join-Path $env:ProgramFiles 'Guesthouse'
    $helpers = @{
        'clipboard'   = @{ Port = 8766 }
        'files'       = @{ Port = 8767; Rule = 'gpupv-files' }
        'window-size' = @{ Port = 8768 }
        'app-windows' = @{ Port = 8769; Rule = 'gpupv-app-windows' }
    }
    $helper = $helpers[$helperName]
    if (-not $helper) { "not started: no helper $helperName"; return }

    # The session's helper is this program when Windows starts the copy of it guest-tools.ps1 made,
    # named for its bytes.
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $program 'guesthouse-guest.exe') -ErrorAction SilentlyContinue).Hash
    $runs = (Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Run' -Name GuesthouseSession -ErrorAction SilentlyContinue).GuesthouseSession
    if (-not $hash -or $runs -ne ('"{0}"' -f (Join-Path $program ('guesthouse-session-{0}.exe' -f $hash.Substring(0, 12).ToLowerInvariant())))) {
        'not available: update Guesthouse Tools'
        return
    }
    foreach ($sent in 'clipboard.ps1', 'files.ps1', 'window-size.ps1', 'app-windows.ps1', 'app-windows.cs', 'idle-input.ps1', 'helper-proof.cs') {
        Remove-Item -LiteralPath (Join-Path $program $sent) -Force -ErrorAction SilentlyContinue
    }

    . (Join-Path $program 'session.ps1')
    if ($helper.Rule -and -not (Get-NetFirewallRule -DisplayName $helper.Rule -ErrorAction SilentlyContinue)) {
        New-NetFirewallRule -DisplayName $helper.Rule -Direction Inbound -Protocol TCP -LocalPort $helper.Port -RemoteAddress 10.0.2.2 -Action Allow | Out-Null
    }
    # The app windows helper ends itself when it finds this file (helper-stop.ps1), and runs as the
    # user, who can't delete it once guest-rights.ps1 has locked the folder down.
    if ($helperName -eq 'app-windows') { Remove-Item -LiteralPath 'C:\ProgramData\Guesthouse\app-windows.quit' -Force -ErrorAction SilentlyContinue }
    Start-ViewerHelper -Name $helperName -Port $helper.Port -Deadline $helperDeadline -Tell:([bool]$helper.Rule)
}
