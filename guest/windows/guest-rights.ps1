# Sent by the host through the agent at every start, and run by setup.ps1 from the disc as Windows
# sets itself up, so a guest made before this has it from its next start. SYSTEM runs what is in
# Guesthouse's folders, its programs in Program Files and what they keep in ProgramData, and in
# C:\gpupv on a guest from before those, so only SYSTEM and administrators may change anything
# there. Everyone may read them, but the token and the keys of the viewer's helpers' starts (session.ps1),
# which are for SYSTEM and administrators alone. Nothing
# in the users' sessions writes there: what runs in a session says what it did to the helper that ran
# it, and the agent's service keeps that. A guest from before this gave the account at the console
# the token, and whoever signs in a file or two, and each repair here takes that away again.
# The host puts logon-secret.ps1 before this, whose step takes the sign-in password out of the registry.
#
# For a Windows on a drive of the PC, which also starts the PC itself, the host puts $alsoStartsPc
# before this in its place. Then only Guesthouse's two folders are looked after, and nothing else of
# that Windows is read or changed: not its answer file, not its sign-in, and nothing at C:\gpupv.

# SYSTEM is S-1-5-18, the administrators' group S-1-5-32-544 and the users' group S-1-5-32-545, the
# same in every language.
function Get-Sid([string]$Sid) { New-Object System.Security.Principal.SecurityIdentifier $Sid }

function Get-Rule($Who, [string]$Rights, [string]$Inherit = 'None') {
    New-Object System.Security.AccessControl.FileSystemAccessRule $Who, $Rights, $Inherit, 'None', 'Allow'
}

function Test-Link($Item) { [bool]($Item.Attributes -band [IO.FileAttributes]::ReparsePoint) }

# Takes away the link itself, never what it leads to.
function Remove-Link($Item) {
    if ($Item.PSIsContainer) { [IO.Directory]::Delete($Item.FullName) } else { [IO.File]::Delete($Item.FullName) }
}

# The folder's own rules, which everything in it takes: SYSTEM and administrators may do anything,
# users may read and run. Nothing above it counts any more. The owner is the administrators' group in
# a guest, and a test's own account in a test.
function Set-FolderRules([string]$Folder, $Owner) {
    $all = 'ContainerInherit, ObjectInherit'
    $rules = Get-Acl -LiteralPath $Folder
    $rules.SetOwner($Owner)
    $rules.SetAccessRuleProtection($true, $false)
    foreach ($rule in @($rules.GetAccessRules($true, $false, [System.Security.Principal.SecurityIdentifier]))) {
        [void]$rules.RemoveAccessRuleSpecific($rule)
    }
    $rules.AddAccessRule((Get-Rule (Get-Sid 'S-1-5-18') 'FullControl' $all))
    $rules.AddAccessRule((Get-Rule (Get-Sid 'S-1-5-32-544') 'FullControl' $all))
    $rules.AddAccessRule((Get-Rule $Owner 'FullControl' $all))
    $rules.AddAccessRule((Get-Rule (Get-Sid 'S-1-5-32-545') 'ReadAndExecute' $all))
    Set-Acl -LiteralPath $Folder -AclObject $rules
}

# Whether an item inside has only what the folder gives it, and an owner that can't give more.
function Test-Inherits($Rules, $Owner) {
    $ownedBy = $Rules.GetOwner([System.Security.Principal.SecurityIdentifier])
    $own = @($Rules.GetAccessRules($true, $false, [System.Security.Principal.SecurityIdentifier]))
    -not $Rules.AreAccessRulesProtected -and $own.Count -eq 0 -and
        ($ownedBy -eq $Owner -or $ownedBy.Value -eq 'S-1-5-18')
}

# Everything inside, one level at a time and into no link: a link is taken away, as is a second
# name for a file, and anything else gets only what the folder gives it, with the folder's owner.
# With -LinksOnly it only takes links and second names away, which goes first: Windows carries the
# folder's new rules down to what is in it, and so to a file outside through a second name. The
# files it is told to leave keep their own rules, which were never the folder's: the token's, and
# the copy a move writes before it renames it into place; and so does the folder it is told to leave.
function Repair-Inside([string]$Folder, $Owner, [switch]$LinksOnly, [string]$Leave, [string]$LeaveFolder) {
    foreach ($item in @(Get-ChildItem -LiteralPath $Folder -Force)) {
        if (Test-Link $item) {
            Remove-Link $item
            "took away the link $($item.FullName)"
            continue
        }
        if (-not $item.PSIsContainer -and $item.LinkType -eq 'HardLink') {
            [IO.File]::Delete($item.FullName)
            "took away the second name $($item.FullName)"
            continue
        }
        if ($LinksOnly) {
            if ($item.PSIsContainer) { Repair-Inside $item.FullName $Owner -LinksOnly }
            continue
        }
        if ($Leave -and -not $item.PSIsContainer -and $item.FullName.StartsWith($Leave, [StringComparison]::OrdinalIgnoreCase)) { continue }
        if ($LeaveFolder -and $item.PSIsContainer -and $item.FullName -eq $LeaveFolder) { continue }
        try {
            $rules = Get-Acl -LiteralPath $item.FullName
            if (-not (Test-Inherits $rules $Owner)) {
                $rules.SetOwner($Owner)
                foreach ($rule in @($rules.GetAccessRules($true, $false, [System.Security.Principal.SecurityIdentifier]))) {
                    [void]$rules.RemoveAccessRuleSpecific($rule)
                }
                $rules.SetAccessRuleProtection($false, $true)
                Set-Acl -LiteralPath $item.FullName -AclObject $rules
            }
        } catch {
            if ($item.PSIsContainer) {
                "the rules of $($item.FullName) could not be changed: $($_.Exception.Message)"
                continue
            }
            # A file whose rules can't be put right goes: SYSTEM and administrators may delete in here.
            [IO.File]::Delete($item.FullName)
            "took away $($item.FullName), whose rules could not be changed"
            continue
        }
        if ($item.PSIsContainer) { Repair-Inside $item.FullName $Owner }
    }
}

