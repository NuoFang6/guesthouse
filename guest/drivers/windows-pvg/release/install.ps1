# SPDX-License-Identifier: GPL-2.0-or-later
#
# DRAFT. Not run in a guest yet: every line is unproven until it is.
#
# Installs the Guesthouse graphics driver in a Windows guest, from the folder this script is in (the
# release package, as the Mac app puts it on the stick). It takes ALREADY-SIGNED files and signs
# nothing: no key is needed or present. It
#   1. refuses a folder with a private key in it,
#   2. trusts the public certificate, when it is for signing code and nothing else, in the machine's Root and TrustedPublisher stores,
#   3. turns test signing on if it is not on,
#   4. installs the driver with pnputil and turns hibernation off, after which the screen would stay
#      black (Stop-Hibernation in setup.ps1),
#   5. installs the Kosmodrom panel in Program Files and the common Start menu when supplied,
#   6. installs the display resize helper that applies live mode requests in the signed-in session,
#   7. says how it went on the first serial port, in the words the Mac app waits for,
#   8. restarts the machine if asked to (-Restart).
# It exits 0 when the driver is in (3010, which asks for a restart, counts), and otherwise with
# Windows' own error code, which the Mac app shows as "Windows turned the driver away with error".
param([switch]$Restart)

$Here = (Split-Path -Parent $MyInvocation.MyCommand.Path).TrimEnd('\')
$Certificate = Join-Path $Here 'ruxn-driver.cer'
$Inf = Join-Path $Here 'ruxnwddm-full.inf'
$RebootNeeded = 3010
$NotTrusted = 0x800b0109
$PrivateKey = 0xe0000001
$NoCertificate = 0xe0000002
$PanelInstallFailed = 0xe0000003
$ResizeInstallFailed = 0xe0000004

# What the Mac app waits for on the serial port (mac/host/src/install/windows.rs, `marker`).
function Say([string]$Text) {
	Write-Information $Text -InformationAction Continue
	try {
		$port = New-Object System.IO.Ports.SerialPort COM1, 115200
		$port.Open()
		$port.WriteLine($Text)
		$port.Close()
	} catch { }
}

# Windows' error codes are 32 bits, and most have the top bit set. PowerShell reads such a number
# as negative (0x800b0109 as written, or pnputil's exit code) and will not make it a [uint32], nor a
# large [uint32] an [int]: either stopped this function before it said anything, and the script
# went on to say the driver was installed. So the code is taken as it comes and its low 32 bits
# are said and returned.
function Stop-With([long]$Code) {
	$bits = $Code -band 4294967295
	Say ('guesthouse: driver failed 0x{0:x8}' -f $bits)
	exit ([BitConverter]::ToInt32([BitConverter]::GetBytes([uint32]$bits), 0))
}

# The certificate names what it is for: signing code and nothing else. One that names no use is
# good for every use once it is a trusted root (a web server's too), so it is not trusted either.
function Test-CodeSigningOnly([string]$Path) {
	$certificate = New-Object System.Security.Cryptography.X509Certificates.X509Certificate2 $Path
	$named = $false
	foreach ($extension in $certificate.Extensions) {
		if ($extension -is [System.Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension]) {
			foreach ($use in $extension.EnhancedKeyUsages) {
				if ($use.Value -ne '1.3.6.1.5.5.7.3.3') { return $false }
				$named = $true
			}
		}
	}
	return $named
}

function Install-KosmodromPanel([string]$Source) {
	$folder = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'Guesthouse\Kosmodrom'
	$target = Join-Path $folder 'guesthouse-kosm-panel.exe'
	$pending = Join-Path $folder ("panel-{0}.exe" -f [Guid]::NewGuid().ToString('N'))
	New-Item -ItemType Directory -Force -Path $folder -ErrorAction Stop | Out-Null
	try {
		Copy-Item -LiteralPath $Source -Destination $pending -ErrorAction Stop
		if ((Get-AuthenticodeSignature -LiteralPath $pending -ErrorAction Stop).Status -ne 'Valid') {
			throw 'Windows could not verify the Kosmodrom panel signature.'
		}
		if (-not (Test-Path -LiteralPath $target)) {
			[IO.File]::Move($pending, $target)
		} elseif ((Get-FileHash -LiteralPath $target -ErrorAction Stop).Hash -ne
				(Get-FileHash -LiteralPath $pending -ErrorAction Stop).Hash) {
			[IO.File]::Replace($pending, $target, [NullString]::Value)
		}
		$startMenu = [Environment]::GetFolderPath('CommonPrograms')
		$shell = New-Object -ComObject WScript.Shell -ErrorAction Stop
		$shortcut = $shell.CreateShortcut((Join-Path $startMenu 'Kosmodrom.lnk'))
		$shortcut.TargetPath = $target
		$shortcut.WorkingDirectory = $folder
		$shortcut.IconLocation = "$target,0"
		$shortcut.Description = 'Kosmodrom graphics settings'
		$shortcut.Save()
	} finally {
		Remove-Item -LiteralPath $pending -Force -ErrorAction SilentlyContinue
	}
}

function Install-DisplayResize {
    $source = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'GuesthouseResize.cs'))
    $folder = Join-Path $env:ProgramFiles 'Guesthouse'
    $program = Join-Path $folder 'GuesthouseResize.exe'
    $task = 'Guesthouse Display Resize'
    New-Item -ItemType Directory -Force $folder -ErrorAction Stop | Out-Null
    $temp = Join-Path $folder (([Guid]::NewGuid().ToString()) + '.exe')
    $paused = $false
    try {
        Add-Type -TypeDefinition $source -ReferencedAssemblies System.Windows.Forms,System.Drawing -OutputType WindowsApplication -OutputAssembly $temp -ErrorAction Stop
        $old = Get-ScheduledTask -TaskName $task -ErrorAction SilentlyContinue
        if ($old) {
            Disable-ScheduledTask -InputObject $old -ErrorAction Stop | Out-Null
            $paused = $true
            Stop-ScheduledTask -InputObject $old -ErrorAction Stop
        }
        # The task may report Ready while its executable is still releasing the session mutex.
        foreach ($previous in @(Get-Process -Name GuesthouseResize -ErrorAction SilentlyContinue)) {
            if ($previous.Path -eq $program -and !$previous.HasExited) {
                if (!$previous.WaitForExit(1500)) {
                    $previous.Kill()
                    if (!$previous.WaitForExit(5000)) { throw "GuesthouseResize is still in use." }
                }
            }
        }
        if ([IO.File]::Exists($program)) {
            for ($i = 0; ; $i++) {
                try {
                    [IO.File]::Replace($temp, $program, [System.Management.Automation.Language.NullString]::Value)
                    break
                } catch [IO.IOException] {
                    if ($i -ge 20) { throw }
                    Start-Sleep -Milliseconds 100
                }
            }
        } else { [IO.File]::Move($temp, $program) }

        $action = New-ScheduledTaskAction -Execute $program
        $trigger = New-ScheduledTaskTrigger -AtLogOn
        $principal = New-ScheduledTaskPrincipal -GroupId 'S-1-5-32-545' -RunLevel Limited
        $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances Parallel
        Register-ScheduledTask -TaskName $task -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Force -ErrorAction Stop | Out-Null
        $paused = $false
        if (Get-Process explorer -ErrorAction SilentlyContinue) {
            Start-ScheduledTask -TaskName $task -ErrorAction Stop
        }
    } catch {
        if ($paused) {
            Enable-ScheduledTask -TaskName $task -ErrorAction SilentlyContinue | Out-Null
            Start-ScheduledTask -TaskName $task -ErrorAction SilentlyContinue
        }
        throw
    } finally {
        if ([IO.File]::Exists($temp)) { [IO.File]::Delete($temp) }
    }
}

