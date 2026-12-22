# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
# Usage: embedded in guesthouse-agent.ps1, called by tools_health after logon.
function Get-SessionHelper($name, $session) {
    $path = Join-Path $env:ProgramFiles "Guesthouse\$name.exe"
    if (!(Test-Path -LiteralPath $path -PathType Leaf)) { return 'missing' }
    $running = @(Get-Process -Name $name -ErrorAction SilentlyContinue |
        Where-Object { $_.SessionId -eq $session -and $_.Path -eq $path })
    if ($running.Count -eq 1) { return 'ready' }
    return 'installed'
}

function Get-DecoderState {
    $key = 'SOFTWARE\Classes\CLSID\{9D7A2F10-6B22-4C11-8810-5255584E5601}\InprocServer32'
    $folder = Join-Path $env:ProgramFiles 'Guesthouse\Graphics\Decoders'
    if (!(Test-Path -LiteralPath $folder -PathType Container)) { return 'missing' }
    foreach ($view in 'Registry64','Registry32') {
        $base = [Microsoft.Win32.RegistryKey]::OpenBaseKey('LocalMachine', $view)
        try {
            $entry = $base.OpenSubKey($key)
            if (!$entry) { return 'installed' }
            try { $path = $entry.GetValue('') } finally { $entry.Dispose() }
        } finally { $base.Dispose() }
        $dll = if ($view -eq 'Registry64') { 'ruxnmft.dll' } else { 'ruxnmft32.dll' }
        if (!$path -or (Split-Path -Parent $path) -ne $folder -or
            (Split-Path -Leaf $path) -notmatch ('^[a-f0-9]{64}-' + [regex]::Escape($dll) + '$') -or
            !(Test-Path -LiteralPath $path -PathType Leaf)) { return 'installed' }
    }
    return 'ready'
}

function Get-GuesthouseTools {
    $tools = @{ version = @(0,0,0,0); graphics = 'unknown'; clipboard = 'unknown'
        osmose = 'unknown'; decoder = 'unknown'; share = 'unknown'
        ssh = 'unknown'; rdp = 'unknown'; lean = 'unknown' }
    try {
        $raw = Get-RuxnDriverVersion
        if (!$raw) { $tools.graphics = 'missing' }
        elseif ($raw -match '^(\d{1,5})\.(\d{1,5})\.(\d{1,5})\.(\d{1,5})$') {
            $tools.version = @([uint16]$Matches[1],[uint16]$Matches[2],[uint16]$Matches[3],[uint16]$Matches[4])
            $tools.graphics = 'installed'
            if (Get-CimInstance Win32_VideoController -Filter 'ConfigManagerErrorCode=0' -ErrorAction Stop |
                Where-Object { $_.PNPDeviceID -like 'PCI\VEN_1AF4&DEV_10F1*' -and $_.DriverVersion -eq $raw }) {
                $tools.graphics = 'ready'
            }
        }
    } catch {}
    try {
        $session = [GhVioPort]::ActiveSession()
        $tools.clipboard = Get-SessionHelper 'guesthouse-clipboard' $session
        $tools.osmose = Get-SessionHelper 'GuesthouseOsmose' $session
        if (!(Get-Service WebClient -ErrorAction SilentlyContinue)) { $tools.share = 'missing' }
        elseif ($session -gt 0) { $tools.share = [GhVioPort]::ShareState($session) }
    } catch {}
    try { $tools.decoder = Get-DecoderState } catch {}
    foreach ($key in 'ssh','rdp') {
        try {
            $name = if ($key -eq 'ssh') { 'sshd' } else { 'TermService' }
            $service = Get-Service -Name $name -ErrorAction SilentlyContinue
            if (!$service) { $tools[$key] = 'missing'; continue }
            $tools[$key] = 'installed'
            if ($service.Status -ne 'Running') { continue }
            if ($key -eq 'rdp' -and (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Terminal Server').fDenyTSConnections -ne 0) { continue }
            $tools[$key] = 'ready'
        } catch {}
    }
    try {
        $last = Get-Content -LiteralPath 'C:\ProgramData\Guesthouse\lean-setup.log' -Tail 1 -ErrorAction Stop
        $tools.lean = if ($last -eq 'end 0') { 'ready' } else { 'installed' }
    } catch {}
    return @{ ok = $true; health = 1; tools = $tools }
}