# The token: SYSTEM and administrators alone.
function Set-TokenRules([string]$File, $Owner) {
    if (-not (Test-Path -LiteralPath $File -PathType Leaf)) { return }
    $rules = Get-Acl -LiteralPath $File
    $rules.SetOwner($Owner)
    $rules.SetAccessRuleProtection($true, $false)
    foreach ($rule in @($rules.GetAccessRules($true, $false, [System.Security.Principal.SecurityIdentifier]))) {
        [void]$rules.RemoveAccessRuleSpecific($rule)
    }
    $rules.AddAccessRule((Get-Rule (Get-Sid 'S-1-5-18') 'FullControl'))
    $rules.AddAccessRule((Get-Rule (Get-Sid 'S-1-5-32-544') 'FullControl'))
    $rules.AddAccessRule((Get-Rule $Owner 'FullControl'))
    Set-Acl -LiteralPath $File -AclObject $rules
}

# The keys of the viewer's helpers' starts, which the agent asks them with: a folder for SYSTEM and
# administrators alone, whose files have only what it gives them.
function Set-KeysRules([string]$Folder, $Owner) {
    if (-not (Test-Path -LiteralPath $Folder -PathType Container)) { return }
    $all = 'ContainerInherit, ObjectInherit'
    $rules = Get-Acl -LiteralPath $Folder
    $rules.SetOwner($Owner)
    $rules.SetAccessRuleProtection($true, $false)
    foreach ($rule in @($rules.GetAccessRules($true, $false, [System.Security.Principal.SecurityIdentifier]))) {
        [void]$rules.RemoveAccessRuleSpecific($rule)
    }
    $rules.AddAccessRule((Get-Rule (Get-Sid 'S-1-5-18') 'FullControl' $all))
    $rules.AddAccessRule((Get-Rule (Get-Sid 'S-1-5-32-544') 'FullControl' $all))
    $rules.AddAccessRule((Get-Rule $Owner 'FullControl' $all))
    Set-Acl -LiteralPath $Folder -AclObject $rules
    Repair-Inside $Folder $Owner
}

# The guest's folder as SYSTEM keeps it.
function Set-GuestFolder([string]$Folder, [string]$Owner = 'S-1-5-32-544') {
    $ownerSid = Get-Sid $Owner
    $found = Get-Item -LiteralPath $Folder -Force -ErrorAction SilentlyContinue
    if ($found -and (Test-Link $found)) {
        Remove-Link $found
        "took away the link $Folder"
    }
    New-Item -ItemType Directory -Force -Path $Folder | Out-Null
    Repair-Inside $Folder $ownerSid -LinksOnly
    Set-FolderRules $Folder $ownerSid
    $token = Join-Path $Folder 'token.txt'
    $keys = Join-Path $Folder 'keys'
    Repair-Inside $Folder $ownerSid -Leave $token -LeaveFolder $keys
    Set-TokenRules $token $ownerSid
    Set-KeysRules $keys $ownerSid
}

# Windows' copy of the answer file it was set up with, which has the account's password in it. It is
# only needed until setup has finished.
function Remove-AnswerFile([string]$File, [string]$SetupKey) {
    $setup = Get-ItemProperty -LiteralPath $SetupKey -ErrorAction SilentlyContinue
    if (-not $setup -or $setup.SystemSetupInProgress -ne 0 -or $setup.OOBEInProgress -ne 0) { return }
    if (Test-Path -LiteralPath $File -PathType Leaf) {
        Remove-Item -LiteralPath $File -Force
        "took away $File"
    }
}

$program = Join-Path $env:ProgramFiles 'Guesthouse'
$data = Join-Path $env:ProgramData 'Guesthouse'
# Until a start has moved what was in it. Not made again here once it's gone.
$old = 'C:\gpupv'
$before = @($old | Where-Object { -not $alsoStartsPc -and (Test-Path -LiteralPath $_) })
foreach ($folder in @($program, $data) + $before) {
    try { Set-GuestFolder $folder; "${folder}: SYSTEM and administrators only" } catch { "${folder}: $($_.Exception.Message)" }
}
try { New-Item -ItemType Directory -Force -Path (Join-Path $data 'cap') | Out-Null } catch { "cap: $($_.Exception.Message)" }
if (-not $alsoStartsPc) {
    try { Remove-AnswerFile 'C:\Windows\Panther\unattend.xml' 'HKLM:\SYSTEM\Setup' } catch { "answer file: $($_.Exception.Message)" }
    try { "sign-in password: $(Move-LeftPassword 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon')" } catch { "sign-in password: $($_.Exception.Message)" }
}
