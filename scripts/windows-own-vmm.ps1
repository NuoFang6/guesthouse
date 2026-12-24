# What a machine on Guesthouse's own VMM needs in the installer: the VMM, its helpers, the TPM and the firmware, each
# with its licences. windows-setup.ps1 and windows-release.ps1 take this file in with
#   . (Join-Path $PSScriptRoot 'windows-own-vmm.ps1')
# Two parts of it come from other people's source, which isn't in this repository, and are built before, on a PC that
# has that source and its tools:
#   -Firmware FOLDER     what windows\firmware\build.ps1 left, with -Revocations
#   -TpmLibrary FOLDER   what windows\tpm\build.ps1 left
# Nothing here downloads anything: windows-parts.ps1 gets both as one published file. Every file of the two folders is
# checked against its SHA256SUMS first, and only then is anything built or copied. Both files' callers have Invoke-Native
# and Get-Sha256.

. (Join-Path $PSScriptRoot '..\windows\recipe.ps1')

# What an installer's build needs of the two folders.
$ownVmmFirmware = 'OVMF_CODE.fd', 'OVMF_VARS.fd', 'OVMF_VARS.secboot.fd', 'built-from.txt', 'licences/EDK2.txt',
    'licences/OpenSSL.txt', 'licences/secureboot_objects.txt'
$ownVmmTpm = 'guesthouse_tpm.lib', 'built-from.txt', 'licences/OpenSSL.txt', 'licences/TCG-TPM.txt'

# The commit of EDK2 that both have to be from.
function Get-Edk2Commit {
    . (Join-Path $PSScriptRoot '..\windows\edk2.ps1')
    $commit
}

# Whether the service starts the app's machines on the own VMM. That is one line of its source, and from then on an
# installer without these parts would have a switch that doesn't work.
function Test-OwnVmmOn {
    $file = Join-Path $PSScriptRoot '..\windows\host\src\windows\native_vmm.rs'
    $found = [regex]::Matches((Get-Content -Raw -LiteralPath $file), '(?m)^const MAY_START: bool = (true|false);')
    if ($found.Count -ne 1) { throw "$file doesn't say once whether MAY_START is on." }
    $found[0].Groups[1].Value -eq 'true'
}

# The files of a build and their SHA-256, by name, once each is what the build's SHA256SUMS says.
function Read-BuiltFolder([string]$Folder, [string[]]$Needed) {
    $list = Join-Path $Folder 'SHA256SUMS'
    if (-not (Test-Path -LiteralPath $list -PathType Leaf)) { throw "$Folder has no SHA256SUMS, so it isn't a finished build." }
    $sums = @{}
    foreach ($line in @(Get-Content -LiteralPath $list | Where-Object { $_ })) {
        if ($line -notmatch '^([0-9a-f]{64})  ([A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)*)$' -or $line -match '(^|[ /])\.\.(/|$)') {
            throw "$list has a line that isn't a SHA-256 and a file of that folder: $line"
        }
        $sums[$Matches[2]] = $Matches[1]
    }
    foreach ($name in $Needed) {
        if (-not $sums.ContainsKey($name)) { throw "$list doesn't name $name." }
    }
    foreach ($name in $sums.Keys) {
        $file = Join-Path $Folder $name
        if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "$Folder has no $name, which its SHA256SUMS names." }
        $is = Get-Sha256 $file
        if ($is -ne $sums[$name]) { throw "$file has SHA-256 $is, and SHA256SUMS says $($sums[$name])." }
    }
    $sums
}

function Get-Sha256OfBytes([byte[]]$Bytes) {
    [System.BitConverter]::ToString([System.Security.Cryptography.SHA256]::Create().ComputeHash($Bytes)).Replace('-', '').ToLowerInvariant()
}

# By what a build says it was built, in the text of its built-from.txt.
function Get-BuiltBy([string]$About) {
    $found = [regex]::Match($About, '(?m)^Built by: ([0-9a-f]{64})\r?$')
    if ($found.Success) { $found.Groups[1].Value }
}

