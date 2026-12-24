# The parts of Guesthouse's own VMM on their way into a release, on made-up builds: the one file with them, its pin,
# getting it, and everything that has to stop a release:
#   powershell -ExecutionPolicy Bypass -File tests\windows\own-vmm-parts.ps1
# It downloads nothing and builds nothing, and works in a new folder in Temp, which it takes away again.
$ErrorActionPreference = 'Stop'
$root = Split-Path (Split-Path $PSScriptRoot)

function Invoke-Native([string]$What, [scriptblock]$Command) {
    & $Command
    if ($LASTEXITCODE -ne 0) { throw "$What failed ($LASTEXITCODE)" }
}

function Get-Sha256([string]$Path) { (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant() }

. (Join-Path $root 'scripts\windows-own-vmm.ps1')
. (Join-Path $root 'scripts\windows-parts-file.ps1')

$script:failed = 0
function Test-That([string]$What, [scriptblock]$Holds) {
    try { $why = if (& $Holds) { '' } else { "it doesn't" } } catch { $why = "$_" }
    if ($why) { $script:failed++; Write-Output "FAILED  $What`: $why" } else { Write-Output "ok      $What" }
}
function Test-Refused([string]$What, [string]$Because, [scriptblock]$Try) {
    try { & $Try | Out-Null; $why = "it isn't" } catch { $why = if ("$_" -like "*$Because*") { '' } else { "for another reason: $_" } }
    if ($why) { $script:failed++; Write-Output "FAILED  refused: $What`: $why" } else { Write-Output "ok      refused: $What" }
}

$work = Join-Path ([System.IO.Path]::GetTempPath()) "guesthouse-parts-test-$([guid]::NewGuid())"
New-Item -ItemType Directory $work | Out-Null

function New-Folder([string]$Name) { (New-Item -ItemType Directory -Force (Join-Path $work $Name)).FullName }
function Set-Text([string]$Folder, [string]$Name, [string]$Text) {
    $file = Join-Path $Folder $Name
    New-Item -ItemType Directory -Force (Split-Path $file) | Out-Null
    [System.IO.File]::WriteAllText($file, $Text)
}
# As both build scripts write it.
function Write-Sums([string]$Folder) {
    $lines = Get-ChildItem -File -Recurse -LiteralPath $Folder | Where-Object Name -ne 'SHA256SUMS' | Sort-Object FullName |
        ForEach-Object { "$(Get-Sha256 $_.FullName)  $($_.FullName.Substring($Folder.Length + 1).Replace('\', '/'))" }
    Set-Text $Folder 'SHA256SUMS' (($lines -join "`n") + "`n")
}
function New-Firmware([string]$Name, [string]$By = (Get-FirmwareRecipe), [string]$Commit = (Get-Edk2Commit)) {
    $folder = New-Folder $Name
    foreach ($file in $ownVmmFirmware) { Set-Text $folder $file "made up: $file" }
    Set-Text $folder 'keys\platform-key.cer' 'a certificate'
    $lines = "OVMF for x64 from somewhere, commit $Commit", 'RELEASE build', 'Options: SECURE_BOOT_ENABLE=TRUE QEMU_PV_VARS=TRUE',
        $(if ($By) { "Built by: $By" }), "Revoked programs: Microsoft's list" | Where-Object { $_ }
    Set-Text $folder 'built-from.txt' (($lines -join "`n") + "`n")
    Write-Sums $folder
    $folder
}
function New-Library([string]$Name, [string]$By = (Get-TpmRecipe)) {
    $folder = New-Folder $Name
    foreach ($file in $ownVmmTpm) { Set-Text $folder $file "made up: $file" }
    Set-Text $folder 'licences\OpenSSL.txt' 'made up: licences/OpenSSL.txt'
    Set-Text $folder 'built-from.txt' "Both as in commit $(Get-Edk2Commit).`nBuilt by: $By`n"
    Write-Sums $folder
    $folder
}

# In place of the real one: gives the file that $script:serves names, or a part of it, and counts.
$script:asked = 0
function Save-Download([string]$Url, [string]$To, [int]$Bytes) {
    $script:asked++
    $whole = [System.IO.File]::ReadAllBytes($script:serves)
    $some = if ($script:cutAt) { $whole[0..($script:cutAt - 1)] } else { $whole }
    [System.IO.File]::WriteAllBytes($To, [byte[]]$some)
    if ($script:drops) { throw "downloading $Url failed (18), of $Bytes bytes" }
}

try {
    $firmware = New-Firmware 'firmware'
    $library = New-Library 'library'
    $made = New-PartsFile $firmware $library (New-Folder 'made')
    $pin = Read-PartsPin $made.Pin
    $script:serves = $made.File

    Test-That 'two builds alike give the same file' {
        $again = New-PartsFile (New-Firmware 'firmware2') (New-Library 'library2') (New-Folder 'made2')
        $again.Sha256 -eq $made.Sha256 -and (Get-Sha256 $again.File) -eq $pin.sha256
    }
    Test-That 'it has no more than an installer needs, and no certificate' {
        $names = & "$env:SystemRoot\System32\tar.exe" -tf $made.File
        $wanted = @($ownVmmFirmware | ForEach-Object { "firmware/$_" }) + @($ownVmmTpm | ForEach-Object { "tpm/$_" }) + 'firmware/SHA256SUMS', 'tpm/SHA256SUMS'
        -not (Compare-Object $names $wanted)
    }
    Test-That 'it is fetched once, and unpacked as it was built' {
        $out = New-Folder 'out'
        $script:asked = 0
        $null = Get-Parts $pin $out
        $parts = Get-Parts $pin $out
        $script:asked -eq 1 -and (Get-Sha256 "$($parts.Firmware)\OVMF_CODE.fd") -eq (Get-Sha256 "$firmware\OVMF_CODE.fd") -and
            (Get-Sha256 "$($parts.TpmLibrary)\guesthouse_tpm.lib") -eq (Get-Sha256 "$library\guesthouse_tpm.lib")
    }
    Test-That 'a wrong file in the cache is fetched again' {
        $out = New-Folder 'cache'
        Set-Text $out $pin.file 'another'
        $script:asked = 0
        $null = Get-Parts $pin $out
        $script:asked -eq 1 -and (Get-Sha256 (Join-Path $out $pin.file)) -eq $pin.sha256
    }

    function Test-Nothing([string]$Out) { -not (Get-ChildItem -Force -LiteralPath $Out) }
    $script:cutAt = 5000
    $out = New-Folder 'half'
    Test-Refused 'half a download' 'has 5000 bytes, and the pin says' { Get-Parts $pin $out }
    $script:drops = $true
    Test-Refused 'a download that breaks off' 'failed (18)' { Get-Parts $pin $out }
    $script:cutAt = 0; $script:drops = $false
    Test-That 'nothing of either is kept' { Test-Nothing $out }
    $bytes = [System.IO.File]::ReadAllBytes($made.File)
    $bytes[600] = $bytes[600] -bxor 1
    $script:serves = Join-Path (New-Folder 'changed') $pin.file
    [System.IO.File]::WriteAllBytes($script:serves, $bytes)
    $out = New-Folder 'wrong'
    Test-Refused 'a file of the right size with another hash' 'has SHA-256' { Get-Parts $pin $out }
    Test-That 'nothing of it is kept' { Test-Nothing $out }
    Test-Refused 'the same from a folder' 'has SHA-256' { Get-Parts $pin $out (Split-Path $script:serves) }
    Test-Refused 'a folder without it' "isn't there" { Get-Parts $pin $out $work }
    $script:serves = $made.File

    # Pinned, and with other files than it should have.
    function Get-PartsOf([string]$Tar, [string]$Out) {
        $sha = Get-Sha256 $Tar
        $script:serves = $Tar
        try {
            Get-Parts @{ file = "guesthouse-vmm-parts-$($sha.Substring(0, 12)).tar"; url = 'made up'; bytes = (Get-Item -LiteralPath $Tar).Length; sha256 = $sha } $Out
        } finally { $script:serves = $made.File }
    }
    $some = [System.Text.Encoding]::ASCII.GetBytes('made up')
    foreach ($odd in 'firmware/../../beside', 'beside', 'other/file') {
        $tar = Join-Path $work 'odd.tar'
        Write-Tar $tar @{ 'firmware/OVMF_CODE.fd' = $some; $odd = $some }
        $out = New-Folder "odd-$([guid]::NewGuid())"
        Test-Refused "a file with $odd in it" 'other files than it should' { Get-PartsOf $tar $out }
        Test-That 'nothing of it is unpacked' {
            -not (Get-ChildItem -Directory -Force -LiteralPath $out) -and -not (Test-Path -LiteralPath (Join-Path $work 'beside'))
        }
    }
    Test-Refused 'a file that has one of its files twice' "isn't what" {
        $once = Join-Path $work 'once.tar'
        Write-Tar $once @{ 'firmware/OVMF_CODE.fd' = $some }
        $bytes = [System.IO.File]::ReadAllBytes($once)
        $twice = Join-Path $work 'twice.tar'
        # Without the end that the first has.
        [System.IO.File]::WriteAllBytes($twice, [byte[]]($bytes[0..($bytes.Length - 1025)] + $bytes))
        Get-PartsOf $twice (New-Folder 'twice')
    }

    # What was right when it was published, and isn't by this checkout any more.
    function Test-Older([string]$What, [string]$Because, [string]$Firmware, [string]$Library) {
        $real = ${function:Read-OwnVmmPart}
        # Made as its own checkout would have.
        function Read-OwnVmmPart([string]$Firmware, [string]$TpmLibrary, [switch]$Unmarked) {
            $null = $Unmarked
            @{ Firmware = $Firmware; FirmwareSums = Read-BuiltFolder $Firmware @(); TpmLibrary = $TpmLibrary; TpmSums = Read-BuiltFolder $TpmLibrary @() }
        }
        $old = New-PartsFile $Firmware $Library (New-Folder "old-$([guid]::NewGuid())")
        ${function:Read-OwnVmmPart} = $real
        $script:serves = $old.File
        Test-Refused $What $Because { Get-Parts (Read-PartsPin $old.Pin) (New-Folder "of-old-$([guid]::NewGuid())") }
        $script:serves = $made.File
    }
    $other = '0' * 64
    Test-Older 'an older firmware' 'by another windows\firmware' (New-Firmware 'old1' -By $other) $library
    Test-Older 'a firmware that names no recipe' "doesn't say by what" (New-Firmware 'old2' -By '') $library
    Test-Older 'an older EDK2' 'another commit of EDK2' (New-Firmware 'old3' -Commit ('1' * 40)) $library
    Test-Older 'an older TPM' 'by another windows\tpm' $firmware (New-Library 'old4' -By $other)

    Test-Refused 'making it with a file missing' 'has no OVMF_VARS.secboot.fd' {
        $folder = New-Firmware 'missing'
        Remove-Item -LiteralPath (Join-Path $folder 'OVMF_VARS.secboot.fd')
        New-PartsFile $folder $library (New-Folder 'x')
    }
    Test-Refused 'making it from a file that changed' 'SHA256SUMS says' {
        $folder = New-Firmware 'touched'
        Set-Text $folder 'OVMF_CODE.fd' 'touched'
        New-PartsFile $folder $library (New-Folder 'x')
    }
    Test-That 'a firmware from before the note is marked if somebody answers for it, and is then the same' {
        (New-PartsFile (New-Firmware 'unmarked' -By '') $library (New-Folder 'marked') -Unmarked).Sha256 -eq $made.Sha256
    }
    foreach ($bad in @('"bytes": 1.5', 'no size'), @('"url": "http://files.ruxn.com/p/guesthouse/x.tar"', 'another address'), @('"sha256": ""', 'no SHA-256')) {
        Test-Refused "a pin with $($bad[0])" $bad[1] {
            $text = [System.IO.File]::ReadAllText($made.Pin)
            $name = $bad[0].Split(':')[0]
            Set-Text $work 'pin.json' ([regex]::Replace($text, "$name`: [^,\r\n]*", $bad[0].Replace('$', '$$')))
            Read-PartsPin (Join-Path $work 'pin.json')
        }
    }

    # Keys made here for this, in each form. They have no name, so Windows never keeps them.
    $rsa = [System.Security.Cryptography.RSACng]::new(2048)
    $ec = [System.Security.Cryptography.ECDsaCng]::new(256)
    $others = 1024, 1536, 3072, 4096 | ForEach-Object { [System.Security.Cryptography.RSACng]::new($_) }
    if (@($rsa, $ec) + $others | Where-Object { -not $_.Key.IsEphemeral }) { throw 'Windows keeps the keys of this test.' }
    $pkcs8 = [System.Security.Cryptography.CngKeyBlobFormat]::Pkcs8PrivateBlob
    $forms = [ordered]@{
        'RSA, PKCS #8'  = $rsa.Key.Export($pkcs8)
        'EC, PKCS #8'   = $ec.Key.Export($pkcs8)
        "RSA, Windows'" = $rsa.Key.Export([System.Security.Cryptography.CngKeyBlobFormat]::GenericPrivateBlob)
        "EC, Windows'"  = $ec.Key.Export([System.Security.Cryptography.CngKeyBlobFormat]::EccPrivateBlob)
    }
    # An RSA key in PKCS #8 has PKCS #1 in it, after 26 bytes.
    $forms['RSA, PKCS #1'] = [byte[]]$forms['RSA, PKCS #8'][26..($forms['RSA, PKCS #8'].Length - 1)]
    foreach ($key in $others) {
        $whole = $key.Key.Export($pkcs8)
        $forms["RSA of $($key.KeySize) bits, PKCS #8"] = $whole
        $forms["RSA of $($key.KeySize) bits, Windows'"] = $key.Key.Export([System.Security.Cryptography.CngKeyBlobFormat]::GenericPrivateBlob)
        if ($key.KeySize -gt 2048) { $forms["RSA of $($key.KeySize) bits, PKCS #1"] = [byte[]]$whole[26..($whole.Length - 1)] }
    }
    # And an EC key SEC 1, after 29.
    $forms['EC, SEC 1'] = [byte[]]$forms['EC, PKCS #8'][29..($forms['EC, PKCS #8'].Length - 1)]
    $forms['PEM'] = [System.Text.Encoding]::ASCII.GetBytes("-----BEGIN PRIVATE KEY-----`n$([Convert]::ToBase64String($forms['EC, PKCS #8'], 'InsertLineBreaks'))`n-----END PRIVATE KEY-----`n")
    foreach ($form in $forms.Keys) {
        Test-Refused "a private key ($form) in the middle of a file" 'looks like a private key' {
            $file = Join-Path $work 'with-a-key.bin'
            [System.IO.File]::WriteAllBytes($file, [byte[]](@(1) * 1000 + $forms[$form] + @(2) * 1000))
            Assert-NoPrivateKey $file
        }
    }
    # No program here makes one, so by hand, as RFC 8410 has it.
    Test-Refused 'a private key (Ed25519) in the middle of a file' 'looks like a private key' {
        $file = Join-Path $work 'with-a-key.bin'
        $drawn = New-Object byte[] 32
        [System.Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($drawn)
        [System.IO.File]::WriteAllBytes($file, [byte[]](@(0) * 100 + 0x30, 0x2E, 2, 1, 0, 0x30, 5, 6, 3, 0x2B, 0x65, 0x70, 4, 0x22, 4, 0x20 + $drawn + @(0) * 100))
        Assert-NoPrivateKey $file
    }
    Test-That 'a program that can write keys is let through' {
        $file = Join-Path $work 'only-forms.bin'
        # Each form up to where the key goes, with what programs have after it: its next part, zeros or words.
        $ed = 0x30, 0x51, 2, 1, 1, 0x30, 5, 6, 3, 0x2B, 0x65, 0x70, 4, 0x22, 4, 0x20
        $sec1 = 0x30, 0x6B, 2, 1, 1, 4, 0x20
        $words = [System.Text.Encoding]::ASCII.GetBytes('-----BEGIN PRIVATE KEY-----called `Result::unwrap()` on an `Err` value')
        [System.IO.File]::WriteAllBytes($file, [byte[]]($ed + 0x81, 0x21, 0, 0x75, 0x15 + $words + $sec1 + 0xA1, 0x44, 3, 0x42, 0 + $words + $ed + $words + $sec1 + @(0) * 40))
        Assert-NoPrivateKey $file
        $true
    }
    Test-That 'a certificate and its public key are let through' {
        $request = [System.Security.Cryptography.X509Certificates.CertificateRequest]::new('CN=Test', $rsa,
            [System.Security.Cryptography.HashAlgorithmName]::SHA256, [System.Security.Cryptography.RSASignaturePadding]::Pkcs1)
        $file = Join-Path $work 'only-public.bin'
        $public = $rsa.Key.Export([System.Security.Cryptography.CngKeyBlobFormat]::GenericPublicBlob) + $ec.Key.Export([System.Security.Cryptography.CngKeyBlobFormat]::EccPublicBlob)
        [System.IO.File]::WriteAllBytes($file, [byte[]]($request.CreateSelfSigned([DateTimeOffset]::Now, [DateTimeOffset]::Now.AddDays(1)).RawData + $public))
        Assert-NoPrivateKey $file
        $true
    }
} finally {
    # Made above, with a name nothing else has.
    if ($work -like '*\guesthouse-parts-test-*') { Remove-Item -Recurse -Force -LiteralPath $work }
}
if ($script:failed) { throw "$($script:failed) failed" }
Write-Output 'All hold.'
