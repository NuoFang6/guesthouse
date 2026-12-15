# SPDX-License-Identifier: GPL-2.0-or-later
# Usage: media.ps1 install|uninstall from the elevated Guesthouse Graphics setup.
param([Parameter(Mandatory)][ValidateSet('install','uninstall')][string]$Verb)
$ErrorActionPreference = 'Stop'
$root = Join-Path $PSScriptRoot 'media'
# The setup engine removes unlisted files in media before it runs setup.ps1.
# Keep the registered DLLs beside it so an update can still roll back.
$active = Join-Path $PSScriptRoot 'Decoders'
$key = 'SOFTWARE\Classes\CLSID\{9D7A2F10-6B22-4C11-8810-5255584E5601}\InprocServer32'
$servers = @(
    @{ Name = 'ruxnmft.dll'; View = 'Registry64'; System = 'System32' }
    @{ Name = 'ruxnmft32.dll'; View = 'Registry32'; System = 'SysWOW64' }
)

function Get-Server($server) {
    $base = [Microsoft.Win32.RegistryKey]::OpenBaseKey('LocalMachine', $server.View)
    try {
        $entry = $base.OpenSubKey($key)
        if ($entry) {
            try { return $entry.GetValue('') } finally { $entry.Dispose() }
        }
    } finally { $base.Dispose() }
}

function Set-Server($server, [string]$path, [switch]$Remove) {
    if ((Get-AuthenticodeSignature -LiteralPath $path).Status -ne 'Valid') {
        throw "Windows cannot verify the decoder at $path"
    }
    $tool = Join-Path $env:SystemRoot ($server.System + '\regsvr32.exe')
    $options = if ($Remove) { '/s /u' } else { '/s' }
    $process = Start-Process -FilePath $tool -ArgumentList "$options ""$path""" -PassThru -Wait
    if ($process.ExitCode -ne 0) { throw "Decoder registration failed for $path ($($process.ExitCode))" }
    $current = Get-Server $server
    if (($Remove -and $current) -or (!$Remove -and $current -ne $path)) {
        throw "Unexpected decoder registration in $($server.View)"
    }
}

# The setup program replaces the payload on update. Running players can keep their
# old copy open until they exit. The uninstaller removes the whole Graphics folder.
foreach ($server in $servers) {
    $old = Get-Server $server
    if ($old -and ((Split-Path -Parent $old) -ne $active -or
                   (Split-Path -Leaf $old) -notmatch '^[A-F0-9]{64}-ruxnmft(32)?\.dll$')) {
        if ($Verb -eq 'uninstall') { $server.Previous = $null; continue }
        throw "Another installation owns the decoder in $($server.View)"
    }
    $server.Previous = $old
    if ($Verb -eq 'uninstall') {
        # Check both owners before mutating either registry view.
        if ($old -and (!(Test-Path -LiteralPath $old -PathType Leaf) -or
            (Get-AuthenticodeSignature -LiteralPath $old).Status -ne 'Valid')) {
            throw "Repair Guesthouse Graphics before removing the decoder at $old"
        }
        continue
    }
    $source = Join-Path $root $server.Name
    if ((Get-AuthenticodeSignature -LiteralPath $source).Status -ne 'Valid') {
        throw "Decoder verification failed for $source"
    }
    $digest = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash
    $server.Next = Join-Path $active ($digest + '-' + $server.Name)
    New-Item -ItemType Directory -Force -Path $active | Out-Null
    # Repair damaged copies without replacing an intact DLL held by a running player.
    if (!(Test-Path -LiteralPath $server.Next -PathType Leaf) -or
        (Get-FileHash -LiteralPath $server.Next -Algorithm SHA256).Hash -ne $digest) {
        Copy-Item -LiteralPath $source -Destination $server.Next -Force
    }
    if ((Get-FileHash -LiteralPath $server.Next -Algorithm SHA256).Hash -ne $digest -or
        (Get-AuthenticodeSignature -LiteralPath $server.Next).Status -ne 'Valid') {
        throw "Decoder verification failed for $source"
    }
}
$attempted = @()
try {
    foreach ($server in $servers) {
        if ($Verb -eq 'uninstall' -and !$server.Previous) { continue }
        $attempted = @($server) + $attempted
        if ($Verb -eq 'uninstall') { Set-Server $server $server.Previous -Remove }
        else { Set-Server $server $server.Next }
    }
} catch {
    $failure = $_
    $errors = @()
    foreach ($server in $attempted) {
        try {
            if ($server.Previous) { Set-Server $server $server.Previous }
            elseif ((Get-Server $server) -eq $server.Next) { Set-Server $server $server.Next -Remove }
        } catch { $errors += "$($server.View) $_" }
    }
    if ($errors.Count) { throw "$failure. Decoder rollback failed. $($errors -join ', ')" }
    throw $failure
}
if ($Verb -eq 'uninstall') { return }
foreach ($file in Get-ChildItem -LiteralPath $active -File) {
    if ($file.Name -match '^[A-F0-9]{64}-ruxnmft(32)?\.dll$' -and $file.FullName -notin $servers.Next) {
        Remove-Item -LiteralPath $file.FullName -ErrorAction SilentlyContinue
    }
}