# Stops if a private key is in $File, in one of the forms that programs keep them in. It sees no key that is
# compressed or encrypted, and none that is only a number. Programs that write keys have the beginnings of these forms
# in them without a key, so what comes after one has to look drawn at random: no zeros in a row, no words, and not
# the form's own next part.
function Assert-NoPrivateKey([string]$File) {
    if ($File -match '\.(pfx|p12|pem|key|pvk|snk|ppk)$') { throw "$File is called as a private key is. Nothing like it is published." }
    $text = [System.Text.Encoding]::GetEncoding(28591).GetString([System.IO.File]::ReadAllBytes($File))
    $random = '(?![\s\S]{0,29}\x00{3})(?![\s\S]{0,20}[\x20-\x7E]{12})[\s\S]{32}'
    $kinds = [ordered]@{
        'PEM'            = '-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY-----(?:\r?\n|\\n)(?:[A-Za-z0-9+/=]{16}|Proc-Type)'
        'PuTTY'          = 'PuTTY-User-Key-File-\d: '
        # Also within PKCS #8.
        'RSA'            = "\x30\x82[\s\S]{2}\x02\x01\x00\x02(?:\x81[\x81\xC1]|\x82[\x01-\x04][\x01\x81])\x00[\x80-\xFF]$random"
        'EC'             = "\x30(?:[\x25-\x7F]|\x81[\x80-\xFF])\x02\x01\x01\x04[\x20\x30\x42](?!\xA1[\x44\x64]\x03|\xA0[\x05-\x0B]\x06)$random"
        'Ed25519'        = "\x02\x01[\x00\x01]\x30\x05\x06\x03\x2B\x65[\x6E-\x71]\x04[\x22\x30\x3A\x3B]\x04[\x20\x2E\x38\x39](?!\x81[\x21\x3A]\x00)$random"
        'PKCS #12'       = '\x30\x82[\s\S]{2}\x02\x01\x03\x30(?:\x82[\s\S]{2}|\x80)\x06\x09\x2A\x86\x48\x86\xF7\x0D\x01\x07'
        "Windows' (RSA)" = 'RSA[23]\x00[\x04\x06\x08\x0C\x10]\x00\x00(?:[\x01-\x08]\x00\x00\x00|\x01\x00\x01\x00)'
        "Windows' (EC)"  = 'EC[SK][246](?:\x20|\x30|\x42)\x00\x00\x00'
    }
    foreach ($kind in $kinds.Keys) {
        $found = [regex]::Match($text, $kinds[$kind], 'CultureInvariant')
        if ($found.Success) { throw "$File has what looks like a private key in it, $kind, at byte $($found.Index). It isn't published." }
    }
}

# Checks both folders, and gives what Add-OwnVmm copies from. A firmware that isn't for a release is refused, and so is
# a build by other scripts than this checkout's. -Unmarked lets a firmware through that doesn't say by which it is.
function Read-OwnVmmPart([string]$Firmware, [string]$TpmLibrary, [switch]$Unmarked) {
    if (-not $Firmware -or -not $TpmLibrary) { throw "Guesthouse's own VMM needs both -Firmware FOLDER and -TpmLibrary FOLDER." }
    $commit = Get-Edk2Commit
    $ofFirmware = Read-BuiltFolder $Firmware $ownVmmFirmware
    $ofTpm = Read-BuiltFolder $TpmLibrary $ownVmmTpm

    $about = Get-Content -Raw -LiteralPath (Join-Path $Firmware 'built-from.txt')
    foreach ($needs in @(
            @("commit $commit", "is from another commit of EDK2 than windows\edk2.ps1 names, $commit"),
            @('RELEASE build', "isn't a RELEASE build"),
            @('SECURE_BOOT_ENABLE=TRUE', 'has no Secure Boot'),
            @('QEMU_PV_VARS=TRUE', 'keeps its variables where the guest can write them'),
            @("Revoked programs: Microsoft's", "has no list of revoked programs, so known bad boot loaders start. Build it with -Revocations"))) {
        if (-not $about.Contains($needs[0])) { throw "The firmware in $Firmware $($needs[1])." }
    }
    $by = Get-BuiltBy $about
    if (-not $by -and -not $Unmarked) { throw "The firmware in $Firmware doesn't say by what it was built. Build it again with windows\firmware\build.ps1." }
    if ($by -and $by -ne (Get-FirmwareRecipe)) { throw "The firmware in $Firmware is by another windows\firmware than this checkout has. Build it again." }
    $about = Get-Content -Raw -LiteralPath (Join-Path $TpmLibrary 'built-from.txt')
    if (-not $about.Contains("commit $commit")) {
        throw "The TPM in $TpmLibrary is from another commit of EDK2 than windows\edk2.ps1 names, $commit."
    }
    if ((Get-BuiltBy $about) -ne (Get-TpmRecipe)) { throw "The TPM in $TpmLibrary is by another windows\tpm than this checkout has. Build it again." }
    # Both have OpenSSL, of the same commit, so one copy of its licence goes for both.
    if ($ofFirmware['licences/OpenSSL.txt'] -ne $ofTpm['licences/OpenSSL.txt']) {
        throw "$Firmware and $TpmLibrary have different licences of OpenSSL."
    }
    @{ Firmware = $Firmware; FirmwareSums = $ofFirmware; TpmLibrary = $TpmLibrary; TpmSums = $ofTpm }
}

