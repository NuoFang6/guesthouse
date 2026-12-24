# Builds Guesthouse's Windows installer, the one downloadable file guesthouse-setup-VERSION.exe, on
# Windows, in one command:
#   powershell -ExecutionPolicy Bypass -File scripts\windows-setup.ps1 [-Version 0.7.1] [-Out FOLDER]
#                                                                      [-App FOLDER] [-NoApp] [-Payload FOLDER]
#                                                                      [-RemotemanFrom FOLDER] [-RemotemanUnpinned]
#                                                                      [-NoScreen]
#                                                                      [-DisplayDriver FOLDER] [-BuildDisplayDriver]
#                                                                      [-Firmware FOLDER -TpmLibrary FOLDER]
# 1. builds the service, the serial relay and hcs-boot (cargo, release);
# 2. finds the app's files, unless -NoApp says not to: -App FOLDER if given, else what
#    windows\app\stage.ps1 makes if that is there, else guesthouse-app.exe in target\release.
#    With none of those the installer is built without the app, and this says so;
# 3. gets remoteman, for a Windows guest's screen, unless -NoScreen says not to: the two release
#    files shared\remote-view\remoteman.json pins, remoteman's host's installer (remoteman-host-setup-V.exe)
#    and its Windows viewer (remoteman-viewer-windows-V.zip), downloaded from the pin's base into
#    target\remoteman-cache\V\ (a cached file is used when its SHA-256 is the pin's, and downloaded
#    again when it isn't), or taken from -RemotemanFrom FOLDER. Each file's SHA-256 has to be the
#    pin's, or the build stops; -RemotemanUnpinned skips that check, for trying a local build of
#    remoteman only, so it needs -RemotemanFrom, and says so at the start and the end (with it,
#    -RemotemanFrom's files may have another version in their names). With no network and nothing cached the build stops: it never
#    builds without the screen unless -NoScreen asks;
#    Also gets WinFsp, for a Windows guest's shared folder: the MSI windows\winfsp.json pins,
#    downloaded from the pin's URL into target\winfsp-cache\VERSION\ (a cached file is used when its
#    SHA-256 is the pin's; a file whose SHA-256 isn't is refused and deleted), and builds
#    guesthouse-guest-share.exe (cargo, release), the program the guest mounts the share with, when the
#    workspace has the guesthouse-guest-share package, and says so when it doesn't;
# 4. gathers the files to install (the payload) in the out folder's payload\:
#      guesthouse-service.exe, guesthouse-serial-relay.exe (it has to be beside the service),
#      guesthouse-viewer.exe (beside the service too: it starts it, for each machine's own screen),
#      guesthouse-hcs-boot.exe, setup.ps1 (windows\installer), LICENSE, THIRD-PARTY.md (with the
#      remoteman files this installer carries added at its end), GPL-3.0.txt (the GPL 3 that
#      FFmpeg's LGPL 3 builds on), app\ (guesthouse-app.exe),
#      screen\remoteman-host-setup.exe (as it is: the service runs it in each Windows guest),
#      viewer\ (the viewer's zip unpacked, remoteman.exe in it: the app starts that), and
#      guest\nvapi64.dll (the NVAPI wrapper the service gives a guest on an NVIDIA card),
#      guest\guesthouse-screen-helper.exe (a Windows guest's session helper for that screen),
#      guest\display-driver\ (the display driver a Windows guest's screen comes from, with its
#      licences: see -DisplayDriver),
#      guest\guesthouse-guest-share.exe and guest\winfsp.msi (as it is) with guest\WinFsp-License.txt
#      (what the service gives a guest with a shared folder), and WinFsp's licence in THIRD-PARTY.md;
#      and, with -Firmware and -TpmLibrary, what a machine on Guesthouse's own VMM needs:
#      guesthouse-vmm.exe, guesthouse-kosm-helper.exe, guesthouse-camera-helper.exe,
#      guesthouse-tpm.exe and guesthouse-folders.exe beside the service,
#      firmware\ (what a machine starts from) and licences\;
# 5. builds the installer (windows\setup), makes the uninstaller into the payload as uninstall.exe
#    (guesthouse-setup --pack --uninstaller) unless one is there, and packs the payload into it
#    (guesthouse-setup --pack).
#    It's the out folder's guesthouse-setup-VERSION.exe (VERSION is the Windows host's, from
#    windows\version.txt, unless -Version says otherwise), with guesthouse-setup-VERSION.exe.sha256
#    beside it ("<hex>  <file>"): the two files to publish.
# -Payload FOLDER packs that folder as the payload instead of steps 1 to 4 (it must have setup.ps1).
# -DesktopFiles FOLDER adds guest\linux-desktop: a folder for each Linux release a guest may have a
#    desktop on, named DISTRO-RELEASE (ubuntu-26.04, fedora-45), each with ghkms-mesa.tar.gz
#    (Guesthouse's Mesa, built on that release) and guesthouse-presenter. Without it New machine
#    says a desktop can't be had on that release yet. guest/linux/desktop-files/build.sh makes
#    them in a plain guest of that release. guest\linux-desktop\source is added too, for every other
#    release (Debian, Arch): the presenter (it needs glibc 2.34 at most), build.sh and the Mesa
#    patches, with which the guest builds Guesthouse's Mesa as it installs.
# -DisplayDriver FOLDER is a build of guest\drivers\windows-display, its GuesthouseDisplay.dll and
#    GuesthouseDisplay.inf, which aren't in git (that folder's BUILDING.md says how they're built).
#    -BuildDisplayDriver builds them here instead, with a Visual Studio that has the WDK. With
#    neither the installer has no display driver, and this says so: the Windows guests of a PC it is
#    installed on have no screen in the app.
# -Firmware FOLDER and -TpmLibrary FOLDER are what windows\firmware\build.ps1 and windows\tpm\build.ps1
#    left, which are built apart, from EDK2's source (their READMEs say how), or what scripts\windows-parts.ps1
#    fetched of them. Nothing of them is downloaded here, each file has to be what the folder's SHA256SUMS says, and
#    both have to be by this checkout's scripts. The finished installer is read back at the end, and has to have
#    every file that the service asks for. With neither the installer has no VMM of
#    Guesthouse's own, and its machines run on Hyper-V. scripts\windows-own-vmm.ps1 has all of this.
# -McpFrom FOLDER is a folder holding ruxn-mcp.exe (built from ruxnlabs/ruxn-mcp) to bundle
#    into the install folder. When omitted, the installer builds without ruxn-mcp.exe.
# docs/windows-host.md says how to try the result.
param([string]$Version = '', [string]$Out = '', [string]$App = '', [string]$Payload = '', [switch]$NoApp,
      [string]$RemotemanFrom = '', [switch]$RemotemanUnpinned, [switch]$NoScreen, [string]$DesktopFiles = '',
      [string]$DisplayDriver = '', [switch]$BuildDisplayDriver, [string]$McpFrom = '',
      [string]$Firmware = '', [string]$TpmLibrary = '')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
