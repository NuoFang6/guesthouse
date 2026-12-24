# Builds the UEFI firmware of the Windows host's native machines from EDK2's own source, on Windows:
#   powershell -ExecutionPolicy Bypass -File windows\firmware\build.ps1 -Edk2 FOLDER -Out FOLDER
#       [-Python FILE] [-Nasm FILE] [-Iasl FILE] [-Target RELEASE|DEBUG] [-Jobs 3]
#       [-PlatformKey FILE] [-Revocations FILE] [-Flash]
# README.md beside this says what comes out and why it is built like this. In short:
# 1. checks that -Edk2 is a clean checkout of the commit below, with its submodules, and takes out of git what that
#    commit holds. So nothing in the checkout is changed, what git ignores there isn't used, and nothing is downloaded;
# 2. builds EDK2's own tools from that, and with them OVMF for x64 with the options below;
# 3. makes a variable store with the Secure Boot keys: our platform key, whose private half is never written
#    anywhere, and Microsoft's certificates out of the same source. -Revocations is Microsoft's list of what may
#    not start (dbx_x64.efiauth2, the one named below), which EDK2 doesn't have;
# 4. writes the licences, the checksums and what it was built from.
# -Flash makes the other kind instead, which keeps its variables in a flash chip and has no Secure Boot.
# -Out has to be empty or not there yet, so that nothing of an earlier build gets into this one. Its path
# has at most 75 characters: EDK2's own below it have up to 179, and nmake takes none over 259.
# The same source, tools and options give the same OVMF_CODE.fd. -PlatformKey takes the platform-key.cer of an
# earlier build, and then the variables are the same too.
param([Parameter(Mandatory)][string]$Edk2, [Parameter(Mandatory)][string]$Out,
      [string]$Python = 'python.exe', [string]$Nasm = 'nasm.exe', [string]$Iasl = 'iasl.exe',
      [ValidateSet('RELEASE', 'DEBUG')][string]$Target = 'RELEASE', [ValidateRange(1, 64)][int]$Jobs = 3,
      [string]$PlatformKey = '', [string]$Revocations = '', [switch]$Flash)
$ErrorActionPreference = 'Stop'
$root = Split-Path (Split-Path $PSScriptRoot)
. (Join-Path $PSScriptRoot '..\recipe.ps1')

# What it is built from. Another compiler or assembler makes other bytes of the same source.
$tag = 'edk2-stable202611'
$commit = '556dcfb466e9f05affeaff881d738807f8156d3c'
$msvc = '14.44.35207'
$nasmVersion = 'NASM version 2.16.01'
$iaslVersion = '20230628'
# When the keys count as set. A later change of them has to be signed with a later time.
$keyDay = '2026-11-17'

# Microsoft's certificates in EDK2, by their SHA-256. All but the one for cards with a firmware of their own, as
# the machine has none. Those of 2011 are over in 2026, but most of what is signed with them still has to start.
$certificates = @(
    @('kek', 'mMicrosoftKek', 'microsoft-kek-2011', 'a1117f516a32cefcba3f2d1ace10a87972fd6bbe8fe0d0b996e09e65d802a503'),
    @('kek', 'mMicrosoftKek2023', 'microsoft-kek-2023', '3cd3f0309edae228767a976dd40d9f4affc4fbd5218f2e8cc3c9dd97e8ac6f9d'),
    @('db', 'mMicrosoftPca', 'windows-2011', 'e8e95f0733a55e8bad7be0a1413ee23c51fcea64b3c8fa6a786935fddcc71961'),
    @('db', 'mWindowsUefi2023', 'windows-2023', '076f1fea90ac29155ebf77c17682f75f1fdd1be196da302dc8461e350a9ae330'),
    @('db', 'mMicrosoftUefiCa', 'others-2011', '48e99b991f57fc52f76149599bff0a58c47154229b9f8d603ac40d3500248507'),
    @('db', 'mMicrosoftUefiCa2023', 'others-2023', 'f6124e34125bee3fe6d79a574eaa7b91c0e7bd9d929c1a321178efd611dad901'))

