# SPDX-License-Identifier: MIT
# Only for a disposable Windows ARM64 clone already in test-signing mode.
# Prepare a signed copy of its display driver package. Leave installation
# and reboot to the operator.
#Requires -RunAsAdministrator
$ErrorActionPreference = 'Stop'
$driver = @(Get-CimInstance Win32_PnPSignedDriver | Where-Object {
    $_.DeviceID -like 'PCI\VEN_1AF4&DEV_10F1*' -and $_.DeviceClass -eq 'DISPLAY'
})
if ($driver.Count -ne 1 -or $driver[0].InfName -notmatch '^oem\d+\.inf$') {
    throw 'Expected one installed Kosmodrom display driver.'
}
$export = Join-Path $PSScriptRoot 'original'
$package = Join-Path $PSScriptRoot 'driver'
$changed = 'ruxnwddm.sys', 'ruxnumd.dll', 'ruxnumd32.dll'
foreach ($name in $changed) {
    if (!(Test-Path -LiteralPath (Join-Path $PSScriptRoot $name) -PathType Leaf)) { throw "Missing $name" }
}
New-Item -ItemType Directory -Path $export, $package | Out-Null
& pnputil.exe /export-driver ($driver[0].InfName) $export
if ($LASTEXITCODE) { throw "Export failed with $LASTEXITCODE" }
$inf = @(Get-ChildItem -LiteralPath $export -Recurse -Filter 'ruxnwddm-full.inf')
if ($inf.Count -ne 1) { throw 'Expected one ruxnwddm-full.inf in the exported driver.' }
Copy-Item -Path (Join-Path $inf[0].DirectoryName '*') -Destination $package -Recurse
# PnP skips a replacement with the same date and version. Keep the
# exported INF's date and encoding and raise only the clone's revision.
$path = Join-Path $package 'ruxnwddm-full.inf'
$reader = [IO.StreamReader]::new($path, [Text.Encoding]::Default, $true)
try {
    $text = $reader.ReadToEnd()
    $encoding = $reader.CurrentEncoding
} finally {
    $reader.Dispose()
}
$revision = [regex]::Matches($text, '(?im)^[ \t]*DriverVer[ \t]*=[^,\r\n]+,[ \t]*\d+\.\d+\.\d+\.(\d+)\b')
if ($revision.Count -ne 1) { throw 'Expected a four-part DriverVer in the package.' }
$part = $revision[0].Groups[1]
$next = 1 + [int]$part.Value
if ($next -gt 65535) { throw 'No higher test revision available.' }
$text = $text.Remove($part.Index, $part.Length).Insert($part.Index, [string]$next)
[IO.File]::WriteAllText($path, $text, $encoding)
Write-Output "Prepared clone revision $next"
$catalog = Join-Path $package 'ruxnwddm-full.cat'
if (Test-Path -LiteralPath $catalog) { Remove-Item -LiteralPath $catalog -Force }
foreach ($name in $changed) {
    $out = Join-Path $package $name
    if (!(Test-Path -LiteralPath $out -PathType Leaf)) { throw "Package does not contain $name" }
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot $name) -Destination $out -Force
}

$signer = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=Kosmodrom DXVA clone test' `
    -CertStoreLocation Cert:\LocalMachine\My -KeyExportPolicy NonExportable -HashAlgorithm SHA256 `
    -NotAfter (Get-Date).AddDays(7)
$cert = Join-Path $PSScriptRoot 'clone-test.cer'
Export-Certificate -Cert $signer -FilePath $cert | Out-Null
foreach ($store in 'Root', 'TrustedPublisher') {
    Import-Certificate -FilePath $cert -CertStoreLocation "Cert:\LocalMachine\$store" | Out-Null
}
function Set-TestSignature {
    param([string]$Path)
    $signature = Set-AuthenticodeSignature -FilePath $Path -Certificate $signer -HashAlgorithm SHA256
    if ($signature.Status -ne 'Valid') { throw "$Path failed signature validation. $($signature.StatusMessage)" }
}
foreach ($name in $changed) { Set-TestSignature (Join-Path $package $name) }
New-FileCatalog -Path $package -CatalogFilePath $catalog -CatalogVersion 2.0 | Out-Null
Set-TestSignature $catalog
Write-Output "Prepared $package with temporary certificate $($signer.Thumbprint)"