if (-not $Out) { $Out = Join-Path $root 'target\installer' }
New-Item -ItemType Directory -Force $Out | Out-Null
if (-not $Version) {
    # The Windows host's own version line, apart from the Linux host's in Cargo.toml.
    $Version = (Get-Content -Raw -LiteralPath (Join-Path $root 'windows\version.txt')).Trim()
}
$unpinnedWarning = "-RemotemanUnpinned: remoteman's files are NOT checked against shared\remote-view\remoteman.json. Only for trying a local build of remoteman; never hand this installer to anyone."
if ($RemotemanUnpinned -and -not $NoScreen) {
    # Never unchecked from the network or the cache: only a local build, named by its folder.
    if (-not $RemotemanFrom) { throw '-RemotemanUnpinned is for a local build of remoteman only: give -RemotemanFrom FOLDER with it.' }
    Write-Warning $unpinnedWarning
}

# Runs a native program and stops if it fails.
function Invoke-Native([string]$What, [scriptblock]$Command) {
    & $Command
    if ($LASTEXITCODE -ne 0) { throw "$What failed ($LASTEXITCODE)" }
}

function Get-Sha256([string]$Path) { (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant() }

. (Join-Path $PSScriptRoot 'windows-own-vmm.ps1')

# The two files a build of the display driver is.
$displayDriverFiles = 'GuesthouseDisplay.dll', 'GuesthouseDisplay.inf'

# Builds the display driver as its BUILDING.md does, with the newest Visual Studio here, and gives
# the folder its DLL and INF are in.
function Build-DisplayDriver {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $msbuild = $null
    if (Test-Path -LiteralPath $vswhere) {
        $msbuild = & $vswhere -latest -products * -requires Microsoft.Component.MSBuild -find 'MSBuild\**\Bin\MSBuild.exe' | Select-Object -First 1
    }
    if (-not $msbuild) { throw 'There is no MSBuild here to build the display driver with. Build it as guest\drivers\windows-display\BUILDING.md says, and give -DisplayDriver FOLDER.' }
    $source = Join-Path $root 'guest\drivers\windows-display'
    Invoke-Native 'the display driver build' {
        & $msbuild (Join-Path $source 'GuesthouseDisplay.sln') /m /p:Configuration=Release /p:Platform=x64 /p:SignMode=Off
    }
    $built = Get-ChildItem -Recurse -LiteralPath $source -Filter 'GuesthouseDisplay.inf' |
        Where-Object { $_.FullName -match '\\x64\\Release\\' -and (Test-Path (Join-Path $_.DirectoryName 'GuesthouseDisplay.dll')) } |
        Select-Object -First 1
    if (-not $built) { throw 'The display driver build left no GuesthouseDisplay.dll and .inf in x64\Release.' }
    $built.DirectoryName
}

# The display driver's two files, its optional signed catalog, and its licences into the payload's
# guest\display-driver, which the service gives every Windows guest.
function Add-DisplayDriver([string]$From, [string]$Payload) {
    $to = Join-Path $Payload 'guest\display-driver'
    New-Item -ItemType Directory -Force $to | Out-Null
    $copied = @()
    foreach ($name in $displayDriverFiles) {
        $file = Join-Path $From $name
        if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "$From has no $name" }
        Copy-Item -LiteralPath $file $to
        $copied += $name
    }
    $catalog = Join-Path $From 'GuesthouseDisplay.cat'
    if (Test-Path -LiteralPath $catalog -PathType Leaf) {
        Copy-Item -LiteralPath $catalog $to
        $copied += 'GuesthouseDisplay.cat'
    }
    foreach ($name in 'LICENSE', 'LICENSE-MS-PL') {
        Copy-Item -LiteralPath (Join-Path $root "guest\drivers\windows-display\$name") $to
    }
    Write-Output "The display driver comes from $From ($(($copied | ForEach-Object { Get-Sha256 (Join-Path $to $_) }) -join ', '))."
}

