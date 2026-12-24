# Looks whether the finished guesthouse-tpm.exe has every protection that it was to be built with, and calls no more
# of Windows than its jail lets it:
#   powershell -ExecutionPolicy Bypass -File windows\tpm\check.ps1 -Program FILE
# Whatever is missing is an error, so a release must run this.
param([Parameter(Mandatory)][string]$Program)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\edk2.ps1')

$Program = (Resolve-Path -LiteralPath $Program).ProviderPath
$work = Join-Path ([System.IO.Path]::GetTempPath()) "guesthouse-tpm-check-$PID"
New-Item -ItemType Directory $work | Out-Null
try { Import-Compiler 'x64' $work } finally { Remove-Item -LiteralPath (Join-Path $work 'compiler.cmd'); Remove-Item -LiteralPath $work }

function Get-Dump([string]$What) {
    $lines = & dumpbin.exe /nologo "/$What" $Program
    if ($LASTEXITCODE -ne 0) { throw "dumpbin /$What failed ($LASTEXITCODE)" }
    $lines -join "`n"
}

$headers = Get-Dump 'headers'
$config = Get-Dump 'loadconfig'
$libraries = @([regex]::Matches((Get-Dump 'dependents'), '(?im)^\s+(\S+\.dll)\s*$') | ForEach-Object { $_.Groups[1].Value.ToLowerInvariant() } | Sort-Object -Unique)

$missing = @(
    # What it says for Windows to do when it starts the program.
    @('an address that nobody can guess', $headers, 'High Entropy Virtual Addresses'),
    @('another address at each start', $headers, 'Dynamic base'),
    @('data that never runs', $headers, 'NX compatible'),
    @('Control Flow Guard', $headers, 'Control Flow Guard'),
    @('return addresses that the CPU checks', $headers, 'CET compatible'),
    # What the compiler has to have put in for that.
    @('checked calls', $config, '(?m)^\s+CF instrumented'),
    @('a table of what may be called', $config, '(?m)^\s+FID table present'),
    @('stack cookies', $config, '(?m)^\s+(?!0+ )[0-9A-F]+ Security Cookie')
) | Where-Object { $_[1] -notmatch $_[2] } | ForEach-Object { $_[0] }
if ($missing) { throw "$Program lacks: $($missing -join ', ')" }

# The jail lets it at no window, no registry and no network. A library for those means that something got in here.
$known = 'kernel32.dll', 'kernelbase.dll', 'ntdll.dll', 'bcryptprimitives.dll', 'advapi32.dll', 'userenv.dll'
$others = $libraries | Where-Object { $_ -notin $known -and $_ -notlike 'api-ms-win-*' }
if ($others) { throw "$Program also needs $($others -join ', ')" }
"$Program has every protection. It needs $($libraries -join ', ')."
