# Releases the Windows host, on Windows, from a clean checkout of main whose windows\version.txt
# has been raised to the new version:
#   powershell -ExecutionPolicy Bypass -File scripts\windows-release.ps1 [-DryRun] [-DisplayDriver FOLDER] [-DesktopFiles FOLDER] [-McpFrom FOLDER]
#                                                                        [-Firmware FOLDER -TpmLibrary FOLDER]
# 1. checks the tree is clean, and that neither the tag windows-vVERSION nor the installer of this
#    version is published yet, as a published file never changes;
# 2. builds the app, then the installer with scripts\windows-setup.ps1, into
#    target\windows-release\VERSION\, and checks the installer against its .sha256. A release always
#    carries the display driver a Windows guest's screen comes from: -DisplayDriver FOLDER names a
#    build of it (GuesthouseDisplay.dll and .inf), and without that it is built here, which needs a
#    Visual Studio with the WDK, as the runner has. -DesktopFiles FOLDER forwards prebuilt Linux
#    desktop files to scripts\windows-setup.ps1. -McpFrom FOLDER bundles ruxn-mcp.exe from that
#    folder; when omitted, shared\mcp\mcp.json's pinned Windows binary is fetched and checked.
#    -Firmware FOLDER and -TpmLibrary FOLDER are forwarded too, for Guesthouse's own VMM:
#    scripts\windows-parts.ps1 fetch gets both. Once the service starts machines on it (MAY_START in
#    windows\host\src\windows\native_vmm.rs), or windows\own-vmm-parts.json pins them, a release
#    without them is refused;
# 3. writes guesthouse-windows-latest.json beside them, which the app reads to offer the update, and
#    signs it with the release key from GUESTHOUSE_RELEASE_KEY (the key's private half, in hex),
#    which the app checks against the public halves built into it before it offers anything;
#    It also gets the source of the WinFsp the installer carries, which windows\winfsp.json pins, and
#    checks it against the pin: WinFsp is under the GPLv3, which asks whoever passes on its installer
#    to offer its source as well;
# 4. tags the commit windows-vVERSION, pushes the tag, and makes a GitHub release with the installer,
#    its .sha256 and WinFsp's source, which isn't marked latest, as that's the Linux host's;
# 5. publishes WinFsp's source unless it's there already, then the installer, its .sha256 and, last of
#    all, guesthouse-windows-latest.json to the file drop (the R2 bucket ruxn-files, at
#    pub/guesthouse/, served as files.ruxn.com/p/guesthouse/) with the cf CLI, and downloads the
#    installer back to check it.
# -DryRun does 1 to 3 and publishes nothing; without the key it leaves the latest file unsigned, which
# no app takes. RELEASING.md says what comes before and after.
# -BuildOnly is -DryRun for a tag that's pushed already, by the Release workflow or for
# release-windows.yml: the tag being on GitHub is what it expects, so only that check is left out. It
# still wants the key; with -DryRun as well it builds without it, and the latest file is signed after.
# It needs git, cargo, gh and cf on PATH, each signed in.
param([switch]$DryRun, [switch]$BuildOnly, [string]$DisplayDriver = '', [string]$DesktopFiles = '', [string]$McpFrom = '',
      [string]$Firmware = '', [string]$TpmLibrary = '')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
Set-Location $root

$base = 'https://files.ruxn.com/p/guesthouse'
$bucket = 'ruxn-files'
$prefix = 'pub/guesthouse'
$repo = 'ruxnlabs/guesthouse'

# Runs a native program and stops if it fails.
function Invoke-Native([string]$What, [scriptblock]$Command) {
    & $Command
    if ($LASTEXITCODE -ne 0) { throw "$What failed ($LASTEXITCODE)" }
}