# shared\remote-view\remoteman.json: the version of remoteman this installer carries, where its release files
# are, and each file's name and SHA-256.
function Read-Pin {
    $file = Join-Path $root 'shared\remote-view\remoteman.json'
    $pin = Get-Content -Raw $file | ConvertFrom-Json
    foreach ($key in 'host_setup', 'viewer_zip') {
        $entry = $pin.$key
        if (-not $entry -or -not $entry.file) { throw "$file has no $key.file" }
        if (-not $RemotemanUnpinned -and $entry.sha256 -notmatch '^[0-9a-fA-F]{64}$') {
            throw "$file pins no SHA-256 for $($entry.file) (it says '$($entry.sha256)'). Fill in remoteman's release there, or give -NoScreen."
        }
    }
    if (-not $pin.version) { throw "$file has no version" }
    if (-not $pin.base) { throw "$file has no base" }
    $pin
}

# One of remoteman's release files, checked against the pin: from -RemotemanFrom, or from the cache,
# or downloaded into it. Gives its path.
function Get-RemotemanFile($Pin, $Entry, [string]$Pattern) {
    $want = $Entry.sha256.ToLowerInvariant()
    if ($RemotemanFrom) {
        $path = Join-Path $RemotemanFrom $Entry.file
        if (-not (Test-Path -LiteralPath $path) -and $RemotemanUnpinned) {
            # A local build may carry another version in its name.
            $found = @(Get-ChildItem -LiteralPath $RemotemanFrom -Filter $Pattern | Sort-Object LastWriteTime -Descending)
            if ($found.Count -gt 0) { $path = $found[0].FullName }
        }
        if (-not (Test-Path -LiteralPath $path)) { throw "$RemotemanFrom has no $($Entry.file)" }
        if ($RemotemanUnpinned) {
            Write-Warning "$path is used unchecked (SHA-256 $(Get-Sha256 $path))."
        } elseif ((Get-Sha256 $path) -ne $want) {
            throw "$path has SHA-256 $(Get-Sha256 $path), and shared\remote-view\remoteman.json pins $want. Refused."
        }
        return $path
    }
    $cache = Join-Path $root "target\remoteman-cache\$($Pin.version)"
    New-Item -ItemType Directory -Force $cache | Out-Null
    $path = Join-Path $cache $Entry.file
    if (Test-Path -LiteralPath $path) {
        if ((Get-Sha256 $path) -eq $want) {
            Write-Information "remoteman: $($Entry.file) from the cache, $cache." -InformationAction Continue
            return $path
        }
        Write-Warning "The cached $path isn't what shared\remote-view\remoteman.json pins; downloading it again."
        Remove-Item -LiteralPath $path -Force
    }
    $url = $Pin.base.TrimEnd('/') + '/' + $Entry.file
    $part = "$path.part"
    Write-Information "remoteman: downloading $url" -InformationAction Continue
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        $ProgressPreference = 'SilentlyContinue'
        Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $part
    } catch {
        Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
        throw ("remoteman's $($Entry.file) couldn't be downloaded from $url, and isn't in $cache " +
            "($($_.Exception.Message)). Connect to the network and run this again, or give -RemotemanFrom FOLDER " +
            'with the two files, or give -NoScreen to build an installer without a Windows guest''s screen.')
    }
    $got = Get-Sha256 $part
    if ($got -ne $want) {
        Remove-Item -LiteralPath $part -Force
        throw "$url has SHA-256 $got, and shared\remote-view\remoteman.json pins $want. Refused: nothing of it is kept."
    }
    Move-Item -LiteralPath $part $path -Force
    $path
}