# Builds the programs, and stops if the TPM's lacks one of the compiler's protections.
function Build-OwnVmm($Parts, [string]$Release) {
    Invoke-Native "the own VMM's build" { cargo build --release --locked -p guesthouse-vmm -p guesthouse-kosm-bus-host -p guesthouse-folders }
    $before = $env:GUESTHOUSE_TPM_LIB
    $env:GUESTHOUSE_TPM_LIB = (Resolve-Path -LiteralPath $Parts.TpmLibrary).ProviderPath
    try {
        Invoke-Native "the TPM's build" { cargo build --release --locked -p guesthouse-tpm-program }
    } finally {
        if ($before) { $env:GUESTHOUSE_TPM_LIB = $before } else { Remove-Item Env:GUESTHOUSE_TPM_LIB }
    }
    # In a process of its own, as it takes the compiler's environment in.
    Invoke-Native "the check of the TPM's program" {
        powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot '..\windows\tpm\check.ps1') -Program (Join-Path $Release 'guesthouse-tpm.exe')
    }
}

# Copies a file of a build, and stops if the copy isn't what was checked.
function Copy-Built([string]$Folder, $Sums, [string]$Name, [string]$To) {
    Copy-Item -LiteralPath (Join-Path $Folder $Name) $To
    # The installed files are ours to replace and to delete.
    Set-ItemProperty -LiteralPath $To -Name IsReadOnly -Value $false
    if ((Get-Sha256 $To) -ne $Sums[$Name]) { throw "$Name of $Folder has changed since it was checked." }
}

# Puts all of it where the service looks for it: the programs beside its own, and the firmware in a folder there.
function Add-OwnVmm($Parts, [string]$Release, [string]$Payload) {
    foreach ($exe in 'guesthouse-vmm.exe', 'guesthouse-kosm-helper.exe', 'guesthouse-camera-helper.exe', 'guesthouse-tpm.exe',
        'guesthouse-folders.exe') {
        Copy-Item -LiteralPath (Join-Path $Release $exe) $Payload
    }
    $firmware = Join-Path $Payload 'firmware'
    $licences = Join-Path $Payload 'licences'
    New-Item -ItemType Directory -Force $firmware, $licences | Out-Null
    foreach ($name in 'OVMF_CODE.fd', 'OVMF_VARS.fd', 'OVMF_VARS.secboot.fd', 'built-from.txt') {
        Copy-Built $Parts.Firmware $Parts.FirmwareSums $name (Join-Path $firmware $name)
    }
    foreach ($name in 'EDK2.txt', 'OpenSSL.txt', 'secureboot_objects.txt') {
        Copy-Built $Parts.Firmware $Parts.FirmwareSums "licences/$name" (Join-Path $licences $name)
    }
    Copy-Built $Parts.TpmLibrary $Parts.TpmSums 'licences/TCG-TPM.txt' (Join-Path $licences 'TCG-TPM.txt')
    # Of what was built elsewhere. The programs aren't in it, as signing them changes them.
    $sums = foreach ($name in $ownVmmFirmware) { "$($Parts.FirmwareSums[$name])  $(if ($name -like 'licences/*') { '../' })$name" }
    $sums = @($sums) + "$($Parts.TpmSums['licences/TCG-TPM.txt'])  ../licences/TCG-TPM.txt"
    [System.IO.File]::WriteAllText((Join-Path $firmware 'SHA256SUMS'), ($sums -join "`n") + "`n")
    $lines = @(
        '',
        "## The firmware and the TPM of Guesthouse's own VMM in this installer",
        '',
        "``firmware\`` is the firmware that a machine on Guesthouse's own VMM starts from, OVMF of [EDK2](https://github.com/tianocore/edk2), which ``windows/firmware/build.ps1`` built. ``firmware\built-from.txt`` says from which commit and how. It is under ``licences\EDK2.txt``, with a part of OpenSSL under ``licences\OpenSSL.txt``. ``OVMF_VARS.secboot.fd`` also has Microsoft's list of revoked programs in it, under ``licences\secureboot_objects.txt``.",
        '',
        "``guesthouse-tpm.exe`` is such a machine's TPM. It is the reference TPM of the Trusted Computing Group, under ``licences\TCG-TPM.txt``, which grants no patents, with a part of OpenSSL, under ``licences\OpenSSL.txt``. ``windows/tpm/build.ps1`` says what is changed in it."
    )
    Add-Content -Path (Join-Path $Payload 'THIRD-PARTY.md') -Value $lines -Encoding UTF8
    $bytes = (Get-ChildItem -File -Recurse -LiteralPath $firmware, $licences | Measure-Object -Sum Length).Sum
    foreach ($exe in 'guesthouse-vmm.exe', 'guesthouse-kosm-helper.exe', 'guesthouse-camera-helper.exe', 'guesthouse-tpm.exe',
        'guesthouse-folders.exe') {
        $bytes += (Get-Item -LiteralPath (Join-Path $Payload $exe)).Length
    }
    Write-Output ("Guesthouse's own VMM is in it, with its firmware from {0} and its TPM from {1}: {2:N1} MB before packing." -f $Parts.Firmware, $Parts.TpmLibrary, ($bytes / 1MB))
}

