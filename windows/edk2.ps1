# What the builds from EDK2's source have in common: where it comes from, which compiler builds it, and how a step
# that fails stops the build. A build script takes it in with
#   . (Join-Path $PSScriptRoot '..\edk2.ps1')
# A new version of EDK2 is a new tag and commit here. It brings its own OpenSSL and its own reference TPM.
$tag = 'edk2-stable202611'
$commit = '556dcfb466e9f05affeaff881d738807f8156d3c'
$msvc = '14.44.35207'

# Runs a native program and stops if it fails.
function Invoke-Native([string]$What, [scriptblock]$Command) {
    & $Command
    if ($LASTEXITCODE -ne 0) { throw "$What failed ($LASTEXITCODE)" }
}

function Get-Sha256([string]$Path) { (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant() }

# Stops if $Edk2 isn't at the commit above, or a submodule in $Needed is missing or at another commit than EDK2's.
function Assert-Commit([string]$Edk2, [string[]]$Needed) {
    $env:GIT_OPTIONAL_LOCKS = '0'
    $head = & git -C $Edk2 rev-parse HEAD
    if ($head -ne $commit) { throw "$Edk2 is at '$head', and this builds $commit ($tag)." }
    # A line begins with '-' where one isn't there, and with '+' where it is at another commit.
    $there = & git -C $Edk2 submodule status -- $Needed
    if ($LASTEXITCODE -ne 0 -or @($there).Count -ne $Needed.Count -or $there -match '^[-+U]') {
        throw "Submodules of $Edk2 are missing or at another commit:`n$($there -join "`n")"
    }
}

# Takes the environment of the compiler above into this process, and nothing outside it. $For is what
# vcvarsall.bat calls the programs it makes.
function Import-Compiler([string]$For, [string]$Work) {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $studio = & $vswhere -products * -version '[17,18)' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath |
        Where-Object { Test-Path -LiteralPath (Join-Path $_ "VC\Tools\MSVC\$msvc") } | Select-Object -First 1
    if (-not $studio) { throw "There is no Visual Studio 2022 with MSVC $msvc here." }
    $vcvars = Join-Path $studio 'VC\Auxiliary\Build\vcvarsall.bat'
    $env:VSCMD_SKIP_SENDTELEMETRY = '1'
    # It looks for vswhere.exe on the PATH.
    $env:PATH = "$(Split-Path $vswhere);$($env:PATH)"
    $script = Join-Path $Work 'compiler.cmd'
    Set-Content -Encoding Ascii -LiteralPath $script -Value "@call `"$vcvars`" $For -vcvars_ver=$msvc >nul || exit /b 1", '@set'
    $lines = & $script
    if ($LASTEXITCODE -ne 0) { throw 'vcvarsall.bat failed' }
    foreach ($line in $lines) {
        $name, $value = $line -split '=', 2
        if ($name) { Set-Item -LiteralPath "env:$name" -Value $value }
    }
    if ($env:VCToolsVersion -ne $msvc) { throw "The compiler is $($env:VCToolsVersion), not $msvc." }
}
