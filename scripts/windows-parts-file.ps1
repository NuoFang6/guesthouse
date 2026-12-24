# The one file with the firmware and the TPM's library of Guesthouse's own VMM: making it, its pin, and getting it.
# windows-parts.ps1 takes this in after windows-own-vmm.ps1, and so do the tests.

# Where the file is published. A published file there never changes, so each has its hash in its name.
$partsBase = 'https://files.ruxn.com/p/guesthouse/'
$partsPin = Join-Path $PSScriptRoot '..\windows\own-vmm-parts.json'
$partsMost = 64MB

# Writes $Files (name in the archive, and the bytes) as a plain tar, in the order of their names. It has no times, no
# users and no compression, whose result would differ from one version of a library to the next.
function Write-Tar([string]$To, $Files) {
    $names = [string[]]@($Files.Keys)
    [Array]::Sort($names, [StringComparer]::Ordinal)
    $ascii = [System.Text.Encoding]::ASCII
    $stream = [System.IO.File]::Create($To)
    try {
        foreach ($name in $names) {
            if ($name.Length -gt 99) { throw "$name is too long a name for this archive." }
            $bytes = [byte[]]$Files[$name]
            $header = New-Object byte[] 512
            $put = { param([int]$At, [string]$Text) $ascii.GetBytes($Text).CopyTo($header, $At) }
            $octal = { param([long]$Number, [int]$Digits) [Convert]::ToString($Number, 8).PadLeft($Digits, '0') }
            & $put 0 $name
            & $put 100 '0000644'
            & $put 108 '0000000'
            & $put 116 '0000000'
            & $put 124 (& $octal $bytes.Length 11)
            & $put 136 (& $octal 0 11)
            & $put 148 '        ' # The sum counts its own place as spaces.
            & $put 156 '0'
            & $put 257 "ustar`0"
            & $put 263 '00'
            $sum = 0
            foreach ($byte in $header) { $sum += $byte }
            & $put 148 "$(& $octal $sum 6)`0 "
            $stream.Write($header, 0, 512)
            $stream.Write($bytes, 0, $bytes.Length)
            $rest = (512 - $bytes.Length % 512) % 512
            if ($rest) { $stream.Write((New-Object byte[] $rest), 0, $rest) }
        }
        $stream.Write((New-Object byte[] 1024), 0, 1024)
    } finally { $stream.Dispose() }
}

# Makes the file and its pin in $Out. Only what an installer's build needs goes in. The certificates in the firmware's
# keys\ are in its variables already, and stay out with everything else.
function New-PartsFile([string]$Firmware, [string]$TpmLibrary, [string]$Out, [switch]$Unmarked) {
    $parts = Read-OwnVmmPart $Firmware $TpmLibrary -Unmarked:$Unmarked
    $utf8 = New-Object System.Text.UTF8Encoding $false
    $files = @{}
    foreach ($of in @(@('firmware', $parts.Firmware, $parts.FirmwareSums, $ownVmmFirmware), @('tpm', $parts.TpmLibrary, $parts.TpmSums, $ownVmmTpm))) {
        $folder, $from, $sums, $names = $of
        $lines = foreach ($name in $names) {
            $path = Join-Path $from $name
            Assert-NoPrivateKey $path
            $bytes = [System.IO.File]::ReadAllBytes($path)
            if ((Get-Sha256OfBytes $bytes) -ne $sums[$name]) { throw "$name of $from has changed since it was checked." }
            if ($folder -eq 'firmware' -and $name -eq 'built-from.txt' -and $Unmarked) {
                # Where windows\firmware\build.ps1 writes it.
                $text = $utf8.GetString($bytes)
                if (-not (Get-BuiltBy $text)) { $bytes = $utf8.GetBytes(($text -replace '(?m)^(Options: .*)$', "`$1`nBuilt by: $(Get-FirmwareRecipe)")) }
            }
            $files["$folder/$name"] = $bytes
            "$(Get-Sha256OfBytes $bytes)  $name"
        }
        $files["$folder/SHA256SUMS"] = $utf8.GetBytes(($lines -join "`n") + "`n")
    }
    # Its name has its hash, which is known once it's written.
    $part = Join-Path $Out "guesthouse-vmm-parts-$PID.part"
    Write-Tar $part $files
    $sha = Get-Sha256 $part
    $name = "guesthouse-vmm-parts-$($sha.Substring(0, 12)).tar"
    $file = Join-Path $Out $name
    Move-Item -Force -LiteralPath $part $file
    $pin = Join-Path $Out 'own-vmm-parts.json'
    $size = (Get-Item -LiteralPath $file).Length
    $text = "{`n  `"file`": `"$name`",`n  `"url`": `"$partsBase$name`",`n  `"bytes`": $size,`n  `"sha256`": `"$sha`"`n}`n"
    [System.IO.File]::WriteAllText($pin, $text, $utf8)
    @{ File = $file; Pin = $pin; Url = "$partsBase$name"; Bytes = $size; Sha256 = $sha }
}

# The pin, or nothing if there is none. One that isn't whole is an error.
function Read-PartsPin([string]$File = $partsPin) {
    if (-not (Test-Path -LiteralPath $File)) { return }
    $pin = Get-Content -Raw -LiteralPath $File | ConvertFrom-Json
    if ($pin.sha256 -cnotmatch '^[0-9a-f]{64}$') { throw "$File pins no SHA-256." }
    if ($pin.file -cne "guesthouse-vmm-parts-$($pin.sha256.Substring(0, 12)).tar") { throw "$File names a file that isn't called by its SHA-256." }
    if ($pin.url -cne "$partsBase$($pin.file)") { throw "$File has another address than $partsBase$($pin.file)." }
    if (($pin.bytes -isnot [int] -and $pin.bytes -isnot [long]) -or $pin.bytes -le 0 -or $pin.bytes -gt $partsMost) { throw "$File has no size that can be right." }
    $pin
}

# Downloads $Url to $To, with no more than $Bytes, and only over https, wherever it's sent on to.
function Save-Download([string]$Url, [string]$To, [int]$Bytes) {
    $curl = Join-Path $env:SystemRoot 'System32\curl.exe'
    Invoke-Native "downloading $Url" {
        & $curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' --max-filesize $Bytes `
            --connect-timeout 30 --max-time 600 --retry 3 --output $To $Url
    }
}

