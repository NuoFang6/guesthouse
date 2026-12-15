if (((Get-Item -LiteralPath $dir -Force -ErrorAction Stop).Attributes -band [IO.FileAttributes]::ReparsePoint) -or
    (Get-Acl -LiteralPath $dir -ErrorAction Stop).GetOwner([Security.Principal.SecurityIdentifier]).Value -notin 'S-1-5-18','S-1-5-32-544') {
    throw 'Unsafe Guesthouse folder'
}
# Only SYSTEM and administrators may change what SYSTEM runs from this folder.
& icacls.exe $dir /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX' /Q | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'Cannot protect the agent folder' }
