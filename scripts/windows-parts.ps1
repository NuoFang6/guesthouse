# The firmware and the TPM's library of Guesthouse's own VMM as one file, so that a PC without EDK2's source and tools,
# such as CI's, can build a release with them:
#   powershell -ExecutionPolicy Bypass -File scripts\windows-parts.ps1 make -Firmware FOLDER -TpmLibrary FOLDER -Out FOLDER
#   powershell -ExecutionPolicy Bypass -File scripts\windows-parts.ps1 fetch [-Out FOLDER] [-From FOLDER]
# make: checks what windows\firmware\build.ps1 and windows\tpm\build.ps1 left, as an installer's build does, and that no
#    private key is in it, and writes guesthouse-vmm-parts-HASH.tar with it, HASH being the first 12 digits of its
#    SHA-256. The same two builds always give the same file. Beside it goes own-vmm-parts.json, the pin: the file's
#    address once it's published, its size and its SHA-256. It publishes nothing.
#    -UnmarkedFirmware is for a firmware from before its build noted by what it was built. Whoever gives it says that
#    windows\firmware as it is in this checkout makes that firmware.
# fetch: gets the file that windows\own-vmm-parts.json pins, or takes it from -From FOLDER, and unpacks it into -Out
#    (target\own-vmm-parts) once its size and SHA-256 are the pin's. Then it checks that both builds are by this
#    checkout's scripts, so an older file is refused. Whatever is wrong stops it, and nothing of a wrong file is kept.
#    In a workflow it hands on the two folders as the outputs firmware and tpm. With no pin it hands on nothing,
#    unless the service starts machines on the own VMM (MAY_START), and then it stops.
# RELEASING.md says when each is run.
param([Parameter(Mandatory)][ValidateSet('make', 'fetch')][string]$Do, [string]$Firmware = '', [string]$TpmLibrary = '',
      [string]$Out = '', [string]$From = '', [switch]$UnmarkedFirmware)
$ErrorActionPreference = 'Stop'

function Invoke-Native([string]$What, [scriptblock]$Command) {
    & $Command
    if ($LASTEXITCODE -ne 0) { throw "$What failed ($LASTEXITCODE)" }
}

function Get-Sha256([string]$Path) { (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant() }

. (Join-Path $PSScriptRoot 'windows-own-vmm.ps1')
. (Join-Path $PSScriptRoot 'windows-parts-file.ps1')

if ($Do -eq 'make') {
    if (-not $Out) { throw 'Give -Out FOLDER, where the file goes.' }
    New-Item -ItemType Directory -Force $Out | Out-Null
    $made = New-PartsFile $Firmware $TpmLibrary (Resolve-Path -LiteralPath $Out).ProviderPath -Unmarked:$UnmarkedFirmware
    Write-Output "Made $($made.File) ($($made.Bytes) bytes, SHA-256 $($made.Sha256))."
    Write-Output "Its pin is $($made.Pin). Once the file is at $($made.Url), that goes into windows\own-vmm-parts.json."
    exit 0
}

$pin = Read-PartsPin
if (-not $pin) {
    if (Test-OwnVmmOn) {
        throw ("The service starts machines on Guesthouse's own VMM, so a release needs its parts, and there is no " +
            'windows\own-vmm-parts.json that pins them.')
    }
    Write-Output "windows\own-vmm-parts.json isn't there, so no parts of Guesthouse's own VMM are pinned, and none are fetched."
    exit 0
}
if (-not $Out) { $Out = Join-Path $PSScriptRoot '..\target\own-vmm-parts' }
New-Item -ItemType Directory -Force $Out | Out-Null
$parts = Get-Parts $pin (Resolve-Path -LiteralPath $Out).ProviderPath $From
Write-Output "The parts of Guesthouse's own VMM are $($pin.file), as pinned: $($parts.Firmware) and $($parts.TpmLibrary)."
if ($env:GITHUB_OUTPUT) {
    # Not by Out-File, which begins a new file with a mark in Windows PowerShell, and the first name would have it too.
    [System.IO.File]::AppendAllText($env:GITHUB_OUTPUT, "firmware=$($parts.Firmware)`ntpm=$($parts.TpmLibrary)`n")
}