# Why $File isn't the pinned one, or nothing.
function Get-PartsFault([string]$File, $Pin) {
    if (-not (Test-Path -LiteralPath $File -PathType Leaf)) { return "isn't there" }
    $size = (Get-Item -LiteralPath $File).Length
    if ($size -ne $Pin.bytes) { return "has $size bytes, and the pin says $($Pin.bytes)" }
    $sha = Get-Sha256 $File
    if ($sha -ne $Pin.sha256) { return "has SHA-256 $sha, and the pin says $($Pin.sha256)" }
}

# Gets the pinned file into $Out and unpacks it there, and gives both folders once they're checked. A file that is
# there already and right isn't downloaded again.
function Get-Parts($Pin, [string]$Out, [string]$From = '') {
    if ($From) {
        $file = Join-Path $From $Pin.file
        $fault = Get-PartsFault $file $Pin
        if ($fault) { throw "$file $fault. Refused." }
    } else {
        $file = Join-Path $Out $Pin.file
        if (Get-PartsFault $file $Pin) {
            $part = "$file.part"
            try {
                Save-Download $Pin.url $part $Pin.bytes
                $fault = Get-PartsFault $part $Pin
                if ($fault) { throw "$($Pin.url) $fault. Refused: nothing of it is kept." }
                Move-Item -Force -LiteralPath $part $file
            } finally {
                if (Test-Path -LiteralPath $part) { Remove-Item -LiteralPath $part }
            }
        }
    }
    $tar = Join-Path $env:SystemRoot 'System32\tar.exe'
    $names = @(Invoke-Native "reading $file" { & $tar -tf $file })
    $odd = @($names | Where-Object { $_ -cnotmatch '^(firmware|tpm)(/[A-Za-z0-9_-][A-Za-z0-9_.-]*)+$' })
    if (-not $names -or $odd) { throw "$file has other files than it should: $($odd -join ', ')" }
    # By its hash, so that nothing of another one is in it.
    $folder = Join-Path $Out $Pin.sha256.Substring(0, 12)
    New-Item -ItemType Directory -Force $folder | Out-Null
    Invoke-Native "unpacking $file" { & $tar -xf $file -C $folder }
    $there = @(Get-ChildItem -File -Recurse -Force -LiteralPath $folder | ForEach-Object { $_.FullName.Substring($folder.Length + 1).Replace('\', '/') })
    $other = @(Compare-Object $names $there | ForEach-Object InputObject)
    if ($other) { throw "$folder isn't what $file holds: $($other -join ', ')" }
    $firmware = Join-Path $folder 'firmware'
    $library = Join-Path $folder 'tpm'
    Read-OwnVmmPart $firmware $library | Out-Null
    @{ Firmware = $firmware; TpmLibrary = $library }
}
