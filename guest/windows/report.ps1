# What a bug report takes from a running Windows guest, sent by the host when the tester asks for a
# report. It only reads: the logs Guesthouse's own guest pieces write, recent events from the display
# stack and about devices that failed to start, the display devices as Windows sees them, Windows'
# build, and whether a crash dump was written, by name, time and size. Never a dump's contents, memory
# or anyone's files.
# Each part starts with a line '=== name', which the host splits on. 'names' is the accounts and the
# computer's name, which the host takes out of the rest and never puts in the report.
$ErrorActionPreference = 'SilentlyContinue'
$mostLines = 2000
$mostEvents = 300
# An event's message goes on one line. Plug and Play's put the problem and its status on the lines
# after the first, so the whole message is kept, up to this many characters.
$mostMessage = 800
$eventDays = 7
# The logs Guesthouse's guest pieces write: setup, the NVIDIA driver files, the agent's service, and
# the console's work, the display driver's take-over and the basic display's mode.
$logs = [ordered]@{
    'setup-out.log' = 'C:\ProgramData\Guesthouse\setup-out.log'
    'setup.log' = 'C:\ProgramData\Guesthouse\setup.log'
    'nv-files.log' = 'C:\ProgramData\Guesthouse\nv-files.log'
    'agent-service.log' = 'C:\ProgramData\Guesthouse\agent-service.log'
    'console.log' = 'C:\ProgramData\Guesthouse\cap\console.log'
    # The window app's timeline: the host's link, the display driver and GPU resets, with no names.
    'timeline.1.log' = 'C:\ProgramData\Guesthouse\timeline.1.log'
    'timeline.log' = 'C:\ProgramData\Guesthouse\timeline.log'
    # On a Mac host: what the display driver and the guest agent write.
    'guesthouse-driver.log' = 'C:\Windows\Temp\guesthouse-driver.log'
    'agent.log' = 'C:\ProgramData\Guesthouse\agent.log'
}
# Who writes about the display stack in the System log. 4101 is a driver that stopped answering and
# was recovered, the timeout and reset a device-removed error follows from.
$providers = @('Display', 'Microsoft-Windows-DxgKrnl', 'dxgkrnl', 'nvlddmkm', 'amdkmdag', 'amdwddmg', 'BasicDisplay', 'BasicRender')
# None of those says when Windows stops a device. Plug and Play does, in the System log: 411 is a
# device that had a problem starting, 219 a driver that failed to load. Its other events are about
# every device there is, so only these two are taken.
$pnpProvider = 'Microsoft-Windows-Kernel-PnP'
$pnpEvents = @(411, 219)
# Windows logs this 219 for the Guesthouse display at every boot, on a healthy guest too, so it says
# nothing and only misleads.
$usualPnp = 'WUDFRd*ROOT\DISPLAY\*0xC0000365'
# The graphics kernel writes its own logs, apart from System: where it says it reset or stopped an
# adapter. Every event in them is about the display stack. They're named with a hyphen where Event
# Viewer shows a slash.
$graphicsLogs = @('Microsoft-Windows-DxgKrnl-Admin', 'Microsoft-Windows-DxgKrnl-Operational')
# A program that crashed names its faulting module and the exception (Application Error 1000), one
# that stopped answering is Application Hang 1002, and Windows Error Reporting 1001 says what it did
# with either. They are what a game's crash leaves.
$programEvents = @(
    @{ LogName = 'Application'; ProviderName = 'Application Error'; Id = 1000 },
    @{ LogName = 'Application'; ProviderName = 'Application Hang'; Id = 1002 },
    @{ LogName = 'Application'; ProviderName = 'Windows Error Reporting'; Id = 1001 }
)
$dumps = @('C:\Windows\MEMORY.DMP', 'C:\Windows\Minidump\*.dmp', 'C:\Windows\LiveKernelReports\*\*.dmp')

'=== names'
$env:COMPUTERNAME
(Get-CimInstance Win32_ComputerSystem).UserName -replace '^.*\\', ''
Get-LocalUser | Where-Object Enabled | ForEach-Object Name

foreach ($name in $logs.Keys) {
    "=== log $name"
    if (Test-Path -LiteralPath $logs[$name]) { Get-Content -LiteralPath $logs[$name] -Tail $mostLines }
    else { '(not there)' }
}