# remoteman's two files into the payload: the host's installer as it is, the viewer's zip unpacked.
function Add-Remoteman($Pin, [string]$To) {
    $setupExe = Get-RemotemanFile $Pin $Pin.host_setup 'remoteman-host-setup-*.exe'
    $zip = Get-RemotemanFile $Pin $Pin.viewer_zip 'remoteman-viewer-windows-*.zip'
    $screen = Join-Path $To 'screen'
    New-Item -ItemType Directory -Force $screen | Out-Null
    Copy-Item -LiteralPath $setupExe (Join-Path $screen 'remoteman-host-setup.exe')

    $viewer = Join-Path $To 'viewer'
    $unpacked = Join-Path $Out 'viewer-unpacked'
    if (Test-Path $unpacked) { Remove-Item -Recurse -Force $unpacked }
    Expand-Archive -LiteralPath $zip -DestinationPath $unpacked
    # The zip's files, or the one folder it holds them in.
    $top = $unpacked
    $inside = @(Get-ChildItem -LiteralPath $unpacked)
    if ($inside.Count -eq 1 -and $inside[0].PSIsContainer) { $top = $inside[0].FullName }
    if (-not (Test-Path (Join-Path $top 'remoteman.exe'))) { throw "$zip has no remoteman.exe" }
    New-Item -ItemType Directory -Force $viewer | Out-Null
    Copy-Item -Recurse (Join-Path $top '*') $viewer
    # Its licences go with it: remoteman's, and FFmpeg's, beside remoteman.exe or in its licences\
    # folder, where remoteman's release puts them.
    $noticeFolders = @($viewer, (Join-Path $viewer 'licences')) | Where-Object { Test-Path -LiteralPath $_ }
    $notices = @(Get-ChildItem -LiteralPath $noticeFolders -File | Where-Object { $_.Name -match 'licen[cs]e|copying|notice|lgpl' })
    if ($notices.Count -eq 0) { throw "$zip has no licence files beside remoteman.exe or in its licences\ (remoteman's LICENSE and FFmpeg's LGPL); it can't be shipped like that." }
    Write-Output "remoteman's viewer carries: $(($notices | ForEach-Object Name) -join ', ')."

    # The installer's THIRD-PARTY.md says which remoteman it carries.
    $which = if ($RemotemanUnpinned) { 'remoteman (a trial build: NOT checked against shared\remote-view\remoteman.json)' } else { "remoteman $($Pin.version)" }
    $lines = @(
        '',
        '## remoteman in this installer',
        '',
        "This installer carries $which, under the GNU General Public License, version 3 or later (its releases before 0.1.3 were under the MIT licence): ``screen\remoteman-host-setup.exe`` (from $(Split-Path -Leaf $setupExe)) and ``viewer\`` (from $(Split-Path -Leaf $zip)). The licence and notice files that came with the viewer are in ``viewer\`` and ``viewer\licences\``: $(($notices | ForEach-Object Name) -join ', ')."
    )
    Add-Content -Path (Join-Path $To 'THIRD-PARTY.md') -Value $lines -Encoding UTF8
}