function Get-Sha256([string]$Path) { (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant() }

. (Join-Path $PSScriptRoot 'windows-own-vmm.ps1')

# The curl Windows has. Windows PowerShell's own web requests drop the connection on a large download.
$curl = Join-Path $env:SystemRoot 'System32\curl.exe'

# Whether a file is published already at the file drop.
function Test-Published([string]$Name) {
    & $curl --head --fail --silent --proto =https --output NUL "$base/$Name"
    return $LASTEXITCODE -eq 0
}

# Resolves the folder holding ruxn-mcp.exe: -McpFrom if given, otherwise shared\mcp\mcp.json when pinned.
function Resolve-McpFolder([string]$Explicit) {
    if ($Explicit) {
        $exe = Join-Path $Explicit 'ruxn-mcp.exe'
        if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { throw "$Explicit has no ruxn-mcp.exe" }
        return $Explicit
    }
    $pinPath = Join-Path $root 'shared\mcp\mcp.json'
    if (-not (Test-Path -LiteralPath $pinPath -PathType Leaf)) { return '' }
    $pin = Get-Content -Raw -LiteralPath $pinPath | ConvertFrom-Json
    $entry = $pin.targets.windows_x86_64.mcp
    if (-not $entry -or $entry.sha256 -notmatch '^[0-9a-fA-F]{64}$') { return '' }
    $want = $entry.sha256.ToLowerInvariant()
    $cache = Join-Path $root "target\mcp-cache\$($pin.version)"
    New-Item -ItemType Directory -Force $cache | Out-Null
    $exe = Join-Path $cache 'ruxn-mcp.exe'
    if ((Test-Path -LiteralPath $exe -PathType Leaf) -and ((Get-Sha256 $exe) -eq $want)) {
        return $cache
    }
    $url = "$($pin.base)$($entry.file)"
    Invoke-Native "downloading $($entry.file)" {
        & $curl --fail --silent --location --proto =https --output $exe $url
    }
    if ((Get-Sha256 $exe) -ne $want) {
        Remove-Item -ErrorAction SilentlyContinue -LiteralPath $exe
        throw "$url isn't the ruxn-mcp binary shared\mcp\mcp.json pins ($want)."
    }
    return $cache
}

# The release key, taken out of the environment so that only the signing below sees it, not the builds.
$signingKey = $env:GUESTHOUSE_RELEASE_KEY
Remove-Item -ErrorAction SilentlyContinue Env:GUESTHOUSE_RELEASE_KEY
if (-not $signingKey -and -not $DryRun) {
    throw 'GUESTHOUSE_RELEASE_KEY holds no key. The latest file is signed with it, and no app takes one that is not.'
}

$version = (Get-Content -Raw -LiteralPath 'windows\version.txt').Trim()
if ($version -notmatch '^\d+\.\d+\.\d+$') { throw "windows\version.txt says '$version', which isn't three numbers." }
$tag = "windows-v$version"
$installer = "guesthouse-setup-$version.exe"
Write-Output "Releasing the Windows host $version, as $tag."

# 1. Nothing uncommitted, and nothing of this version out already.
$dirty = & git status --porcelain
if ($dirty) { throw "The tree has uncommitted changes. A release is built from a commit:`n$($dirty -join "`n")" }
$commit = (& git rev-parse HEAD).Trim()
if (-not $BuildOnly -and (& git ls-remote --tags origin "refs/tags/$tag")) { throw "The tag $tag is on GitHub already. Raise windows\version.txt." }
if (Test-Published $installer) { throw "$base/$installer is published already, and a published file never changes. Raise windows\version.txt." }

# The own VMM's parts are looked at before the long builds, and again by the installer's script.
if ($Firmware -or $TpmLibrary) {
    Read-OwnVmmPart $Firmware $TpmLibrary | Out-Null
} elseif (Test-OwnVmmOn) {
    throw ("The service starts machines on Guesthouse's own VMM, so a release needs its parts. Give -Firmware FOLDER " +
        'and -TpmLibrary FOLDER, what windows\firmware\build.ps1 and windows\tpm\build.ps1 left.')
} elseif (Test-Path -LiteralPath 'windows\own-vmm-parts.json') {
    throw ('windows\own-vmm-parts.json pins the parts of Guesthouse''s own VMM, so a release has them. Run ' +
        'scripts\windows-parts.ps1 fetch, and give the two folders it names as -Firmware FOLDER and -TpmLibrary FOLDER.')
}

# 2. The app, then the installer with it.
$out = Join-Path $root "target\windows-release\$version"
New-Item -ItemType Directory -Force $out | Out-Null
Invoke-Native 'the app build' { cargo build --release --locked -p guesthouse-app-windows }
# A release always has the display driver: the build named, or one made here. Each is written out,
# as Windows PowerShell hands a splatted '-BuildDisplayDriver' to powershell.exe in a form -File
# can't bind ("the value of argument "name" is not valid").
$setupScript = Join-Path $PSScriptRoot 'windows-setup.ps1'
$driverFolder = $DisplayDriver
$mcpFolder = Resolve-McpFolder $McpFrom
$setupArgs = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $setupScript, '-Version', $version, '-Out', $out)
if ($driverFolder) {
    $setupArgs += @('-DisplayDriver', $driverFolder)
} else {
    $setupArgs += '-BuildDisplayDriver'
}
if ($DesktopFiles) { $setupArgs += @('-DesktopFiles', $DesktopFiles) }
if ($mcpFolder) { $setupArgs += @('-McpFrom', $mcpFolder) }
if ($Firmware) { $setupArgs += @('-Firmware', $Firmware, '-TpmLibrary', $TpmLibrary) }
Invoke-Native 'the installer build' { & powershell @setupArgs }
$setup = Join-Path $out $installer
$sums = "$setup.sha256"
$sha = Get-Sha256 $setup
$said = ((Get-Content -Raw -LiteralPath $sums) -split '\s+')[0]
if ($said -ne $sha) { throw "$sums says $said, and the installer's SHA-256 is $sha." }

# WinFsp's source, as the pin names it, beside the installer.
$winfsp = (Get-Content -Raw -LiteralPath 'windows\winfsp.json' | ConvertFrom-Json).source
$winfspSource = Join-Path $out $winfsp.file
Invoke-Native "downloading WinFsp's source" {
    & $curl --fail --silent --location --proto =https --output $winfspSource $winfsp.url
}
if ((Get-Sha256 $winfspSource) -ne $winfsp.sha256.ToLowerInvariant()) {
    throw "$($winfsp.url) isn't the WinFsp source windows\winfsp.json pins ($($winfsp.sha256))."
}

# 3. What the app reads to offer the update.
$latest = Join-Path $out 'guesthouse-windows-latest.json'
[ordered]@{
    version   = $version
    installer = "$base/$installer"
    sha256    = $sha
    notes     = "https://github.com/$repo/releases/tag/$tag"
} | ConvertTo-Json | Set-Content -LiteralPath $latest -Encoding ascii
if ($signingKey) {
    # Built first, without the key; then run with it, which signs the file and reads it back as the app does.
    Invoke-Native 'the signer build' { cargo build --release --locked -p guesthouse-control --example sign_latest }
    $env:GUESTHOUSE_RELEASE_KEY = $signingKey
    try {
        Invoke-Native 'signing the latest file' { & (Join-Path $root 'target\release\examples\sign_latest.exe') sign $latest }
    } finally {
        Remove-Item -ErrorAction SilentlyContinue Env:GUESTHOUSE_RELEASE_KEY
    }
} else {
    Write-Output "No GUESTHOUSE_RELEASE_KEY, so $latest is unsigned, and no app takes it."
}
Write-Output "Built $setup ($sha) from $commit."

if ($DryRun -or $BuildOnly) {
    Write-Output "Nothing was tagged or published. The files are in $out."
    exit 0
}

# 4. The tag and the GitHub release, which isn't the latest: that's the Linux host's.
Invoke-Native 'the tag' { git tag -a $tag -m "Windows host $version" $commit }
Invoke-Native 'pushing the tag' { git push origin $tag }
Invoke-Native 'the GitHub release' {
    gh release create $tag $setup $sums $winfspSource --repo $repo --verify-tag --latest=false --title "Windows $version" `
        --notes "The Windows host's installer, $installer. Its SHA-256 is $sha. It's also at $base/$installer. It carries WinFsp, under the GPLv3, whose source is $($winfsp.file), here and at $base/$($winfsp.file)."
}

# 5. The file drop: WinFsp's source first, once, as a published file never changes; the latest file
# last, so the app never offers an installer that isn't there.
if (-not (Test-Published $winfsp.file)) {
    Invoke-Native "publishing $($winfsp.file)" {
        cf r2 objects put "$prefix/$($winfsp.file)" --bucket-name $bucket --file $winfspSource --content-type application/gzip
    }
}
foreach ($file in @($setup, $sums, $latest)) {
    $name = Split-Path -Leaf $file
    Invoke-Native "publishing $name" {
        cf r2 objects put "$prefix/$name" --bucket-name $bucket --file $file --content-type application/octet-stream
    }
}
$back = Join-Path $out 'downloaded.exe'
Invoke-Native 'downloading the installer back' { & $curl --fail --silent --location --proto =https --output $back "$base/$installer" }
if ((Get-Sha256 $back) -ne $sha) { throw "The installer downloaded from $base/$installer isn't the one built." }
Remove-Item -LiteralPath $back

Write-Output "Released the Windows host ${version}: $base/$installer"
Write-Output "Next, in a pull request: the Windows version in site\public\index.html, then cf deploy public from site."
