# Builds TCG's reference TPM and the part of OpenSSL it calculates with, for the TPM of the Windows host's native
# machines:
#   powershell -ExecutionPolicy Bypass -File windows\tpm\build.ps1 -Edk2 FOLDER -Out FOLDER [-Jobs 3]
# README.md beside this says why it is built like this. In short:
# 1. checks that -Edk2 is at the commit in windows\edk2.ps1 with its submodules, and takes the files it compiles
#    out of git there, not out of the folder. Nothing in it is changed, and nothing is downloaded;
# 2. checks them against the SHA-256 below;
# 3. applies the patches in windows\tpm\patches and the switches below;
# 4. compiles them with the compiler's protections and makes one library of them;
# 5. writes the licences, the checksums and what it was built from.
# Then GUESTHOUSE_TPM_LIB=FOLDER has cargo build guesthouse-tpm.exe with it, and check.ps1 looks at that.
# -Out has to be empty or not there yet, so that nothing of an earlier build gets into this one.
[Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSReviewUnusedParameter', '', Justification = 'A function uses Jobs.')]
param([Parameter(Mandatory)][string]$Edk2, [Parameter(Mandatory)][string]$Out, [ValidateRange(1, 64)][int]$Jobs = 3)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\edk2.ps1')

# Over all files taken from git, each by its name and content. git's own hashes are SHA-1.
$sources = 'd26fc5869f8eb37fc5b16bc3af3125317178fc804bc9de96b2065984039f09fb'

$tpmIn = 'TcgTpmPkg/Library/TpmLib/TPM'
$opensslIn = 'CryptoPkg/Library/OpensslLib/openssl'

# What differs from TCG's own profile. Each has to be there exactly once.
$switches = [ordered]@{
    # The simulator for developers: fixed keys, commands of its own, and a guest that can break the TPM.
    SIMULATION               = 'NO'
    ALLOW_FORCE_FAILURE_MODE = 'NO'
    # Objects bound to the version of the TPM's firmware, a secure channel over SPDM and a countdown for servers. No
    # guest of ours asks for them, and each is code that a guest can reach.
    FW_LIMITED_SUPPORT       = 'NO'
    SVN_LIMITED_SUPPORT      = 'NO'
    SEC_CHANNEL_SUPPORT      = 'NO'
    CC_PolicyTransportSPDM   = 'CC_NO'
    CC_Policy_AC_SendSelect  = 'CC_NO'
    ACT_SUPPORT              = 'NO'
    CC_Vendor_TCG_Test       = 'CC_NO'
    # Algorithms: what the PC Client profile asks for, which is RSA 2048, P-256, P-384, AES, SHA-1, SHA-256 and
    # SHA-384. SHA-1 is there for old signatures, but its PCRs are off (src/engine/platform.rs).
    ALG_CAMELLIA             = 'ALG_NO'
    RSA_1024                 = '(NO * ALG_RSA)'
    RSA_3072                 = '(NO * ALG_RSA)'
    RSA_4096                 = '(NO * ALG_RSA)'
    ALG_SM2                  = '(NO * ALG_ECC)'
    ALG_ECMQV                = '(NO * ALG_ECC)'
    ECC_NIST_P192            = '(NO * ALG_ECC)'
    ECC_NIST_P224            = '(NO * ALG_ECC)'
    ECC_NIST_P521            = '(NO * ALG_ECC)'
    ECC_BN_P256              = '(NO * ALG_ECC)'
    ECC_BN_P638              = '(NO * ALG_ECC)'
    ECC_SM2_P256             = '(NO * ALG_ECC)'
    # Room for 24 keys that stay, and at least 7 of them whatever else is there.
    NV_MEMORY_SIZE           = '65536'
    MIN_EVICT_OBJECTS        = '7'
}

# OpenSSL's numbers, curves, AES and SHA. The TPM uses their C code directly, so OpenSSL's providers, its random
# numbers, its own memory and its files aren't there. What these ask of them is in src/engine/openssl.rs.
$openssl = @(
    'aes/aes_core'
    'add asm blind ctx div err exp exp2 gcd intern kron lib mod mont mul nist prime rand recp shift sqr sqrt word'.Split() |
        ForEach-Object { "bn/bn_$_" }
    'ec/ec_cvt', 'ec/ec_lib', 'ec/ec_mult', 'ec/ecp_mont', 'ec/ecp_smpl'
    'sha/sha1_one', 'sha/sha1dgst', 'sha/sha256', 'sha/sha512'
)

$common = '/nologo /c /O2 /MT /Gy /Gw /GS /guard:cf /Brepro /utf-8 /DNDEBUG'.Split()
$forOpenssl = $common + '/w /DWIN32_LEAN_AND_MEAN /D_CRT_SECURE_NO_DEPRECATE /DL_ENDIAN /DOPENSSL_NO_ASM /DOPENSSL_BUILDING_OPENSSL /DOPENSSL_NO_FILENAMES /DOPENSSL_AES_CONST_TIME'.Split()
$forTpm = $common + '/W3 /WX /wd4244 /wd4267 /DHASH_LIB=Ossl /DSYM_LIB=Ossl /DMATH_LIB=TpmBigNum /DBN_MATH_LIB=Ossl /D_CRT_SECURE_NO_WARNINGS'.Split()

# Takes $Paths of a commit out of git, byte for byte.
function Export-Source([string]$Repository, [string]$At, [string]$Into, [string[]]$Paths) {
    $archive = Join-Path $work 'source.zip'
    Invoke-Native "taking the source out of $Repository" {
        & git -C $Repository -c core.autocrlf=false -c core.eol=lf archive --format=zip -0 -o $archive $At -- $Paths
    }
    Expand-Archive -LiteralPath $archive -DestinationPath $Into
    Remove-Item -LiteralPath $archive
}

function Get-SourceHash([string]$Folder) {
    $names = [System.IO.Directory]::GetFiles($Folder, '*', 'AllDirectories') | ForEach-Object { $_.Substring($Folder.Length + 1).Replace('\', '/') }
    [Array]::Sort($names, [StringComparer]::Ordinal)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $list = ($names | ForEach-Object { "$(Get-Sha256 (Join-Path $Folder $_))  $_" }) -join "`n"
    [System.BitConverter]::ToString($sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($list))).Replace('-', '').ToLowerInvariant()
}

# Over all here that has a say in what the library is. recipe.rs works it out too, and cargo links no library of
# another. Git may have changed the ends of the lines, so they don't count.
function Get-RecipeHash {
    $names = [string[]](@('../edk2.ps1', 'build.ps1', 'layout.c') +
        (Get-ChildItem -LiteralPath (Join-Path $PSScriptRoot 'patches') | ForEach-Object { "patches/$($_.Name)" }))
    [Array]::Sort($names, [StringComparer]::Ordinal)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $hash = { param($Text) [System.BitConverter]::ToString($sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($Text))).Replace('-', '').ToLowerInvariant() }
    & $hash (($names | ForEach-Object { "$(& $hash ([System.IO.File]::ReadAllText((Join-Path $PSScriptRoot $_)).Replace("`r", '')))  $_" }) -join "`n")
}

# Changes text in a file of the source, and stops if it isn't there as often as it should be.
function Edit-Source([string]$File, [string]$Pattern, [string]$New, [int]$Times = 1) {
    $text = [System.IO.File]::ReadAllText($File)
    $there = [regex]::Matches($text, $Pattern).Count
    if ($there -ne $Times) { throw "$File has this $there times and not ${Times}: $Pattern" }
    [System.IO.File]::WriteAllText($File, [regex]::Replace($text, $Pattern, $New))
}

function Invoke-Compiler([string]$Name, [string[]]$Flags, [string[]]$Files) {
    $objects = Join-Path $work $Name
    New-Item -ItemType Directory $objects | Out-Null
    # They all go into one folder.
    $twice = $Files | Group-Object { [System.IO.Path]::GetFileNameWithoutExtension($_) } | Where-Object Count -gt 1
    if ($twice) { throw "Two files are called $($twice[0].Name)." }
    $list = Join-Path $work "$Name.rsp"
    [System.IO.File]::WriteAllLines($list, [string[]](($Flags + "/MP$Jobs" + "/Fo$objects\" + $Files) | ForEach-Object { "`"$_`"".Replace('\"', '\\"') }))
    $log = Join-Path $work "$Name.log"
    & cl.exe "@$list" | Out-File -LiteralPath $log -Encoding utf8
    if ($LASTEXITCODE -ne 0) {
        Select-String -LiteralPath $log -Pattern '\b(error|warning) [A-Z]*\d+' | Select-Object -First 40 | ForEach-Object Line | Out-Host
        throw "Compiling $Name failed. See $log"
    }
    Get-ChildItem -LiteralPath $objects -Filter *.obj | ForEach-Object FullName
}

$Edk2 = (Resolve-Path -LiteralPath $Edk2).ProviderPath.TrimEnd('\')
Assert-Commit $Edk2 $tpmIn, $opensslIn
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path -LiteralPath $Out).ProviderPath.TrimEnd('\')
if (Get-ChildItem -Force -LiteralPath $Out | Select-Object -First 1) { throw "$Out is not empty. Give a new folder." }
$work = Join-Path $Out 'work'
$source = Join-Path $work 'source'
New-Item -ItemType Directory $work, $source | Out-Null

$commits = @{}
foreach ($line in & git -C $Edk2 submodule status -- $tpmIn $opensslIn) { $at, $path, $null = $line.Trim() -split ' '; $commits[$path] = $at }
Export-Source $Edk2 $commit (Join-Path $source 'edk2') 'CryptoPkg/Library/OpensslLib/OpensslGen/include'
Export-Source (Join-Path $Edk2 $tpmIn) $commits[$tpmIn] (Join-Path $source 'tpm') 'LICENSE', 'TPMCmd/tpm', 'TPMCmd/TpmConfiguration'
$paths = @('LICENSE.txt', 'include', 'crypto/*.h') + ('aes', 'bn', 'ec', 'sha' | ForEach-Object { "crypto/$_" })
Export-Source (Join-Path $Edk2 $opensslIn) $commits[$opensslIn] (Join-Path $source 'openssl') $paths
$hash = Get-SourceHash $source
if ($hash -ne $sources) { throw "The source in $Edk2 has the SHA-256 $hash, and this builds $sources." }

$tpm = Join-Path $source 'tpm\TPMCmd'
$ssl = Join-Path $source 'openssl'
$generated = Join-Path $source 'edk2\CryptoPkg\Library\OpensslLib\OpensslGen\include'
foreach ($patch in Get-ChildItem -LiteralPath (Join-Path $PSScriptRoot 'patches') -Filter *.patch | Sort-Object Name) {
    Push-Location $source
    # Without a repository around it, git patches what is in the folder.
    try { $env:GIT_CEILING_DIRECTORIES = $work; Invoke-Native "the patch $($patch.Name)" { & git apply --whitespace=nowarn $patch.FullName } }
    finally { Pop-Location }
}
$profile_ = Get-ChildItem -Recurse -LiteralPath (Join-Path $tpm 'TpmConfiguration\TpmConfiguration') -Filter *.h
foreach ($name in $switches.Keys) {
    $pattern = "(?m)^([ \t]*#[ \t]*define[ \t]+$name[ \t]+)[^/\r\n]*?([ \t]*(?://[^\r\n]*)?\r?)$"
    $files = @($profile_ | Where-Object { [System.IO.File]::ReadAllText($_.FullName) -match $pattern })
    if ($files.Count -ne 1) { throw "$name is defined in $($files.Count) files of TCG's profile." }
    Edit-Source $files[0].FullName $pattern "`${1}$($switches[$name])`${2}"
}
# EDK2 has OpenSSL set up for UEFI: with its types, no size of a word, and without the functions that TCG's code calls.
$settings = Join-Path $generated 'openssl\configuration-ec.h'
Edit-Source $settings 'define OPENSSL_SYS_UEFI 1' 'define OPENSSL_SYS_WIN64A 1'
Edit-Source $settings '# *define OPENSSL_NO_DEPRECATED(?=\r?\n)' ''
foreach ($file in $settings, (Join-Path $generated 'crypto\bn_conf.h')) {
    Edit-Source $file '(?m)^#( *)undef SIXTY_FOUR_BIT(?=\r?$)' '#$1define SIXTY_FOUR_BIT'
    Edit-Source $file '(?m)^#( *)define THIRTY_TWO_BIT(?=\r?$)' '#$1undef THIRTY_TWO_BIT'
}

Import-Compiler 'x64' $work
$include = $generated, $ssl, "$ssl\include", "$ssl\crypto" | ForEach-Object { "/I$_" }
$objects = @(Invoke-Compiler 'openssl' ($forOpenssl + $include) ($openssl | ForEach-Object { Join-Path $ssl "crypto\$_.c" }))
$include = @('TpmConfiguration', 'tpm\include', 'tpm\include\private', 'tpm\include\private\prototypes', 'tpm\cryptolibs\common\include',
    'tpm\cryptolibs\TpmBigNum\include', 'tpm\cryptolibs\TpmBigNum', 'tpm\cryptolibs\Ossl\include' | ForEach-Object { "/I$tpm\$_" }) +
    "/I$generated", "/I$ssl\include"
$files = 'tpm\src', 'tpm\cryptolibs\TpmBigNum', 'tpm\cryptolibs\Ossl' | ForEach-Object { Get-ChildItem -Recurse -LiteralPath (Join-Path $tpm $_) -Filter *.c }
$objects += Invoke-Compiler 'tpm' ($forTpm + $include) (@($files | ForEach-Object FullName | Sort-Object) + (Join-Path $PSScriptRoot 'layout.c'))

$library = Join-Path $Out 'guesthouse_tpm.lib'
$list = Join-Path $work 'library.rsp'
[System.IO.File]::WriteAllLines($list, [string[]](@('/nologo', '/Brepro', "`"/out:$library`"") + ($objects | ForEach-Object { "`"$_`"" })))
Invoke-Native 'making the library' { & lib.exe "@$list" }

$licences = Join-Path $Out 'licences'
New-Item -ItemType Directory $licences | Out-Null
Copy-Item -LiteralPath (Join-Path $source 'tpm\LICENSE') (Join-Path $licences 'TCG-TPM.txt')
Copy-Item -LiteralPath (Join-Path $ssl 'LICENSE.txt') (Join-Path $licences 'OpenSSL.txt')
$about = "TCG's reference TPM, commit $($commits[$tpmIn])", "OpenSSL's crypto/aes, bn, ec and sha, commit $($commits[$opensslIn])",
    "Both as in $tag, commit $commit. SHA-256 of the source: $hash", "MSVC $msvc for x64", "Built by: $(Get-RecipeHash)",
    "Changed: $(($switches.Keys | ForEach-Object { "$_=$($switches[$_])" }) -join ' ')"
[System.IO.File]::WriteAllText((Join-Path $Out 'built-from.txt'), ($about -join "`n") + "`n")
$files = Get-ChildItem -File -Recurse -LiteralPath $Out | Where-Object { -not $_.FullName.StartsWith("$work\") } | Sort-Object FullName
$sums = $files | ForEach-Object { "$(Get-Sha256 $_.FullName)  $($_.FullName.Substring($Out.Length + 1).Replace('\', '/'))" }
[System.IO.File]::WriteAllText((Join-Path $Out 'SHA256SUMS'), ($sums -join "`n") + "`n")
$sums