# Microsoft's list of what may not start, from github.com/microsoft/secureboot_objects. A newer one belongs into a new
# release, and then here.
$revocationsFile = 'PostSignedObjects/SignedByKEK2023/dbx_x64.efiauth2'
$revocationsCommit = '92b433ecf7154c7bf1b8f45245233bdde6cd14e5'
$revocationsSha256 = '524c796ade42db0048b656f6cf3863832174ae7f58cad6986d1ccae1e3d3ecd1'

# The submodules of EDK2 that OVMF needs.
$submodules = 'CryptoPkg/Library/OpensslLib/openssl', 'BaseTools/Source/C/BrotliCompress/brotli',
    'MdeModulePkg/Library/BrotliCustomDecompressLib/brotli', 'MdePkg/Library/BaseFdtLib/libfdt',
    'MdePkg/Library/MipiSysTLib/mipisyst', 'CryptoPkg/Library/MbedTlsLib/mbedtls',
    'SecurityPkg/DeviceSecurity/SpdmLib/libspdm'

$options = [ordered]@{
    FD_SIZE_4MB           = ''      # Room for Windows' own variables and the lists of keys.
    SMM_REQUIRE           = 'FALSE' # There is no System Management Mode on the Windows Hypervisor Platform.
    TPM2_ENABLE           = 'TRUE'
    TPM1_ENABLE           = 'FALSE' # Our TPM is a 2.0.
    BUILD_SHELL           = 'FALSE' # A shell of the firmware's own would run what Secure Boot is there to refuse.
    NETWORK_ENABLE        = 'FALSE' # Machines start from a disk or an image, and nobody has to trust what a network sends.
    CC_MEASUREMENT_ENABLE = 'FALSE' # For TDX and SEV guests only.
    SDCARD_ENABLE         = 'FALSE' # The machine has no such slot.
    FIRMWARE_VER          = "Guesthouse-$tag"
}
if ($Flash) {
    # OVMF doesn't start with Secure Boot built in and its variables in a flash that the guest's kernel can write.
    $options['SECURE_BOOT_ENABLE'] = 'FALSE'
    $options['QEMU_PV_VARS'] = 'FALSE'
} else {
    $options['SECURE_BOOT_ENABLE'] = 'TRUE'
    $options['QEMU_PV_VARS'] = 'TRUE' # The variables are kept by the VMM, which checks each change to them.
}

# Runs a native program and stops if it fails.
function Invoke-Native([string]$What, [scriptblock]$Command) {
    & $Command
    if ($LASTEXITCODE -ne 0) { throw "$What failed ($LASTEXITCODE)" }
}

function Get-Sha256([string]$Path) { (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant() }

function Find-Program([string]$Name) {
    $found = Get-Command $Name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $found) { throw "There is no $Name. Give its path." }
    $found.Source
}

function Assert-Source {
    $env:GIT_OPTIONAL_LOCKS = '0'
    $head = & git -C $Edk2 rev-parse HEAD
    if ($head -ne $commit) { throw "$Edk2 is at '$head', and this builds $commit ($tag)." }
    $changed = & git -C $Edk2 status --porcelain --untracked-files=all --ignore-submodules=none
    if ($LASTEXITCODE -ne 0 -or $changed) { throw "$Edk2 is not as its commit has it:`n$($changed -join "`n")" }
    # A line begins with '-' where one isn't there, and with '+' where it is at another commit.
    $there = & git -C $Edk2 submodule status -- $submodules
    if ($LASTEXITCODE -ne 0 -or @($there).Count -ne $submodules.Count -or $there -match '^[-+U]') {
        throw "Submodules of $Edk2 are missing or at another commit:`n$($there -join "`n")"
    }
}