# Stops unless the finished installer has all of $Payload and nothing else, with every file that the service asks for
# before it starts a machine on the own VMM, and the firmware and the licences that were checked before. $Reader is
# guesthouse-setup.exe itself, which only reads the installer.
function Assert-OwnVmmPacked([string]$Reader, [string]$Setup, [string]$Payload, [string]$Report) {
    # A windowed program: started this way so that it is waited for.
    $p = Start-Process -FilePath $Reader -ArgumentList @('--check', "`"$Setup`"") -NoNewWindow -Wait -PassThru -RedirectStandardOutput $Report
    if ($p.ExitCode -ne 0) { throw "$Setup can't be read back: $(Get-Content -Raw -LiteralPath $Report)" }
    $packed = @{}
    foreach ($line in Get-Content -LiteralPath $Report -Encoding UTF8) {
        if ($line -match '^  ([0-9a-f]{64})  (.+)$') { $packed[$Matches[2].Replace('/', '\')] = $Matches[1] }
    }
    $Payload = (Resolve-Path -LiteralPath $Payload).ProviderPath.TrimEnd('\')
    $files = @(Get-ChildItem -File -Recurse -Force -LiteralPath $Payload | ForEach-Object { $_.FullName.Substring($Payload.Length + 1) })
    foreach ($name in $files) {
        if (-not $packed.ContainsKey($name)) { throw "$Setup has no $name." }
        if ($packed[$name] -ne (Get-Sha256 (Join-Path $Payload $name))) { throw "$Setup has another $name than $Payload." }
    }
    if ($packed.Count -ne $files.Count) { throw "$Setup has $($packed.Count) files, and $Payload has $($files.Count)." }
    # The installer has the same files as this folder now, so what the service finds in it is what it finds once installed.
    Invoke-Native "the service's own check of the VMM's parts" {
        cargo run --quiet --release --locked -p guesthouse-host-windows --example own_vmm_parts -- $Payload
    }
    $sums = Join-Path $Payload 'firmware\SHA256SUMS'
    $named = @(Get-Content -LiteralPath $sums | Where-Object { $_ })
    foreach ($name in $ownVmmFirmware + 'licences/TCG-TPM.txt') {
        $as = if ($name -like 'licences/*') { "../$name" } else { $name }
        $at = if ($name -like 'licences/*') { $name.Replace('/', '\') } else { "firmware\$name" }
        if ($named -cnotcontains "$($packed[$at])  $as") { throw "$at in $Setup isn't what $sums says." }
    }
    Write-Output "$Setup has all that a machine on Guesthouse's own VMM needs."
}