# 1. No private key, whoever put it here.
if (Get-ChildItem -Path $Here -File | Where-Object { $_.Extension -in '.pfx', '.p12', '.pvk', '.key', '.snk' }) {
	Stop-With $PrivateKey
}
if (-not (Test-Path $Certificate)) { Stop-With $NoCertificate }
if (-not (Test-CodeSigningOnly $Certificate)) { Stop-With $NotTrusted }

# 2. Trust the public certificate, in the two stores the driver's signature is checked against.
foreach ($store in 'Root', 'TrustedPublisher') {
	Import-Certificate -FilePath $Certificate -CertStoreLocation "Cert:\LocalMachine\$store" | Out-Null
}

# The catalog must now check out, or Windows would turn the driver away; say so before it does.
foreach ($name in 'ruxnwddm-full.cat', 'ruxnwddm.sys') {
	$signature = Get-AuthenticodeSignature (Join-Path $Here $name)
	if ($signature.Status -ne 'Valid') { Stop-With $NotTrusted }
}

# 3. Test signing, which the certificate needs to load a kernel driver in this guest. It takes
# effect at the next start, which is the restart that follows.
$current = (bcdedit /enum '{current}') -join "`n"
if ($current -notmatch 'testsigning\s+Yes') {
	bcdedit /set testsigning on | Out-Null
	if ($LASTEXITCODE -ne 0) { Stop-With $LASTEXITCODE }
}

# 4. The driver.
pnputil /add-driver $Inf /install
$code = $LASTEXITCODE
if ($code -ne 0 -and $code -ne $RebootNeeded) { Stop-With $code }
powercfg.exe /hibernate off

# 5. Older driver packages predate the panel.
$panel = Join-Path $Here 'guesthouse-kosm-panel.exe'
if (Test-Path -LiteralPath $panel -PathType Leaf) {
	try {
		Install-KosmodromPanel $panel
	} catch {
		Say "guesthouse: installing Kosmodrom failed: $($_.Exception.Message)"
		Stop-With $PanelInstallFailed
	}
}

# 6. Windows applies the miniport's live mode requests in the signed-in desktop session.
try { Install-DisplayResize } catch {
    Write-Warning $_
    Stop-With $ResizeInstallFailed
}

# 7 and 8.
Say 'guesthouse: driver installed'
if ($Restart) { Restart-Computer -Force }
exit 0
