# Sent by the host through the agent, with $payloads set above it: Base64 of a JSON object with a Step,
# the Payloads the machine's plugins have in Windows, and in an apply step the ids whose files were Sent.
# Each payload has its plugin's Id and Name, its Digest, its Files, each a Path in the payload with
# forward slashes and its Sha256, a Service and the Account it runs as, a Session program, installers
# to RunOnce, each a Program and its Args, and the Key of the machine's start. The host makes all of it
# from the plugins' manifests, and nothing of a plugin's is put into this script as text.
#
# A plugin's payload is in a folder named for its id in Program Files\Guesthouse Plugins, and what
# Guesthouse keeps of it in one of the same name in ProgramData\Guesthouse Plugins: installed.txt, the
# digest of the payload installed, key.txt, the files on their way in, and a state folder its programs
# may keep files of their own in. Only SYSTEM and administrators may change either, and only they may
# read the second, but for the account a plugin's service runs as, which may read it and change its
# state. Neither is one of Guesthouse's own folders, so Guesthouse's own updates and hand-overs never
# touch a plugin. Its service, and its session program's value in the Run key, are GuesthousePlugin_
# and its id.
#
# The ready step, before the files are sent, makes an empty folder for the files of each payload whose
# digest isn't the one installed, and says `send ID` for it, then `ready`.
#
# The apply step first takes out each plugin installed here that has no payload in the list any more:
# its service, its programs, its Run value and both its folders, and says `removed ID`. It installs
# each payload whose files were sent once every file's SHA-256 is the one given: its service stopped
# and its programs ended, its folder made anew from the files, each installer run once, in order, and
# waited for, its service made and started, its session program started at each sign-in and now for
# whoever is at the console, and its digest kept last, and says `installed ID`. An installer whose exit
# code asks for Windows to restart says `restart ID PROGRAM`: the restart is left to the user. A payload
# whose digest is the one installed says `kept ID`, and one whose files didn't come keeps what it has
# and says `behind ID`. Each of those gets the start's key. A service that won't start stays installed,
# for Windows to try again by its restart actions, and says `STOPPED ID: why`. What goes wrong with one
# plugin says `FAILED ID: why`, with its digest left unkept so the next start tries again, and the
# others go on.
# The step ends with `applied`.
#
# The agent runs this in the scope of its own loop, so it runs in a scope of its own.
& {
    $ErrorActionPreference = 'Stop'
    $programRoot = Join-Path $env:ProgramFiles 'Guesthouse Plugins'
    $dataRoot = Join-Path $env:ProgramData 'Guesthouse Plugins'
    $namePrefix = 'GuesthousePlugin_'
    $runKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Run'
    # The longest an installer may take, which the host's wait allows for each.
    $installerSeconds = 300
    # SYSTEM, the same in every language, and each account a plugin's service may run as, by the
    # manifest's word: its name for Windows and its SID.
    $system = 'S-1-5-18'
    $accounts = @{
        'system' = @('LocalSystem', $system)
        'local-service' = @('NT AUTHORITY\LocalService', 'S-1-5-19')
        'network-service' = @('NT AUTHORITY\NetworkService', 'S-1-5-20')
    }
    $idShape = '^[a-z][a-z0-9-]*[a-z0-9]$'
    $pathShape = '^[A-Za-z0-9._-]+(/[A-Za-z0-9._-]+)*$'

    # Why something failed, on one line, as each answer is a line.
    function Get-Why($Failure) { "$($Failure.Exception.Message)" -replace '\s+', ' ' }

    # A path of the payload, as this system writes it.
    function Get-Inside([string]$Path) { $Path.Replace('/', [IO.Path]::DirectorySeparatorChar) }

    # Takes away a file, or a folder with everything in it, or a link itself, never what it leads to.
    function Remove-Tree([string]$Path) {
        $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
        if (-not $item) { return }
        if (-not $item.PSIsContainer) { [IO.File]::Delete($Path) }
        elseif ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { [IO.Directory]::Delete($Path) }
        else { [IO.Directory]::Delete($Path, $true) }
    }

    # Whether the folder is one this script made, by its rules: its owner, as they write it, is SYSTEM
    # (SY) or the administrators (BA), nothing comes from the folder above, and each of its own rules is
    # one of those in $Rules. Any user may make a folder in ProgramData, and its maker owns it and may
    # give themselves what they like in it.
    function Test-Root([string]$Root, [string]$Rules) {
        $item = Get-Item -LiteralPath $Root -Force -ErrorAction SilentlyContinue
        if (-not $item -or -not $item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { return $false }
        $sddl = "$((Get-Acl -LiteralPath $Root).Sddl)"
        if ($sddl -cnotmatch '^O:(SY|BA)G:(S-1-[0-9-]+|[A-Z]{2})D:(?<flags>[A-Z]*)(?<rules>(\([^)]*\))*)(S:.*)?$') { return $false }
        # Matching with -match again would replace the rule captures in $Matches.
        if (-not $Matches.flags.Contains('P')) { return $false }
        $allowed = @([regex]::Matches($Rules, '\([^)]*\)') | ForEach-Object { $_.Value })
        foreach ($rule in @([regex]::Matches($Matches.rules, '\([^)]*\)') | ForEach-Object { $_.Value })) {
            if ($allowed -cnotcontains $rule) { return $false }
        }
        $true
    }

    # One of the two folders, as only SYSTEM and administrators may change it, with nothing from the
    # folder above. A link, or one someone else made or changed, goes before it is made anew. It is made
    # with its rules, never given them afterwards, as whoever made it first in the moment between would
    # keep it, and what they opened of it. So it is looked at again once made, and one that isn't this
    # script's, or that came back with something in it, stops every plugin's payload till the next try.
    function Set-Root([string]$Root, [string]$Rules) {
        $there = Test-Path -LiteralPath $Root
        if ($there -and -not (Test-Root $Root $Rules)) {
            Remove-Tree $Root
            $there = $false
        }
        $made = [Security.AccessControl.DirectorySecurity]::new()
        $made.SetSecurityDescriptorSddlForm($Rules)
        if ([IO.Directory].GetMethod('CreateDirectory', [type[]]@([string], [Security.AccessControl.DirectorySecurity]))) {
            [void][IO.Directory]::CreateDirectory($Root, $made)
        } else {
            # The .NET of pwsh, which a test may run this under, has it elsewhere.
            [void][IO.FileSystemAclExtensions]::CreateDirectory($made, $Root)
        }
        if (-not (Test-Root $Root $Rules)) { throw "$Root was made by someone else in the moment it was made" }
        if (-not $there -and @(Get-ChildItem -LiteralPath $Root -Force).Count) {
            throw "something was put in $Root in the moment it was made"
        }
    }

    function Get-Installed([string]$Id) {
        $file = Join-Path (Join-Path $dataRoot $Id) 'installed.txt'
        if (Test-Path -LiteralPath $file -PathType Leaf) { "$(Get-Content -Raw -LiteralPath $file)".Trim() } else { '' }
    }

    # The plugins that have something here, by their folders.
    function Get-InstalledIds {
        $ids = @{}
        foreach ($root in $programRoot, $dataRoot) {
            foreach ($folder in @(Get-ChildItem -LiteralPath $root -Directory -Force -ErrorAction SilentlyContinue)) {
                if ($folder.Name -cmatch $idShape) { $ids[$folder.Name] = $true }
            }
        }
        @($ids.Keys | Sort-Object)
    }

    # Ends every program that runs from the plugin's folder, and waits a moment for each to go.
    function Stop-Programs([string]$Folder) {
        $inside = $Folder.TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar
        $running = @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue |
                Where-Object { "$($_.ExecutablePath)".StartsWith($inside, [StringComparison]::OrdinalIgnoreCase) })
        foreach ($process in $running) { Stop-Process -Id $process.ProcessId -Force -ErrorAction SilentlyContinue }
        for ($i = 0; $i -lt 20 -and @($running | Where-Object { Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue }).Count; $i++) {
            Start-Sleep -Milliseconds 250
        }
    }

    # Asks the plugin's service to stop, waits a moment for it, and has Windows take it away, which it
    # does once nothing holds it. A program of it that doesn't stop is ended with the plugin's others.
    function Remove-PluginService([string]$Name) {
        if (-not (Get-Service -Name $Name -ErrorAction SilentlyContinue)) { return }
        & sc.exe stop $Name | Out-Null
        for ($i = 0; $i -lt 40 -and "$((Get-Service -Name $Name -ErrorAction SilentlyContinue).Status)" -notin '', 'Stopped'; $i++) {
            Start-Sleep -Milliseconds 250
        }
        & sc.exe delete $Name | Out-Null
    }

    function Remove-Plugin([string]$Id) {
        $name = $namePrefix + $Id
        $folder = Join-Path $programRoot $Id
        Remove-PluginService $name
        if ($null -ne (Get-ItemProperty -LiteralPath $runKey -Name $name -ErrorAction SilentlyContinue)) {
            Remove-ItemProperty -LiteralPath $runKey -Name $name -Force
        }
        Stop-Programs $folder
        Remove-Tree $folder
        # Last, so a plugin whose files couldn't all go is still found, and taken out at the next start.
        Remove-Tree (Join-Path $dataRoot $Id)
        "removed $Id"
    }

    # An argument as a program's command line takes it, in quotes where it needs them.
    function ConvertTo-Argument([string]$Text) {
        if ($Text -and $Text -notmatch '[\s"]') { return $Text }
        '"' + (($Text -replace '(\\*)"', '$1$1\"') -replace '(\\+)$', '$1$1') + '"'
    }

    function Invoke-Installers($Payload, [string]$Folder) {
        foreach ($once in @($Payload.RunOnce | Where-Object { $_ })) {
            $line = (@($once.Args | Where-Object { $null -ne $_ }) | ForEach-Object { ConvertTo-Argument $_ }) -join ' '
            $start = @{ FilePath = (Join-Path $Folder (Get-Inside $once.Program)); PassThru = $true; WindowStyle = 'Hidden' }
            if ($line) { $start.ArgumentList = $line }
            $process = Start-Process @start
            try {
                # Keep the handle while it runs so Windows PowerShell can read its exit code.
                $null = $process.Handle
                if (-not $process.WaitForExit($installerSeconds * 1000)) {
                    try { $process.Kill() }
                    catch [InvalidOperationException] { if (-not $process.HasExited) { throw } }
                    $process.WaitForExit()
                    throw "$($once.Program) did not end within $installerSeconds seconds"
                }
                $code = $process.ExitCode
            } finally {
                $process.Dispose()
            }
            if ($code -in 3010, 1641) { "restart $($Payload.Id) $($once.Program)" }
            elseif ($code -ne 0) { throw "$($once.Program) ended with $code" }
        }
    }

    # A service can write to state. Check each directory before enumerating it and
    # each child before descending. Never recurse through a junction.
    function Assert-PlainTree([string]$Root) {
        $pending = [Collections.Generic.Stack[IO.DirectoryInfo]]::new()
        $pending.Push([IO.DirectoryInfo]::new($Root))
        while ($pending.Count) {
            $dir = $pending.Pop()
            $dir.Refresh()
            if ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'unexpected reparse point in plugin data' }
            foreach ($child in $dir.EnumerateFileSystemInfos()) {
                if ($child.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'unexpected reparse point in plugin data' }
                if ($child -is [IO.DirectoryInfo]) { $pending.Push($child) }
            }
        }
    }

    # The plugin's state folder, and for a service that doesn't run as SYSTEM, its account's rights in
    # the plugin's folder here: it may read the key, and change its state. What an earlier version's
    # account was given, and owns in the state folder, goes first, as the folder outlives a reinstall
    # and the account may be another now, or none.
    function Set-PluginRules($Payload, [string]$Own) {
        Assert-PlainTree $Own
        $state = Join-Path $Own 'state'
        [void][IO.Directory]::CreateDirectory($state)
        & icacls.exe $Own /setowner "*$system" /T /C /L | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "the owner of its folder was not set ($LASTEXITCODE)" }
        & icacls.exe $Own /reset /T /C /L | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "the rules of its folder were not reset ($LASTEXITCODE)" }
        $sid = $accounts["$($Payload.Account)"][1]
        if (-not $Payload.Service -or $sid -eq $system) { return }
        & icacls.exe $Own /grant:r "*${sid}:(OI)(CI)RX" /L | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "the rules of its folder were not set ($LASTEXITCODE)" }
        & icacls.exe $state /grant:r "*${sid}:(OI)(CI)M" /L | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "the rules of its state folder were not set ($LASTEXITCODE)" }
    }

    # Made anew, as an account change or a new program has to be made, once Windows has let go of the
    # one before.
    function Install-PluginService($Payload, [string]$Folder, [string]$Name) {
        for ($i = 0; $i -lt 40 -and (Get-Service -Name $Name -ErrorAction SilentlyContinue); $i++) { Start-Sleep -Milliseconds 250 }
        if (Get-Service -Name $Name -ErrorAction SilentlyContinue) { throw 'Windows has not let go of its service from before yet' }
        $account = $accounts["$($Payload.Account)"][0]
        $program = Join-Path $Folder (Get-Inside $Payload.Service)
        New-Service -Name $Name -BinaryPathName ('"{0}"' -f $program) -DisplayName "$($Payload.Name) (Guesthouse plugin)" `
            -Description 'A plugin of the Guesthouse app, which Guesthouse installed and keeps up to date.' -StartupType Automatic | Out-Null
        if ($account -ne 'LocalSystem') {
            $made = Get-CimInstance Win32_Service -Filter "Name = '$Name'"
            $changed = Invoke-CimMethod -InputObject $made -MethodName Change -Arguments @{ StartName = $account; StartPassword = '' }
            if ($changed.ReturnValue -ne 0) { throw "its service could not be set to run as $account ($($changed.ReturnValue))" }
        }
        & sc.exe failure $Name reset= 86400 actions= restart/5000/restart/10000/restart/30000 | Out-Null
        # A service that won't start is the plugin's to put right: it stays installed, and Windows tries
        # it again by its restart actions and at the next boot.
        try { Start-Service -Name $Name } catch { "STOPPED $($Payload.Id): $(Get-Why $_)" }
    }

    # Started at each sign-in from the Run key, and now in the session at the console, by Guesthouse's
    # helper there, where someone is signed in.
    function Set-SessionProgram($Payload, [string]$Folder, [string]$Name) {
        if (-not $Payload.Session) {
            if ($null -ne (Get-ItemProperty -LiteralPath $runKey -Name $Name -ErrorAction SilentlyContinue)) {
                Remove-ItemProperty -LiteralPath $runKey -Name $Name -Force
            }
            return
        }
        $program = Join-Path $Folder (Get-Inside $Payload.Session)
        New-ItemProperty -Path $runKey -Name $Name -Value ('"{0}"' -f $program) -PropertyType String -Force | Out-Null
        $session = Join-Path (Join-Path $env:ProgramFiles 'Guesthouse') 'session.ps1'
        if (Test-Path -LiteralPath $session) {
            . $session
            [void](Invoke-SessionCommand ("Start-Process -FilePath '{0}'" -f $program.Replace("'", "''")) 10)
        }
    }

    function Install-Payload($Payload) {
        $id = $Payload.Id
        $folder = Join-Path $programRoot $id
        $own = Join-Path $dataRoot $id
        $incoming = Join-Path $own 'incoming'
        $files = @($Payload.Files | Where-Object { $_ })
        foreach ($file in $files) {
            $path = Join-Path $incoming (Get-Inside $file.Path)
            if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "$($file.Path) did not arrive" }
            if ((Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash -ne $file.Sha256) {
                throw "$($file.Path) is not the file its manifest gives the SHA-256 of"
            }
        }
        $name = $namePrefix + $id
        Remove-Item -LiteralPath (Join-Path $own 'installed.txt') -Force -ErrorAction SilentlyContinue
        Remove-PluginService $name
        Stop-Programs $folder
        Remove-Tree $folder
        foreach ($file in $files) {
            $to = Join-Path $folder (Get-Inside $file.Path)
            [void][IO.Directory]::CreateDirectory((Split-Path -Parent $to))
            Copy-Item -LiteralPath (Join-Path $incoming (Get-Inside $file.Path)) -Destination $to -Force
        }
        Remove-Tree $incoming
        Set-PluginRules $Payload $own
        Invoke-Installers $Payload $folder
        if ($Payload.Service) { Install-PluginService $Payload $folder $name }
        Set-SessionProgram $Payload $folder $name
        Set-Content -LiteralPath (Join-Path $own 'installed.txt') -Value $Payload.Digest -Encoding ascii
        "installed $id"
    }

    function Set-Key($Payload) {
        $file = Join-Path (Join-Path $dataRoot $Payload.Id) 'key.txt'
        if ($Payload.Key) { [IO.File]::WriteAllText($file, $Payload.Key) }
        else { Remove-Item -LiteralPath $file -Force -ErrorAction SilentlyContinue }
    }

    try {
        $asked = ConvertFrom-Json ([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($payloads)))
        $wanted = @($asked.Payloads | Where-Object { $_ })
        foreach ($payload in $wanted) {
            if ("$($payload.Id)" -cnotmatch $idShape) { throw "$($payload.Id) is not a plugin's id" }
            if (-not $accounts.ContainsKey("$($payload.Account)")) { throw "$($payload.Account) is not an account" }
            $paths = @($payload.Files | Where-Object { $_ } | ForEach-Object { "$($_.Path)" }) + @($payload.Service, $payload.Session | Where-Object { $_ }) +
                @($payload.RunOnce | Where-Object { $_ } | ForEach-Object { "$($_.Program)" })
            foreach ($path in $paths) {
                if ($path -notmatch $pathShape -or $path -match '(^|/)\.\.?(/|$)') { throw "$path is not a path in a payload" }
            }
        }
        $roots = @(
            @{ Path = $programRoot; Rules = 'D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)' }
            @{ Path = $dataRoot; Rules = 'D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)' }
        )
        foreach ($root in $roots) {
            if ($wanted.Count) {
                Set-Root $root.Path $root.Rules
            } else {
                # During final removal do not create or repair either root. Check both
                # before looking for any plugin, and tolerate only absent roots.
                try { $null = Get-Item -LiteralPath $root.Path -Force -ErrorAction Stop }
                catch [System.Management.Automation.ItemNotFoundException] { continue }
                if (-not (Test-Root $root.Path $root.Rules)) { throw 'untrusted plugin root during removal' }
            }
        }
    } catch {
        "FAILED plugin payloads: $(Get-Why $_)"
        return
    }

    if ($asked.Step -eq 'ready') {
        foreach ($payload in $wanted) {
            if ((Get-Installed $payload.Id) -eq $payload.Digest) { continue }
            try {
                $incoming = Join-Path (Join-Path $dataRoot $payload.Id) 'incoming'
                Remove-Tree $incoming
                [void][IO.Directory]::CreateDirectory($incoming)
                foreach ($file in @($payload.Files | Where-Object { $_ })) {
                    [void][IO.Directory]::CreateDirectory((Split-Path -Parent (Join-Path $incoming (Get-Inside $file.Path))))
                }
                "send $($payload.Id)"
            } catch {
                "FAILED $($payload.Id): $(Get-Why $_)"
            }
        }
        'ready'
        return
    }

    $sent = @($asked.Sent | Where-Object { $_ })
    $ids = @{}
    foreach ($payload in $wanted) { $ids[$payload.Id] = $true }
    # A live removal can clear the last pending guest operation. Retire obsolete rules now,
    # including any left by an interrupted install with no files. Never grant a new port here.
    try {
        # Windows PowerShell 5.1 can report an unmatched DisplayName as ObjectNotFound.
        # Match locally so an empty result succeeds and real query errors still reach catch.
        foreach ($rule in @(Get-NetFirewallRule -ErrorAction Stop)) {
            if ($rule.DisplayName -cmatch '^guesthouse-plugin\.([a-z][a-z0-9-]+)\.[a-z][a-z0-9-]*$' -and
                -not $ids.ContainsKey($Matches[1])) {
                Remove-NetFirewallRule -InputObject $rule -ErrorAction Stop
            }
        }
    } catch {
        # Keep the host's removal pending for the next start, but still stop the programs.
        "FAILED plugin payloads: firewall cleanup failed: $(Get-Why $_)"
    }
    foreach ($id in @(Get-InstalledIds)) {
        if ($ids.ContainsKey($id)) { continue }
        try { Remove-Plugin $id } catch { "FAILED ${id}: $(Get-Why $_)" }
    }
    foreach ($payload in $wanted) {
        $id = $payload.Id
        try {
            if ($sent -ccontains $id) { Install-Payload $payload }
            elseif ((Get-Installed $id) -eq $payload.Digest) { "kept $id" }
            elseif (Test-Path -LiteralPath (Join-Path $dataRoot $id)) { "behind $id" }
            else { continue }
            Set-Key $payload
        } catch {
            "FAILED ${id}: $(Get-Why $_)"
        }
    }
    # A guest left with no plugins has no folder of theirs either.
    foreach ($root in $programRoot, $dataRoot) {
        if ((Test-Path -LiteralPath $root) -and -not @(Get-ChildItem -LiteralPath $root -Force).Count) {
            try { Remove-Tree $root } catch { "FAILED plugin payloads: $(Get-Why $_)" }
        }
    }
    'applied'
}