# Writes what the commit holds into $source, byte by byte. Without what needs the right to make symbolic links on
# Windows: an emulator for Linux, and all of brotli but its C code.
function Export-Source {
    $archive = Join-Path $work 'source.tar'
    foreach ($module in @('.') + $submodules) {
        $from = Join-Path $Edk2 $module
        $to = Join-Path $source $module
        $paths = if ($module -eq '.') { '.', ':(exclude)EmulatorPkg' } elseif ($module -like '*/brotli') { 'c', 'LICENSE' } else { '.' }
        New-Item -ItemType Directory -Force $to | Out-Null
        Invoke-Native "git archive of $module" { & git -C $from -c core.autocrlf=false archive --format=tar -o $archive HEAD -- $paths }
        Invoke-Native "unpacking $module" { & "$env:SystemRoot\System32\tar.exe" -xf $archive -C $to }
    }
    Remove-Item -LiteralPath $archive
}

# The compiler, the linker, nmake, the assembler and Python take options from these, and vcvarsall.bat keeps what is in
# the last four. Nobody would see that in what comes out. Only this process loses them.
function Clear-Option {
    $names = 'CL', '_CL_', 'LINK', '_LINK_', 'ML', 'MAKEFLAGS', 'INIT', 'NASMENV', 'INCLUDE', 'LIB', 'LIBPATH', 'EXTERNAL_INCLUDE'
    Get-ChildItem env: | Where-Object { $_.Name -in $names -or $_.Name -like 'PYTHON*' } |
        ForEach-Object { Remove-Item -LiteralPath "env:$($_.Name)" }
}

