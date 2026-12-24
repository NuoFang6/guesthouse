# What a machine on Guesthouse's own VMM needs in the installer: the VMM, its helpers, the TPM and the firmware, each
# with its licences. windows-setup.ps1 and windows-release.ps1 take this file in with
#   . (Join-Path $PSScriptRoot 'windows-own-vmm.ps1')
# Two parts of it come from other people's source, which isn't in this repository, and are built before, on a PC that
# has that source and its tools:
#   -Firmware FOLDER     what windows\firmware\build.ps1 left, with -Revocations
#   -TpmLibrary FOLDER   what windows\tpm\build.ps1 left
# Nothing here downloads anything. Every file of the two folders is checked against its SHA256SUMS first, and only
# then is anything built or copied. Both files' callers have Invoke-Native and Get-Sha256.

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

# Checks both folders, and gives what Add-OwnVmm copies from. A firmware that isn't for a release is refused.
function Read-OwnVmmPart([string]$Firmware, [string]$TpmLibrary) {
    if (-not $Firmware -or -not $TpmLibrary) { throw "Guesthouse's own VMM needs both -Firmware FOLDER and -TpmLibrary FOLDER." }
    $commit = Get-Edk2Commit
    $ofFirmware = Read-BuiltFolder $Firmware @('OVMF_CODE.fd', 'OVMF_VARS.fd', 'OVMF_VARS.secboot.fd', 'built-from.txt',
        'licences/EDK2.txt', 'licences/OpenSSL.txt', 'licences/secureboot_objects.txt')
    $ofTpm = Read-BuiltFolder $TpmLibrary @('guesthouse_tpm.lib', 'built-from.txt', 'licences/TCG-TPM.txt', 'licences/OpenSSL.txt')

    $about = Get-Content -Raw -LiteralPath (Join-Path $Firmware 'built-from.txt')
    foreach ($needs in @(
            @("commit $commit", "is from another commit of EDK2 than windows\edk2.ps1 names, $commit"),
            @('RELEASE build', "isn't a RELEASE build"),
            @('SECURE_BOOT_ENABLE=TRUE', 'has no Secure Boot'),
            @('QEMU_PV_VARS=TRUE', 'keeps its variables where the guest can write them'),
            @("Revoked programs: Microsoft's", "has no list of revoked programs, so known bad boot loaders start. Build it with -Revocations"))) {
        if (-not $about.Contains($needs[0])) { throw "The firmware in $Firmware $($needs[1])." }
    }
    if (-not (Get-Content -Raw -LiteralPath (Join-Path $TpmLibrary 'built-from.txt')).Contains("commit $commit")) {
        throw "The TPM in $TpmLibrary is from another commit of EDK2 than windows\edk2.ps1 names, $commit."
    }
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