# Copies ruxn-mcp.exe into the payload root beside the service and viewer, and notes it in THIRD-PARTY.md.
function Add-Mcp([string]$From, [string]$To) {
    $src = Join-Path $From 'ruxn-mcp.exe'
    if (-not (Test-Path -LiteralPath $src -PathType Leaf)) { throw "$From has no ruxn-mcp.exe" }
    Copy-Item -LiteralPath $src $To
    $lines = @(
        '',
        '## ruxn-mcp in this installer',
        '',
        'This installer carries `ruxn-mcp.exe` (https://github.com/ruxnlabs/ruxn-mcp), RUXN LLC, under MIT OR Apache-2.0.'
    )
    Add-Content -Path (Join-Path $To 'THIRD-PARTY.md') -Value $lines -Encoding UTF8
}

# windows\winfsp.json: the version of WinFsp this installer carries, and its installer's name, URL
# and SHA-256.
function Read-WinfspPin {
    $file = Join-Path $root 'windows\winfsp.json'
    $pin = Get-Content -Raw $file | ConvertFrom-Json
    $entry = $pin.installer
    if (-not $pin.version) { throw "$file has no version" }
    if (-not $entry -or -not $entry.file -or -not $entry.url) { throw "$file has no installer.file and installer.url" }
    if ($entry.sha256 -notmatch '^[0-9a-fA-F]{64}$') { throw "$file pins no SHA-256 for $($entry.file) (it says '$($entry.sha256)')." }
    # Its source, which the release publishes beside the installer, as GPLv3 asks of whoever passes on
    # its installer.
    $source = $pin.source
    if (-not $source -or -not $source.file -or -not $source.url -or $source.sha256 -notmatch '^[0-9a-fA-F]{64}$') {
        throw "$file has no source.file, source.url and source.sha256 for WinFsp's source."
    }
    $pin
}

# WinFsp's installer, checked against the pin: from the cache, or downloaded into it. A file that
# isn't the pin's is never kept. Gives its path.
function Get-WinfspInstaller($Pin) {
    $entry = $Pin.installer
    $want = $entry.sha256.ToLowerInvariant()
    $cache = Join-Path $root "target\winfsp-cache\$($Pin.version)"
    New-Item -ItemType Directory -Force $cache | Out-Null
    $path = Join-Path $cache $entry.file
    if (Test-Path -LiteralPath $path) {
        if ((Get-Sha256 $path) -eq $want) {
            Write-Information "WinFsp: $($entry.file) from the cache, $cache." -InformationAction Continue
            return $path
        }
        Write-Warning "The cached $path isn't what windows\winfsp.json pins; deleting it and downloading it again."
        Remove-Item -LiteralPath $path -Force
    }
    $part = "$path.part"
    Write-Information "WinFsp: downloading $($entry.url)" -InformationAction Continue
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        $ProgressPreference = 'SilentlyContinue'
        Invoke-WebRequest -UseBasicParsing -Uri $entry.url -OutFile $part
    } catch {
        Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
        throw "WinFsp's $($entry.file) couldn't be downloaded from $($entry.url), and isn't in $cache ($($_.Exception.Message)). Connect to the network and run this again."
    }
    $got = Get-Sha256 $part
    if ($got -ne $want) {
        Remove-Item -LiteralPath $part -Force
        throw "$($entry.url) has SHA-256 $got, and windows\winfsp.json pins $want. Refused: nothing of it is kept."
    }
    Move-Item -LiteralPath $part $path -Force
    $path
}