# Takes the compiler's environment into this process, and nothing outside it.
function Import-Compiler {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $studio = & $vswhere -products * -version '[17,18)' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath |
        Where-Object { Test-Path -LiteralPath (Join-Path $_ "VC\Tools\MSVC\$msvc") } | Select-Object -First 1
    if (-not $studio) { throw "There is no Visual Studio 2022 with MSVC $msvc here." }
    $vcvars = Join-Path $studio 'VC\Auxiliary\Build\vcvarsall.bat'
    $env:VSCMD_SKIP_SENDTELEMETRY = '1'
    # It looks for vswhere.exe on the PATH.
    $env:PATH = "$(Split-Path $vswhere);$($env:PATH)"
    # EDK2's own tools are 32-bit programs on Windows, and the firmware's compiler is named in full by its settings.
    $script = Join-Path $work 'compiler.cmd'
    Set-Content -Encoding Ascii -LiteralPath $script -Value "@call `"$vcvars`" x86 -vcvars_ver=$msvc >nul || exit /b 1", '@set'
    $lines = & $script
    if ($LASTEXITCODE -ne 0) { throw 'vcvarsall.bat failed' }
    foreach ($line in $lines) {
        $name, $value = $line -split '=', 2
        if ($name) { Set-Item -LiteralPath "env:$name" -Value $value }
    }
    if ($env:VCToolsVersion -ne $msvc) { throw "The compiler is $($env:VCToolsVersion), not $msvc." }
    $env:VS2022_PREFIX = $env:VCToolsInstallDir
    $env:WINSDK10_PREFIX = $env:WindowsSdkVerBinPath
    $env:WINSDK_PATH_FOR_RC_EXE = Join-Path $env:WindowsSdkVerBinPath 'x86'
}

# EDK2 draws random numbers for the values its stack checks compare with, and keeps them in two files, which it takes
# as they are if they are there. They are in the firmware anybody can read either way, so these come from the
# commit, and two builds are the same.
function Write-StackValue([string]$Folder) {
    New-Item -ItemType Directory -Force $Folder | Out-Null
    $sha = [System.Security.Cryptography.SHA256]::Create()
    foreach ($bits in 32, 64) {
        $values = foreach ($index in 0..99) {
            $hash = $sha.ComputeHash([System.Text.Encoding]::ASCII.GetBytes("$commit $bits $index"))
            if ($bits -eq 32) { [System.BitConverter]::ToUInt32($hash, 0) } else { [System.BitConverter]::ToUInt64($hash, 0) }
        }
        [System.IO.File]::WriteAllText((Join-Path $Folder "StackCookieValues$bits.json"), "[$($values -join ', ')]")
    }
}

# The driver that speaks with the VMM about variables was never built with this compiler. It refuses three numbers
# that are given on in fewer bits, and an #if between the arguments of a macro.
function Repair-VariableDriver {
    $changes = @(
        @('VirtMmCommunication.c', 'VirtMmHwPioTransfer \(CommBufferVirtual, BufferSize,',
            'VirtMmHwPioTransfer (CommBufferVirtual, (UINT32)BufferSize,', 2),
        @('VirtMmCommunication.c', '(?s), use \\n"\r?\n #if defined \(MDE_CPU_X64\).*? #endif\r?\n', ('\n"' + "`r`n"), 1),
        @('QemuMmio.c', 'UEFI_VARS_REG_CMD_STS, Cmd\)', 'UEFI_VARS_REG_CMD_STS, (UINT16)Cmd)', 1))
    foreach ($change in $changes) {
        $name, $pattern, $new, $times = $change
        $file = Join-Path $source "OvmfPkg\VirtMmCommunicationDxe\$name"
        $text = [System.IO.File]::ReadAllText($file)
        if ([regex]::Matches($text, $pattern).Count -ne $times) { throw "$file is not what this repairs: $pattern" }
        [System.IO.File]::WriteAllText($file, [regex]::Replace($text, $pattern, $new))
    }
}

# The tool that fills the variable store. Before the compiler's environment, which is for EDK2's 32-bit tools.
function Build-StoreTool {
    $manifest = Join-Path $root 'Cargo.toml'
    $lines = & cargo build --quiet --release --jobs $Jobs --manifest-path $manifest -p guesthouse-firmware-store --message-format json
    if ($LASTEXITCODE -ne 0) { throw 'the build of guesthouse-firmware-store failed' }
    $made = $lines | ConvertFrom-Json | Where-Object executable | Select-Object -Last 1
    if (-not $made) { throw 'cargo names no guesthouse-firmware-store.exe' }
    $made.executable
}

# Writes Microsoft's certificates out of EDK2's source, and gives back what the store's tool is told about them.
function Export-Certificate([string]$Folder) {
    $text = [System.IO.File]::ReadAllText((Join-Path $source 'OvmfPkg\EnrollDefaultKeys\AuthData.c'))
    foreach ($certificate in $certificates) {
        $list, $symbol, $name, $sha256 = $certificate
        $array = [regex]::Match($text, "CONST UINT8  $symbol\[\] = \{([^}]*)\}")
        $bytes = [regex]::Matches($array.Groups[1].Value, '0x([0-9a-fA-F]{2})') | ForEach-Object { [Convert]::ToByte($_.Groups[1].Value, 16) }
        $file = Join-Path $Folder "$name.cer"
        [System.IO.File]::WriteAllBytes($file, [byte[]]$bytes)
        if ((Get-Sha256 $file) -ne $sha256) { throw "$symbol in EDK2 is not the certificate this knows." }
        "--$list"; $file
    }
}

# A key pair that only this process ever has, and a certificate for it. Whoever has the private half could change
# all other keys of every machine, so nobody has it. The owner of a machine can still change them in its setup, if the
# host lets them.
function New-PlatformKey([string]$File) {
    $key = [System.Security.Cryptography.RSACng]::new(2048)
    try {
        $request = [System.Security.Cryptography.X509Certificates.CertificateRequest]::new('CN=Guesthouse Platform Key',
            $key, [System.Security.Cryptography.HashAlgorithmName]::SHA256, [System.Security.Cryptography.RSASignaturePadding]::Pkcs1)
        $day = [DateTimeOffset]::new([DateTime]::ParseExact($keyDay, 'yyyy-MM-dd', $null), [TimeSpan]::Zero)
        $certificate = $request.CreateSelfSigned($day, $day.AddYears(100))
        [System.IO.File]::WriteAllBytes($File, $certificate.RawData)
        $certificate.Dispose()
    } finally { $key.Dispose() }
}

$Edk2 = (Resolve-Path -LiteralPath $Edk2).ProviderPath.TrimEnd('\')
Assert-Source
Clear-Option
$Python = Find-Program $Python
$Nasm = Find-Program $Nasm
$Iasl = Find-Program $Iasl
$said = (& $Nasm -v) -join ' '
if (-not $said.StartsWith($nasmVersion)) { throw "$Nasm is '$said', and this needs $nasmVersion." }
$said = (& $Iasl -v) -join ' '
if ($said -notmatch $iaslVersion) { throw "$Iasl is '$said', and this needs version $iaslVersion." }
$said = (& $Python -c 'import sys; print(sys.version)') -join ' '
if ($LASTEXITCODE -ne 0 -or -not $said) { throw "$Python doesn't run." }
$pythonVersion = "Python $said"
foreach ($file in $PlatformKey, $Revocations) {
    if ($file -and -not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "There is no $file" }
}
if ($Revocations -and (Get-Sha256 $Revocations) -ne $revocationsSha256) {
    throw "$Revocations is not the list this knows: $revocationsFile of commit $revocationsCommit, SHA-256 $revocationsSha256."
}

$Out = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out).TrimEnd('\')
if ($Out.Length -gt 75) { throw "The path $Out has $($Out.Length) characters. EDK2 can only be built with 75 at most." }
New-Item -ItemType Directory -Force $Out | Out-Null
if (Get-ChildItem -Force -LiteralPath $Out | Select-Object -First 1) { throw "$Out is not empty. Give a new folder." }
$work = Join-Path $Out 'work'
$source = Join-Path $work 'edk2'
$tools = Join-Path $source 'BaseTools'
$conf = Join-Path $work 'Conf'
New-Item -ItemType Directory $work, $conf | Out-Null
Export-Source
foreach ($name in 'target', 'tools_def', 'build_rule') {
    Copy-Item -LiteralPath (Join-Path $tools "Conf\$name.template") (Join-Path $conf "$name.txt")
}
# Python's embeddable package has a file beside it that keeps it from finding EDK2's modules, so a copy without it.
if (Get-ChildItem -LiteralPath (Split-Path $Python) -Filter 'python*._pth') {
    $copy = Join-Path $work 'python'
    New-Item -ItemType Directory $copy | Out-Null
    Get-ChildItem -LiteralPath (Split-Path $Python) | Where-Object Name -NotLike 'python*._pth' |
        Copy-Item -Recurse -Destination $copy
    $Python = Join-Path $copy (Split-Path -Leaf $Python)
    $env:PYTHONHOME = $copy
}

if (-not $Flash) { $storeTool = Build-StoreTool }
Import-Compiler
$env:WORKSPACE = $work
$env:PACKAGES_PATH = $source
$env:EDK_TOOLS_PATH = $tools
$env:BASE_TOOLS_PATH = $tools
$env:EDK_TOOLS_BIN = Join-Path $tools 'Bin\Win32'
$env:CONF_PATH = $conf
$env:PYTHON_COMMAND = $Python
$env:PYTHONPATH = Join-Path $tools 'Source\Python'
# EDK2 picks by Python's hash of a name, which is another one in each run without this.
$env:PYTHONHASHSEED = '1'
$env:NASM_PREFIX = (Split-Path $Nasm) + '\'
$env:IASL_PREFIX = (Split-Path $Iasl) + '\'
$env:PATH = "$($env:EDK_TOOLS_BIN);$tools\BinWrappers\WindowsLike;$($env:PATH)"

# Its makefiles look for EDK2's headers three folders up from their own.
$env:EDK2_PATH = $source
$subdirs = Join-Path $tools 'Source\C\Makefiles\NmakeSubdirs.py'
Push-Location (Join-Path $tools 'Source\C')
try { Invoke-Native "the build of EDK2's tools" { & $Python $subdirs --jobs $Jobs all (Join-Path $tools 'Source\C') } }
finally { Pop-Location }

if (-not $Flash) { Repair-VariableDriver }
$built = Join-Path $work "Build\OvmfX64\${Target}_VS2022"
Write-StackValue $built
$defines = foreach ($name in $options.Keys) { '-D'; if ($options[$name]) { "$name=$($options[$name])" } else { $name } }
# Three files of OpenSSL's put their own path into the firmware, with the name of whoever builds it. Without the folder
# the firmware is the same wherever it's built.
$env:CL = "/d1trimfile:`"$work\\`""
Push-Location $work
try {
    # Its log has all that the compiler says. EDK2's own summary leaves out why something failed.
    $log = Join-Path $work 'build.log'
    & $Python (Join-Path $tools 'Source\Python\build\build.py') -p OvmfPkg/OvmfPkgX64.dsc -a X64 -t VS2022 `
        -b $Target -n $Jobs @defines | Out-File -LiteralPath $log -Encoding utf8
    if ($LASTEXITCODE -ne 0) {
        Select-String -LiteralPath $log -Pattern '\b(error|warning) [A-Z]*\d+:|: error ' | ForEach-Object Line | Out-Host
        throw "The build of the firmware failed. See $log"
    }
} finally { Pop-Location }
foreach ($name in 'OVMF_CODE.fd', 'OVMF_VARS.fd') {
    Copy-Item -LiteralPath (Join-Path $built "FV\$name") $Out
}

$licences = Join-Path $Out 'licences'
New-Item -ItemType Directory $licences | Out-Null
Copy-Item -LiteralPath (Join-Path $source 'License.txt') (Join-Path $licences 'EDK2.txt')
Copy-Item -LiteralPath (Join-Path $source 'CryptoPkg\Library\OpensslLib\openssl\LICENSE.txt') (Join-Path $licences 'OpenSSL.txt')

$about = @("OVMF for x64 from $tag, commit $commit", "$Target build with MSVC $msvc, $nasmVersion and iasl $iaslVersion", $pythonVersion,
    "Options: $(($options.Keys | ForEach-Object { if ($options[$_]) { "$_=$($options[$_])" } else { $_ } }) -join ' ')", "Built by: $(Get-FirmwareRecipe)")
if (-not $Flash) {
    $keys = Join-Path $Out 'keys'
    New-Item -ItemType Directory $keys | Out-Null
    $mine = Join-Path $keys 'platform-key.cer'
    if ($PlatformKey) { Copy-Item -LiteralPath $PlatformKey $mine } else { New-PlatformKey $mine }
    $arguments = @('--time', $keyDay, '--pk', $mine) + @(Export-Certificate $keys)
    if ($Revocations) {
        $arguments += '--dbx', (Resolve-Path -LiteralPath $Revocations).ProviderPath
        $about += "Revoked programs: Microsoft's $revocationsFile of commit $revocationsCommit, SHA-256 $revocationsSha256"
        # It has the licence of EDK2, with Microsoft as its holder.
        $text = [System.IO.File]::ReadAllText((Join-Path $source 'License.txt'))
        $theirs = $text -replace '^Copyright[^\r\n]*', 'Copyright (C) Microsoft Corporation'
        if ($theirs -eq $text) { throw 'EDK2 has another License.txt than this knows.' }
        [System.IO.File]::WriteAllText((Join-Path $licences 'secureboot_objects.txt'), $theirs)
    } else {
        $about += 'Revoked programs: none. This is not for a release: known bad boot loaders start.'
        Write-Warning 'Without -Revocations the store has no list of revoked programs. Known bad boot loaders start with it.'
    }
    $full = Join-Path $Out 'OVMF_VARS.secboot.fd'
    Invoke-Native 'filling the variable store' { & $storeTool fill (Join-Path $Out 'OVMF_VARS.fd') $full @arguments }
}
[System.IO.File]::WriteAllText((Join-Path $Out 'built-from.txt'), ($about -join "`n") + "`n")
$files = Get-ChildItem -File -Recurse -LiteralPath $Out | Where-Object { -not $_.FullName.StartsWith("$work\") } | Sort-Object FullName
$sums = $files | ForEach-Object { "$(Get-Sha256 $_.FullName)  $($_.FullName.Substring($Out.Length + 1).Replace('\', '/'))" }
[System.IO.File]::WriteAllText((Join-Path $Out 'SHA256SUMS'), ($sums -join "`n") + "`n")
$sums