# remoteman's host, when the machine can be viewed from other devices, logs how long each picture took
# to take and encode, which encoder it opened and what it did to the screens. Only those lines are
# taken: its lines about a device have the device's name and address, and stay in the guest.
$remoteLog = 'C:\ProgramData\remoteman\host\host.log'
$remoteParts = ' remoteman_host::(pipeline|encode|capture|display|awake): '
$remoteRead = 20000
'=== log remote-view.log'
if (Test-Path -LiteralPath $remoteLog) {
    Get-Content -LiteralPath $remoteLog -Tail $remoteRead | Where-Object { $_ -match $remoteParts } |
        Select-Object -Last $mostLines
}
else { '(not there)' }

'=== events'
$since = (Get-Date).AddDays(-$eventDays)
$system = Get-WinEvent -FilterHashtable @{ LogName = 'System'; StartTime = $since } -MaxEvents 20000 |
    Where-Object {
        $providers -contains $_.ProviderName -or $_.ProviderName -like '*Guesthouse*' -or
            ($_.ProviderName -eq $pnpProvider -and $pnpEvents -contains $_.Id -and
                -not ($_.Id -eq 219 -and $_.Message -like "*$usualPnp*"))
    }
# A log Windows doesn't have stops the whole script with "The parameter is incorrect", whatever the
# error preference, and with it every part after this one, so each is tried on its own.
$graphics = foreach ($log in $graphicsLogs) {
    try { Get-WinEvent -FilterHashtable @{ LogName = $log; StartTime = $since } -MaxEvents $mostEvents } catch { }
}
@($system) + @($graphics) | Where-Object { $_ } | Sort-Object TimeCreated -Descending |
    Select-Object -First $mostEvents |
    ForEach-Object {
        $record = $_
        $lines = $record.Message -split "`r?`n" | ForEach-Object { $_.Trim() } | Where-Object { $_ }
        $message = $lines -join ' | '
        if ($message.Length -gt $mostMessage) { $message = $message.Substring(0, $mostMessage) }
        "$($record.TimeCreated.ToString('s')) $($record.ProviderName) $($record.Id) $($record.LevelDisplayName): $message"
    }

'=== programs'
$crashes = foreach ($filter in $programEvents) {
    try { Get-WinEvent -FilterHashtable ($filter + @{ StartTime = $since }) -MaxEvents $mostEvents } catch { }
}
@($crashes) | Where-Object { $_ } | Sort-Object TimeCreated -Descending | Select-Object -First $mostEvents |
    ForEach-Object {
        $lines = $_.Message -split "`r?`n" | ForEach-Object { $_.Trim() } | Where-Object { $_ }
        $message = $lines -join ' | '
        if ($message.Length -gt $mostMessage) { $message = $message.Substring(0, $mostMessage) }
        "$($_.TimeCreated.ToString('s')) $($_.ProviderName) $($_.Id): $message"
    }

'=== adapter'
Get-CimInstance Win32_VideoController | ForEach-Object {
    "$($_.Name), driver $($_.DriverVersion) of $($_.DriverDate), $($_.AdapterCompatibility), status $($_.Status)"
}
# Every display device Plug and Play has, started or not, with its problem and the status its driver
# failed with, which say why Windows stopped it. A device with no problem has neither.
'--- display devices'
Get-PnpDevice -Class Display | ForEach-Object {
    $failed = (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName 'DEVPKEY_Device_ProblemStatus').Data
    $status = if ($null -ne $failed) { '0x{0:X8}' -f $failed } else { 'none' }
    "$($_.FriendlyName), $($_.InstanceId), $($_.Status), problem $($_.Problem) ($([int]$_.ConfigManagerErrorCode)), problem status $status"
}

'=== windows'
$os = Get-CimInstance Win32_OperatingSystem
$revision = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion').UBR
"$($os.Caption) $($os.Version).$revision"

'=== dumps'
foreach ($pattern in $dumps) {
    Get-ChildItem -Path $pattern -File | ForEach-Object { "$($_.FullName), $($_.LastWriteTime.ToString('s')), $($_.Length) bytes" }
}
'=== end'