# WinFsp's installer and licence into the payload's guest\ folder, which the service gives a guest
# with a shared folder, and a line of THIRD-PARTY.md saying so.
function Add-Winfsp($Pin, [string]$To) {
    $msi = Get-WinfspInstaller $Pin
    $guest = Join-Path $To 'guest'
    New-Item -ItemType Directory -Force $guest | Out-Null
    Copy-Item -LiteralPath $msi (Join-Path $guest 'winfsp.msi')
    Copy-Item -LiteralPath (Join-Path $root 'windows\installer\WinFsp-License.txt') $guest
    $sourceAt = "https://files.ruxn.com/p/guesthouse/$($Pin.source.file)"
    $lines = @(
        '',
        '## WinFsp in this installer',
        '',
        "This installer carries WinFsp $($Pin.version) ($(Split-Path -Leaf $msi)), WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos, https://github.com/winfsp/winfsp, as its project released it and unmodified, as ``guest\winfsp.msi``. It is under the GNU General Public License, version 3, and passed on under the GPLv3's own terms; ``guest\WinFsp-License.txt`` is its licence. Its complete source, the source of WinFsp $($Pin.version) as its project tagged it (v$($Pin.version)), is at $sourceAt (SHA-256 $($Pin.source.sha256)) and beside this installer in its GitHub release, at no charge, for as long as this installer is offered. ``guest\guesthouse-guest-share.exe``, which loads WinFsp's DLL in the guest, is Guesthouse's own, under GPL-2.0-or-later, and is passed on under the GPLv3; its source is Guesthouse's repository, https://github.com/ruxnlabs/guesthouse. The service puts these in a Windows guest that has a shared folder, which installs WinFsp and mounts the folder as a drive."
    )
    Add-Content -Path (Join-Path $To 'THIRD-PARTY.md') -Value $lines -Encoding UTF8
}

