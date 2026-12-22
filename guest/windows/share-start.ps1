# Sent by the host through the agent once the desktop is up, on a machine with a shared folder.
# Windows' WebDAV client does the work. A drive belongs to one logon, so the mapping runs as the user,
# by the helper in the user's session. It lasts until the guest shuts down.
. 'C:\Program Files\Guesthouse\session.ps1'
# Windows refuses files over 50 MB here, to stop a web server filling the disk. This is the largest
# it allows, 4 GiB less a byte, and it needs a restart of the service. A Windows that also starts the PC
# itself, which the host says with $alsoStartsPc, keeps the limit it has.
$parameters = 'HKLM:\SYSTEM\CurrentControlSet\Services\WebClient\Parameters'
if (-not $alsoStartsPc -and (Get-ItemProperty $parameters).FileSizeLimitInBytes -ne -1) {
    Set-ItemProperty $parameters FileSizeLimitInBytes -1 -Type DWord
    Stop-Service WebClient -Force -ea 0
}
Start-Service WebClient
# The host puts the share's address here. It holds the key the folder is served under, and only the
# user's own logon has the drive.
$address = '@SHARE_ADDRESS@'
$key = ($address.TrimEnd('/') -split '/')[-1]
$map = "if (-not (net use | Select-String -SimpleMatch '$key')) { net use * $address /persistent:no }"
$result = Invoke-SessionCommand $map -Seconds 20
if ($result.Nobody) { 'nobody is logged in' } elseif (-not $result.Ran) { "not mapped: $($result.Trouble)" } elseif ($result.Code -eq 0) { 'mapped' } else { 'not mapped' }