Push-Location $root
try {
    Invoke-Native 'the installer build' { cargo build --release --locked -p guesthouse-installer-windows }
    $meta = & cargo metadata --format-version 1 --locked --no-deps | ConvertFrom-Json
    $release = Join-Path $meta.target_directory 'release'

    if (-not $Payload) {
        # The pin is read first: a pin with no hashes stops the build before anything is built.
        $pin = $null
        if ($NoScreen) { Write-Output 'No screen: -NoScreen was given.' } else { $pin = Read-Pin }
        $winfspPin = Read-WinfspPin
        if ($DisplayDriver -and $BuildDisplayDriver) { throw 'Give -DisplayDriver FOLDER or -BuildDisplayDriver, not both.' }
        if ($DisplayDriver) {
            foreach ($name in $displayDriverFiles) {
                if (-not (Test-Path -LiteralPath (Join-Path $DisplayDriver $name) -PathType Leaf)) { throw "$DisplayDriver has no $name" }
            }
        } elseif ($BuildDisplayDriver) {
            $DisplayDriver = Build-DisplayDriver
        }
        # These too are checked before anything is built.
        $ownVmm = $null
        if ($Firmware -or $TpmLibrary) {
            $ownVmm = Read-OwnVmmPart $Firmware $TpmLibrary
        } elseif (Test-OwnVmmOn) {
            Write-Warning ("This installer has nothing of Guesthouse's own VMM, and the app will say so. " +
                'Give -Firmware FOLDER and -TpmLibrary FOLDER.')
        } else {
            Write-Output "Nothing of Guesthouse's own VMM is in it: neither -Firmware nor -TpmLibrary was given."
        }

        Invoke-Native 'the build' {
            cargo build --release --locked -p guesthouse-service -p guesthouse-host-windows -p guesthouse-hcs-boot `
                -p guesthouse-nvapi-shim -p guesthouse-screen-windows -p guesthouse-screen-helper
        }
        if ($ownVmm) { Build-OwnVmm $ownVmm $release }
        # The program a Windows guest mounts its shared folder with. Its package may not be in the
        # workspace yet, and then the installer is built without it.
        $shareExe = $null
        if ($meta.packages | Where-Object { $_.name -eq 'guesthouse-guest-share' }) {
            Invoke-Native 'the share program build' { cargo build --release --locked -p guesthouse-guest-share }
            $shareExe = Join-Path $release 'guesthouse-guest-share.exe'
            if (-not (Test-Path -LiteralPath $shareExe)) { throw "$shareExe wasn't built" }
        } else {
            Write-Warning ('The workspace has no guesthouse-guest-share package, so this installer has no program for a Windows guest ' +
                'to mount a shared folder with: those guests will have no drive.')
        }
        $appFolder = ''
        if ($NoApp) {
            Write-Output 'No app: -NoApp was given.'
        } elseif ($App) {
            if (-not (Test-Path (Join-Path $App 'guesthouse-app.exe'))) { throw "$App has no guesthouse-app.exe" }
            $appFolder = $App
        } elseif (Test-Path (Join-Path $root 'windows\app\stage.ps1')) {
            $appFolder = Join-Path $Out 'app-folder'
            Invoke-Native "the app's stage.ps1" {
                powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $root 'windows\app\stage.ps1') -Out $appFolder
            }
        } elseif (Test-Path (Join-Path $release 'guesthouse-app.exe')) {
            $appFolder = Join-Path $Out 'app-folder'
            if (Test-Path $appFolder) { Remove-Item -Recurse -Force $appFolder }
            New-Item -ItemType Directory -Force $appFolder | Out-Null
            Copy-Item (Join-Path $release 'guesthouse-app.exe') $appFolder
        }
        if ($appFolder) {
            Write-Output "The app comes from $appFolder."
        } else {
            Write-Warning ('No app files were found, so this installer has the service and the tools only. ' +
                'Build the app (windows\app), then run this again, or give -App FOLDER, a folder with ' +
                'guesthouse-app.exe.')
        }
        $Payload = Join-Path $Out 'payload'
        if (Test-Path $Payload) { Remove-Item -Recurse -Force $Payload }
        New-Item -ItemType Directory -Force $Payload | Out-Null
        foreach ($exe in 'guesthouse-service.exe', 'guesthouse-serial-relay.exe', 'guesthouse-viewer.exe', 'guesthouse-hcs-boot.exe') {
            Copy-Item (Join-Path $release $exe) $Payload
        }
        Copy-Item (Join-Path $root 'windows\installer\setup.ps1'), (Join-Path $root 'LICENSE'), (Join-Path $root 'THIRD-PARTY.md') $Payload
        New-Item -ItemType Directory -Force (Join-Path $Payload 'guest') | Out-Null
        Copy-Item (Join-Path $release 'nvapi64.dll') (Join-Path $Payload 'guest')
        Copy-Item (Join-Path $release 'guesthouse-screen-helper.exe') (Join-Path $Payload 'guest')
        if ($shareExe) { Copy-Item $shareExe (Join-Path $Payload 'guest') }
        if ($DesktopFiles) {
            $presenter = $null
            foreach ($distro in Get-ChildItem -Directory $DesktopFiles | Where-Object Name -ne 'source') {
                foreach ($file in 'ghkms-mesa.tar.gz', 'guesthouse-presenter') {
                    if (-not (Test-Path (Join-Path $distro.FullName $file))) { throw "$($distro.FullName) has no $file" }
                }
                $to = Join-Path $Payload "guest\linux-desktop\$($distro.Name)"
                New-Item -ItemType Directory -Force $to | Out-Null
                Copy-Item (Join-Path $distro.FullName '*') $to
                $presenter = Join-Path $distro.FullName 'guesthouse-presenter'
            }
            if ($presenter) {
                $source = Join-Path $Payload 'guest\linux-desktop\source'
                New-Item -ItemType Directory -Force (Join-Path $source 'mesa-patches') | Out-Null
                Copy-Item $presenter, (Join-Path $root 'guest\linux\desktop-files\build.sh') $source
                Copy-Item (Join-Path $root 'guest\linux\desktop-files\mesa-patches\*.patch') (Join-Path $source 'mesa-patches')
            }
        }
        Add-Winfsp $winfspPin $Payload
        if ($DisplayDriver) {
            Add-DisplayDriver $DisplayDriver $Payload
        } else {
            Write-Warning ('This installer has no display driver, so the Windows guests of a PC it is installed on have no screen ' +
                'in the app. Give -DisplayDriver FOLDER, a build of guest\drivers\windows-display, or -BuildDisplayDriver.')
        }
        if ($appFolder) { Copy-Item -Recurse $appFolder (Join-Path $Payload 'app') }
        if ($pin) {
            Copy-Item (Join-Path $root 'windows\installer\GPL-3.0.txt') $Payload
            Add-Remoteman $pin $Payload
        }
        if ($McpFrom) { Add-Mcp $McpFrom $Payload }
        if ($ownVmm) { Add-OwnVmm $ownVmm $release $Payload }
    }
    if (-not (Test-Path (Join-Path $Payload 'setup.ps1'))) { throw "$Payload has no setup.ps1" }

    # Anybody can unpack an installer.
    foreach ($file in Get-ChildItem -File -Recurse -Force -LiteralPath $Payload) { Assert-NoPrivateKey $file.FullName }

    $setup = Join-Path $Out "guesthouse-setup-$Version.exe"
    $exe = Join-Path $release 'guesthouse-setup.exe'
    # The uninstaller, made here and not at the install, so that a build which signs the payload's
    # files signs it too and packs again with -Payload: it goes over the one the setup writes as it
    # installs, which no signature covers. One that is there already (signed) is kept.
    $uninstaller = Join-Path $Payload 'uninstall.exe'
    if (-not (Test-Path -LiteralPath $uninstaller)) {
        $p = Start-Process -FilePath $exe -ArgumentList @('--pack', '--uninstaller', '--version', $Version, '--out', "`"$uninstaller`"") `
            -NoNewWindow -Wait -PassThru -RedirectStandardOutput (Join-Path $Out 'pack-uninstaller.txt')
        if ($p.ExitCode -ne 0) { throw "making the uninstaller failed ($($p.ExitCode))" }
    }
    $report = Join-Path $Out 'pack.txt'
    # The installer is a windowed program: started this way so that it is waited for.
    $p = Start-Process -FilePath $exe -ArgumentList @('--pack', '--payload', "`"$Payload`"", '--version', $Version, '--out', "`"$setup`"") `
        -NoNewWindow -Wait -PassThru -RedirectStandardOutput $report
    Get-Content $report
    if ($p.ExitCode -ne 0) { throw "packing failed ($($p.ExitCode))" }
    # Also of a payload that was made before, as one whose files were signed since. One part of the own VMM is enough to
    # ask for all of them.
    if ('guesthouse-vmm.exe', 'guesthouse-tpm.exe', 'firmware' | Where-Object { Test-Path -LiteralPath (Join-Path $Payload $_) }) {
        Assert-OwnVmmPacked $exe $setup $Payload (Join-Path $Out 'packed.txt')
    }
    # Its SHA-256 beside it, as sha256sum writes one ("<hex>  <file>"), for whoever downloads it.
    $sum = "$setup.sha256"
    [IO.File]::WriteAllText($sum, "$(Get-Sha256 $setup)  $(Split-Path -Leaf $setup)`n", (New-Object Text.ASCIIEncoding))
    Write-Output "Built $setup"
    Write-Output "  and $sum"
    if ($RemotemanUnpinned -and -not $NoScreen) { Write-Warning $unpinnedWarning }
} finally { Pop-Location }
