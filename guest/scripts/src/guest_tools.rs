//! guest/windows/guest-tools.ps1, which setup runs and every start sends, with Windows' services,
//! tasks and registry stood in, and Program Files, ProgramData and the folder of a guest from before
//! them in a scratch folder.

use crate::{Said, Scratch, guest_script, quote, run, shell};
use std::fs;
use std::path::PathBuf;

mod setup_tools;

/// What the guest has before a run: its tasks and its service.
#[derive(Default)]
struct Guest {
    /// The gpupv-agent task an older guest has, which runs the agent in its old folder.
    old_task: bool,
    /// Whether that task runs its agent behind the guard of a hand-over that was cut short.
    task_guarded: bool,
    /// Its other tasks, by name, and what they run.
    other_tasks: Vec<(String, String)>,
    /// Whether icacls fails.
    icacls_fails: bool,
    /// Whether the service is there, made by setup or a start before; a run that makes it keeps it.
    service: bool,
    /// The service a hand-over tries a new program under, which one cut short leaves.
    trial_left: bool,
    hand_over_running: bool,
    /// Its PowerShell processes, by number, with their parent's number and their command line.
    processes: Vec<(u32, u32, String)>,
    /// The numbers of the sessions' helpers that run.
    session_helpers: Vec<u32>,
    /// The version the tools' entry in Apps & features says they have, if there is one.
    entry_version: Option<&'static str>,
    /// The app's version the start sends, 9.9.9 if not this.
    host_version: Option<&'static str>,
}

struct Tools {
    scratch: Scratch,
}

impl Tools {
    fn new() -> Self {
        Self { scratch: Scratch::new() }
    }

    fn program(&self) -> PathBuf {
        self.scratch.path("Program Files").join("Guesthouse")
    }

    fn data(&self) -> PathBuf {
        self.scratch.path("pd").join("Guesthouse")
    }

    /// The service's copies of the program, named for its bytes.
    fn programs(&self) -> Vec<String> {
        let mut found: Vec<_> = fs::read_dir(self.program())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("guesthouse-agent"))
            .collect();
        found.sort();
        found
    }

    /// Has the service run this program, as a hand-over does.
    fn hand_over_to(&self, program: &str) {
        let line = format!("\"{}\" \"{}\"", self.program().join(program).display(), self.data().display());
        fs::write(self.scratch.path("service.txt"), line).unwrap();
    }

    /// C:\gpupv.
    fn old(&self) -> PathBuf {
        self.scratch.path("gpupv")
    }

    /// Puts a file in C:\gpupv, as a guest from before has it.
    fn put_old(&self, name: &str, text: &str) {
        let path = self.old().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Runs the script as a start sends it, with these files, and says what it said and did.
    fn run(&self, guest: &Guest, files: &[(&str, &str)]) -> Said {
        self.run_refreshing(guest, files, &[])
    }

    /// The same, with scripts to write where the guest has them.
    fn run_refreshing(&self, guest: &Guest, files: &[(&str, &str)], refresh: &[(&str, &str)]) -> Said {
        let Some(shell) = shell() else { panic!("no shell") };
        let text = fs::read_to_string(guest_script("guest-tools.ps1")).unwrap();
        let text = text.replace("'C:\\gpupv'", &quote(&self.old())).replace(
            "'HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\GuesthouseGuestTools'",
            &quote(&self.scratch.path("key")),
        );
        assert!(text.contains("$runKey = 'HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Run'"));
        let script = self.scratch.path("guest-tools.ps1");
        fs::write(&script, text).unwrap();
        let agent = self.old().join("agent.ps1");
        let agent = agent.display();
        let task_arguments = if guest.task_guarded {
            format!(
                "-NoProfile -ExecutionPolicy Bypass -Command \"if ((Get-Service GuesthouseAgent -ea 0).StartType -eq 'Automatic') {{ exit }}; & '{agent}'\""
            )
        } else {
            format!("-NoProfile -ExecutionPolicy Bypass -File {agent}")
        };
        let bytes = |list: &[(&str, &str)]| -> String {
            list.iter()
                .map(|(name, text)| format!("'{name}' = [Text.Encoding]::UTF8.GetBytes('{text}'); "))
                .collect()
        };
        let processes: String = guest
            .processes
            .iter()
            .map(|(id, parent, line)| {
                format!(
                    "[pscustomobject]@{{ ProcessId = {id}; ParentProcessId = {parent}; CommandLine = '{}' }}, ",
                    line.replace('\'', "''")
                )
            })
            .collect();
        let session_helpers = guest.session_helpers.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
        let others: String = guest
            .other_tasks
            .iter()
            .map(|(name, runs)| {
                format!(
                    "$global:tasks['{name}'] = [pscustomobject]@{{ TaskName = '{name}'; TaskPath = '\\'; State = 'Ready'; Actions = @([pscustomobject]@{{ Arguments = '{}' }}) }}\n",
                    runs.replace('\'', "''")
                )
            })
            .collect();
        run(
            shell,
            &format!(
                "$env:ProgramFiles = {pf}
                $env:ProgramData = {pd}
                $global:did = [System.Collections.ArrayList]::new()
                function Note([string]$Text) {{ [void]$global:did.Add($Text) }}
                $global:tasks = @{{}}
                if (${old_task}) {{
                    $global:tasks['gpupv-agent'] = [pscustomobject]@{{ TaskName = 'gpupv-agent'; TaskPath = '\\'; State = 'Ready'; Actions = @([pscustomobject]@{{ Arguments = '{task_arguments}' }}) }}
                }}
                if (${hand_over_running}) {{ $global:tasks['guesthouse-handover'] = [pscustomobject]@{{ TaskName = 'guesthouse-handover'; TaskPath = '\\'; State = 'Running' }} }}
                {others}                function Get-ScheduledTask {{ [CmdletBinding()] param([string]$TaskName) if ($TaskName) {{ $global:tasks[$TaskName] }} else {{ $global:tasks.Values }} }}
                function Set-ScheduledTask {{ [CmdletBinding()] param($TaskName, $TaskPath, $Action) Note \"task $TaskName runs $($Action.Arguments -join ' | ')\" }}
                function icacls.exe {{ Note \"icacls $(Split-Path -Leaf $args[0]) $($args[1..9] -join ' ')\"; $global:LASTEXITCODE = $(if (${icacls_fails}) {{ 5 }} else {{ 0 }}) }}
                function Unregister-ScheduledTask {{ [CmdletBinding()] param([string]$TaskName, [switch]$Confirm) Note \"unregister $TaskName\" }}
                function New-ScheduledTaskAction {{ [CmdletBinding()] param($Execute, $Argument) [pscustomobject]@{{ Execute = $Execute; Arguments = $Argument }} }}
                function New-ScheduledTaskSettingsSet {{ 'settings' }}
                function Register-ScheduledTask {{ [CmdletBinding()] param($TaskName, $Action, $User, $RunLevel, $Settings, [switch]$Force) Note \"register $TaskName $($Action.Execute) $($Action.Arguments)\" }}
                function Start-ScheduledTask {{ [CmdletBinding()] param($TaskName) Note \"start $TaskName\" }}
                $global:serviceFile = {service_file}
                function Get-Service {{
                    [CmdletBinding()] param($Name)
                    $there = if ($Name -eq 'GuesthouseAgentTrial') {{ ${trial_left} }} else {{ ${service} -or (Test-Path -LiteralPath $global:serviceFile) }}
                    if ($there) {{ [pscustomobject]@{{ Name = $Name; Status = 'Running' }} }}
                }}
                function Stop-Service {{ [CmdletBinding()] param($Name, [switch]$Force) Note \"stop service $Name\" }}
                $global:processes = @({processes}$null) | Where-Object {{ $_ }}
                $global:ended = [System.Collections.ArrayList]::new()
                function Get-Process {{
                    [CmdletBinding()] param($Name, $Id)
                    if ($Name) {{ @({session_helpers}) | ForEach-Object {{ [pscustomobject]@{{ Id = $_; Path = 'helper' }} }} }}
                    elseif ($Id -notin $global:ended) {{ $global:processes | Where-Object ProcessId -eq $Id }}
                }}
                function Stop-Process {{ [CmdletBinding()] param($Id, [switch]$Force) [void]$global:ended.Add($Id); Note \"end process $Id\" }}
                function Stop-ScheduledTask {{ [CmdletBinding()] param($TaskName) Note \"stop task $TaskName\" }}
                function Get-CimInstance {{
                    [CmdletBinding()] param($ClassName, $Filter)
                    if ($ClassName -eq 'Win32_Process') {{ return $global:processes | Where-Object {{ $_.ProcessId -notin $global:ended }} }}
                    $path = if (Test-Path -LiteralPath $global:serviceFile) {{ Get-Content -Raw -LiteralPath $global:serviceFile }} else {{ '\"C:\\elsewhere\\guesthouse-agent.exe\" \"data\"' }}
                    [pscustomobject]@{{ PathName = $path }}
                }}
                function New-Service {{
                    [CmdletBinding()] param($Name, $BinaryPathName, $DisplayName, $Description, $StartupType)
                    Set-Content -LiteralPath $global:serviceFile -Value $BinaryPathName -NoNewline
                    Note \"new service $Name $StartupType $BinaryPathName\"
                }}
                function sc.exe {{ Note \"sc $args\" }}
                function Get-Acl {{
                    [CmdletBinding()] param($LiteralPath)
                    $rules = [pscustomobject]@{{ Of = $LiteralPath }}
                    $rules | Add-Member -MemberType ScriptMethod -Name GetSecurityDescriptorSddlForm -Value {{ \"rules of $(Split-Path -Leaf $this.Of)\" }}
                    $rules | Add-Member -MemberType ScriptMethod -Name SetSecurityDescriptorSddlForm -Value {{ param($Sddl, $Sections) $this.Of = \"$($this.Of) given $Sddl\" }}
                    $rules
                }}
                function Set-Acl {{ [CmdletBinding()] param($LiteralPath, $AclObject) Note \"set $(Split-Path -Leaf $AclObject.Of)\" }}
                $global:runFile = {run_file}
                function New-ItemProperty {{
                    [CmdletBinding()] param($Path, $Name, $Value, $PropertyType, [switch]$Force)
                    if ($Name -eq 'GuesthouseSession') {{ Set-Content -LiteralPath $global:runFile -Value $Value -NoNewline }}
                    Note \"entry $Name=$Value\"
                }}
                function Get-ItemProperty {{
                    [CmdletBinding()] param($LiteralPath, $Name)
                    if ($Name -eq 'GuesthouseSession' -and (Test-Path -LiteralPath $global:runFile)) {{ [pscustomobject]@{{ GuesthouseSession = Get-Content -Raw -LiteralPath $global:runFile }} }}
                    if (-not $Name -and '{entry_version}') {{ [pscustomobject]@{{ DisplayVersion = '{entry_version}' }} }}
                }}
                # A program is signed here where its bytes say so.
                function Get-AuthenticodeSignature {{
                    [CmdletBinding()] param($FilePath)
                    [pscustomobject]@{{ Status = $(if ((Get-Content -Raw -LiteralPath $FilePath) -like 'signed*') {{ 'Valid' }} else {{ 'NotSigned' }}) }}
                }}
                $files = @{{ {files}}}
                $refresh = @{{ {refresh}}}
                $version = '{host_version}'
                . {script}
                $global:did | ForEach-Object {{ \"did: $_\" }}",
                pf = quote(&self.scratch.path("Program Files")),
                pd = quote(&self.scratch.path("pd")),
                icacls_fails = guest.icacls_fails,
                files = bytes(files),
                refresh = bytes(refresh),
                old_task = guest.old_task,
                task_arguments = task_arguments.replace('\'', "''"),
                hand_over_running = guest.hand_over_running,
                service = guest.service,
                service_file = quote(&self.scratch.path("service.txt")),
                run_file = quote(&self.scratch.path("run.txt")),
                trial_left = guest.trial_left,
                processes = processes,
                session_helpers = session_helpers,
                script = quote(&script),
                entry_version = guest.entry_version.unwrap_or_default(),
                host_version = guest.host_version.unwrap_or("9.9.9"),
            ),
        )
    }
}

fn did(said: &Said) -> Vec<&str> {
    said.lines().into_iter().filter_map(|line| line.strip_prefix("did: ")).collect()
}

/// What a start sends, the first time, with stand-in bytes for the program. The agent's client of the
/// service only notes what it is asked.
const FIRST: [(&str, &str); 7] = [
    ("guesthouse-guest.exe", "program 1"),
    ("agent.ps1", "agent 1"),
    ("helper-link.ps1", "link 1"),
    ("session.ps1", "function Send-SessionRequest { Note \"asked $args\" }"),
    ("console.ps1", "at the console"),
    ("handover.ps1", "hand over"),
    ("uninstall.ps1", "take it out"),
];

/// The copies of the program for one part, named for its bytes, that a run left in Program Files.
fn made(tools: &Tools, name: &str) -> Vec<String> {
    let mut found: Vec<_> = fs::read_dir(tools.program())
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|file| file.starts_with(&format!("{name}-")))
        .collect();
    found.sort();
    found
}

/// The first line the script says, which comes before what the stand-ins noted.
fn answer(said: &Said) -> &str {
    said.lines().into_iter().find(|line| !line.starts_with("did: ")).unwrap_or("")
}

/// A guest from before the service: the files go in, the service is made to start by hand, the task's
/// own agent is brought up to date as the one that serves until the hand-over, and the hand-over is
/// started in a task of its own. The session's helper is made, and waits for the service to run the
/// new program.
#[test]
fn an_older_guest_gets_the_service_and_a_hand_over() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    tools.put_old("agent.ps1", "an older agent");
    let said = tools.run(&Guest { old_task: true, ..Guest::default() }, &FIRST);
    let moved = format!("handing over; moved 1 from {} (agent ", tools.old().display());
    assert!(answer(&said).starts_with(&moved), "{said}");
    for (name, text) in FIRST {
        assert_eq!(fs::read_to_string(tools.program().join(name)).unwrap(), text, "{name}");
    }
    assert_eq!(fs::read_to_string(tools.old().join("agent.ps1")).unwrap(), "agent 1", "the task's agent");
    let programs = tools.programs();
    assert_eq!(programs.len(), 1, "{programs:?}");
    let named = programs[0].strip_prefix("guesthouse-agent-").and_then(|rest| rest.strip_suffix(".exe"));
    assert!(
        named.is_some_and(|hash| hash.len() == 12 && hash.chars().all(|c| c.is_ascii_hexdigit())),
        "{programs:?}"
    );
    let exe = tools.program().join(&programs[0]);
    assert_eq!(fs::read_to_string(&exe).unwrap(), "program 1", "a copy of the program");
    let helpers = made(&tools, "guesthouse-session");
    assert_eq!(helpers.len(), 1, "{helpers:?}");
    assert_eq!(helpers[0].strip_prefix("guesthouse-session-"), programs[0].strip_prefix("guesthouse-agent-"));
    let helper = tools.program().join(&helpers[0]);
    assert_eq!(fs::read_to_string(&helper).unwrap(), "program 1", "a copy of the program");
    assert!(
        !tools.program().join("guesthouse-agent-new.exe").exists()
            && !tools.program().join("guesthouse-session-new.exe").exists()
    );
    let did: Vec<_> = did(&said).into_iter().filter(|line| !line.starts_with("icacls")).collect();
    assert_eq!(
        did[..2],
        [
            format!(
                "new service GuesthouseAgent Manual \"{}\" \"{}\"",
                exe.display(),
                tools.data().display()
            )
            .as_str(),
            "sc failure GuesthouseAgent reset= 86400 actions= restart/5000/restart/10000/restart/30000"
        ],
        "{said}"
    );
    assert!(!did_any_of(&did, "entry GuesthouseSession") && !did_any_of(&did, "asked"), "{said}");
    let uninstall = format!(
        "powershell.exe -NoProfile -ExecutionPolicy Bypass -File \"{}\"",
        tools.program().join("uninstall.ps1").display()
    );
    for entry in [
        "entry DisplayName=Guesthouse guest tools".to_owned(),
        "entry DisplayVersion=9.9.9".to_owned(),
        format!("entry UninstallString={uninstall}"),
        format!("entry QuietUninstallString={uninstall} -Quiet"),
        "entry NoModify=1".to_owned(),
    ] {
        assert!(did.contains(&entry.as_str()), "{entry}: {said}");
    }
    let hand_over = format!(
        "register guesthouse-handover powershell.exe -NoProfile -ExecutionPolicy Bypass -File \"{}\" -Data \"{}\" -Old \"{}\" -Program \"{}\"",
        tools.program().join("handover.ps1").display(),
        tools.data().display(),
        tools.old().display(),
        exe.display()
    );
    assert_eq!(did[did.len() - 2..], [hand_over.as_str(), "start guesthouse-handover"], "{said}");
}

/// A hand-over cut short leaves the task running its agent behind a guard, and that agent is the
/// one that serves until the next hand-over, so it is kept up to date too.
#[test]
fn a_guarded_tasks_agent_is_kept_up_to_date() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    tools.put_old("agent.ps1", "an older agent");
    let said =
        tools.run(&Guest { old_task: true, task_guarded: true, service: true, ..Guest::default() }, &FIRST);
    assert!(answer(&said).starts_with("handing over"), "{said}");
    assert_eq!(fs::read_to_string(tools.old().join("agent.ps1")).unwrap(), "agent 1", "the task's agent");
}

/// A new guest's setup makes the service to start with Windows, and starts nothing itself. The next
/// start finds everything as it was sent and changes nothing.
#[test]
fn a_new_guest_gets_the_service_and_the_next_start_changes_nothing() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    let said = tools.run(&Guest::default(), &FIRST);
    assert!(answer(&said).starts_with("tools installed; the session helper is new (agent "), "{said}");
    let did = did(&said);
    assert!(did[0].starts_with("new service GuesthouseAgent Automatic "), "{said}");
    assert!(!did.iter().any(|line| line.contains("guesthouse-handover")), "{said}");
    let said = tools.run(&Guest { service: true, ..Guest::default() }, &FIRST);
    assert!(answer(&said).starts_with("tools current (agent "), "{said}");
    assert!(!did_any(&said, "new service") && !did_any(&said, "start "), "{said}");
}

/// A plugin's payload, in folders of its own beside Guesthouse's (plugin-payload.ps1), outlives a
/// hand-over, and nothing of it is named.
#[test]
fn a_plugins_payload_outlives_a_hand_over() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    let payload = tools.scratch.path("Program Files/Guesthouse Plugins/echo/bin/svc.exe");
    let key = tools.scratch.path("pd/Guesthouse Plugins/echo/key.txt");
    for file in [&payload, &key] {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "the plugin's").unwrap();
    }
    tools.put_old("agent.ps1", "an older agent");
    let said = tools.run(&Guest { old_task: true, ..Guest::default() }, &FIRST);
    assert!(answer(&said).starts_with("handing over"), "{said}");
    assert!(payload.exists() && key.exists(), "{said}");
    assert!(
        !did(&said)
            .iter()
            .any(|line| line.contains("Guesthouse Plugins") || line.contains("GuesthousePlugin"))
    );
}

/// Marks each copy of the program a run left, so a run that makes it again shows.
fn mark_copies(tools: &Tools) -> Vec<String> {
    let mut copies = made(tools, "guesthouse-agent");
    copies.extend(made(tools, "guesthouse-session"));
    for copy in &copies {
        fs::write(tools.program().join(copy), "kept").unwrap();
    }
    copies
}

/// Whether each copy marked is there as it was marked, and no other.
fn copies_kept(tools: &Tools, copies: &[String]) -> bool {
    let mut now = made(tools, "guesthouse-agent");
    now.extend(made(tools, "guesthouse-session"));
    now == copies
        && copies.iter().all(|copy| fs::read_to_string(tools.program().join(copy)).unwrap() == "kept")
}

/// The same program's bytes keep the copies there are: none is written again, and no other is made.
#[test]
fn the_same_bytes_keep_the_same_copies() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    tools.run(&Guest::default(), &FIRST);
    let copies = mark_copies(&tools);
    assert_eq!(copies.len(), 2, "{copies:?}");
    let said = tools.run(&Guest { service: true, ..Guest::default() }, &FIRST);
    assert!(answer(&said).starts_with("tools current (agent "), "{said}");
    assert!(copies_kept(&tools, &copies), "{said}");
}

fn did_any(said: &Said, start: &str) -> bool {
    did_any_of(&did(said), start)
}

fn did_any_of(did: &[&str], start: &str) -> bool {
    did.iter().any(|line| line.starts_with(start))
}

/// A new agent alone is left for the service's agent to take, which it does by ending itself.
#[test]
fn a_new_agent_alone_needs_no_hand_over() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    tools.run(&Guest::default(), &FIRST);
    let copies = mark_copies(&tools);
    let mut files = FIRST;
    files[1].1 = "agent 2";
    let said = tools.run(&Guest { service: true, ..Guest::default() }, &files);
    assert!(answer(&said).starts_with("agent updated (agent "), "{said}");
    assert_eq!(fs::read_to_string(tools.program().join("agent.ps1")).unwrap(), "agent 2");
    assert!(copies_kept(&tools, &copies) && !did_any(&said, "register"), "{said}");
}

/// A new program makes copies of its own, named for its bytes, beside the ones that run, and the
/// hand-over then has the service run the new one. Until it has, each start hands over again, with
/// the copies made the first time.
#[test]
fn a_new_program_makes_new_copies_and_is_handed_over() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    tools.run(&Guest::default(), &FIRST);
    let first = tools.programs();
    let mut files = FIRST;
    files[0].1 = "program 2";
    let said = tools.run(&Guest { service: true, ..Guest::default() }, &files);
    assert!(answer(&said).starts_with("handing over (agent "), "{said}");
    assert_eq!(fs::read_to_string(tools.program().join("guesthouse-guest.exe")).unwrap(), "program 2");
    let programs = tools.programs();
    assert_eq!(programs.len(), 2, "{programs:?}");
    let new = programs.iter().find(|name| !first.contains(name)).unwrap();
    assert_eq!(fs::read_to_string(tools.program().join(new)).unwrap(), "program 2");
    assert_eq!(
        fs::read_to_string(tools.program().join(&first[0])).unwrap(),
        "program 1",
        "the one that runs"
    );
    let to = format!("-Program \"{}\"", tools.program().join(new).display());
    assert!(
        did(&said).iter().any(|line| line.starts_with("register guesthouse-handover") && line.ends_with(&to)),
        "{said}"
    );
    assert!(!did_any(&said, "new service"), "{said}");
    let copies = mark_copies(&tools);
    let said = tools.run(&Guest { service: true, ..Guest::default() }, &files);
    assert!(answer(&said).starts_with("handing over (agent "), "{said}");
    assert!(copies_kept(&tools, &copies), "made once: {said}");
    tools.hand_over_to(new);
    let said = tools.run(&Guest { service: true, ..Guest::default() }, &files);
    assert!(answer(&said).starts_with("tools current"), "{said}");
}

/// A hand-over cut short while it tried a new program leaves that program's service, which goes.
#[test]
fn a_trial_service_left_behind_goes() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    tools.run(&Guest::default(), &FIRST);
    let said = tools.run(&Guest { service: true, trial_left: true, ..Guest::default() }, &FIRST);
    assert!(answer(&said).starts_with("tools current"), "{said}");
    let did = did(&said);
    assert_eq!(did[..2], ["stop service GuesthouseAgentTrial", "sc delete GuesthouseAgentTrial"], "{said}");
}

/// Once the service runs a new program, the session's helper's copy of it takes the place of the one
/// Windows starts at sign-in, has the helpers that run the one before end, and that one goes. The
/// same program changes nothing, but takes away an older one that was left.
#[test]
fn a_new_session_helper_has_the_old_ones_end() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    tools.run(&Guest::default(), &FIRST);
    let first = made(&tools, "guesthouse-session");
    let said = tools.run(&Guest { service: true, ..Guest::default() }, &FIRST);
    assert!(answer(&said).starts_with("tools current (agent "), "{said}");
    assert!(!did_any(&said, "entry GuesthouseSession") && !did_any(&said, "asked"), "{said}");
    let mut files = FIRST;
    files[0].1 = "program 2";
    let service = tools.programs();
    tools.run(&Guest { service: true, ..Guest::default() }, &files);
    tools.hand_over_to(tools.programs().iter().find(|name| !service.contains(name)).unwrap());
    let said = tools.run(&Guest { service: true, ..Guest::default() }, &files);
    assert!(answer(&said).starts_with("tools current; the session helper is new (agent "), "{said}");
    let now = made(&tools, "guesthouse-session");
    assert_eq!(now.len(), 1, "the one before goes: {now:?}");
    assert_ne!(now, first);
    let helper = tools.program().join(&now[0]);
    let did = did(&said);
    let entry = format!("entry GuesthouseSession=\"{}\"", helper.display());
    let set = did.iter().position(|line| *line == entry).unwrap();
    assert_eq!(did[set + 1], "asked quit", "{said}");
    // One a helper still held at that start goes at a later one.
    fs::write(tools.program().join("guesthouse-session-0123456789ab.exe"), "held").unwrap();
    let said = tools.run(&Guest { service: true, ..Guest::default() }, &files);
    assert!(answer(&said).starts_with("tools current (agent "), "{said}");
    assert_eq!(made(&tools, "guesthouse-session"), now, "{said}");
}

/// The tasks that ran as one account what the session's helper runs now go, at the first start whose
/// service runs the helper's other end, and the size the display driver's take-over ran at is kept for
/// console.ps1. Other tasks stay.
#[test]
fn the_tasks_the_session_helper_replaces_go() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    tools.run(&Guest::default(), &FIRST);
    let take_over = "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"C:\\Program Files\\Guesthouse\\idd\\take-over-display.ps1\" 2560 1440 144";
    let mut guest = Guest { service: true, ..Guest::default() };
    for (name, runs) in [
        ("guesthouse-display", take_over),
        ("gpupv-setmode", "--headless powershell.exe -File \"C:\\Program Files\\Guesthouse\\setmode.ps1\""),
        (
            "gpupv-clipboard",
            "--headless powershell.exe -STA -File \"C:\\Program Files\\Guesthouse\\clipboard.ps1\"",
        ),
        (
            "ghapply-display",
            "--headless powershell.exe -File \"C:\\Program Files\\Guesthouse\\apply-display.ps1\"",
        ),
        ("gpupv-recipe", "--headless powershell.exe -File \"C:\\Program Files\\Guesthouse\\recipe-run.ps1\""),
        ("someone-elses", "-File C:\\Tools\\backup.ps1"),
    ] {
        guest.other_tasks.push((name.to_owned(), runs.to_owned()));
    }
    let said = tools.run(&guest, &FIRST);
    let unregistered: Vec<_> = did(&said).into_iter().filter(|line| line.starts_with("unregister")).collect();
    assert_eq!(
        unregistered,
        [
            "unregister gpupv-setmode",
            "unregister guesthouse-display",
            "unregister gpupv-clipboard",
            "unregister ghapply-display"
        ],
        "{said}"
    );
    assert!(answer(&said).contains("; took away the task guesthouse-display; "), "{said}");
    assert_eq!(fs::read_to_string(tools.data().join("take-over.txt")).unwrap().trim(), "2560 1440 144");
    // A size the driver's install wrote stays as it is.
    fs::write(tools.data().join("take-over.txt"), "1920 1080 60").unwrap();
    tools.run(&guest, &FIRST);
    assert_eq!(fs::read_to_string(tools.data().join("take-over.txt")).unwrap(), "1920 1080 60");
}

/// The viewer's helpers a task started go on listening once their task has gone, so each is ended,
/// in either folder, and waited for. One a session's helper started is left, as are other scripts.
/// It counts by the processes and not by the tasks, so a start after one that couldn't end them tries
/// again.
#[test]
fn the_helpers_tasks_started_end_with_them() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    tools.run(&Guest::default(), &FIRST);
    let helper = |name: &str| {
        format!(
            "powershell.exe -NoProfile -STA -ExecutionPolicy Bypass -File \"C:\\Program Files\\Guesthouse\\{name}.ps1\""
        )
    };
    let guest = Guest {
        service: true,
        other_tasks: vec![("gpupv-clipboard".to_owned(), format!("--headless {}", helper("clipboard")))],
        processes: vec![
            (31, 30, helper("clipboard")),
            (32, 30, "powershell.exe -File C:\\gpupv\\window-size.ps1".to_owned()),
            (33, 900, helper("files")),
            (34, 30, helper("clipboard-ask")),
            (35, 30, "powershell.exe -File C:\\Tools\\app-windows.ps1".to_owned()),
        ],
        session_helpers: vec![900],
        ..Guest::default()
    };
    let said = tools.run(&guest, &FIRST);
    let did = did(&said);
    let ended: Vec<_> = did.iter().filter(|line| line.starts_with("end process")).collect();
    assert_eq!(ended, [&"end process 31", &"end process 32"], "{said}");
    let at = |line: &str| did.iter().position(|done| *done == line).unwrap();
    assert!(at("unregister gpupv-clipboard") < at("end process 31"), "{said}");
    assert!(answer(&said).contains("; ended 2 helpers from before"), "{said}");
}

/// A start without the program makes no service and changes no task, so the agent that serves goes
/// on, and the next start, with the program, tries again. A guest whose service runs the program
/// keeps it, its tasks and its Run value as they were.
#[test]
fn without_the_program_nothing_changes() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    let said = tools.run(&Guest { old_task: true, ..Guest::default() }, &FIRST[1..]);
    assert!(
        answer(&said).starts_with("FAILED: no guesthouse-guest.exe to run the service with (agent "),
        "{said}"
    );
    assert!(!did_any(&said, "new service") && !did_any(&said, "register"), "{said}");
    assert!(tools.programs().is_empty() && made(&tools, "guesthouse-session").is_empty());
    let said = tools.run(&Guest { old_task: true, ..Guest::default() }, &FIRST);
    assert!(did_any(&said, "new service GuesthouseAgent Manual"), "{said}");

    let tools = Tools::new();
    tools.run(&Guest::default(), &FIRST);
    let copies = mark_copies(&tools);
    let guest = Guest {
        service: true,
        other_tasks: vec![(
            "gpupv-setmode".to_owned(),
            "--headless powershell.exe -File setmode.ps1".to_owned(),
        )],
        ..Guest::default()
    };
    let said = tools.run(&guest, &FIRST[1..]);
    assert!(answer(&said).starts_with("FAILED: no guesthouse-guest.exe"), "{said}");
    for left in ["unregister", "entry GuesthouseSession", "register", "new service", "stop service", "asked"]
    {
        assert!(!did_any(&said, left), "{left}: {said}");
    }
    assert!(copies_kept(&tools, &copies), "{said}");
}

/// Until the service runs the new program, the session's helper's copy of it has nothing to
/// reach, so the tasks it replaces, and the viewer's helpers they started, stay as they are, and Windows
/// isn't told to start the new helper. A hand-over that fails leaves the guest working as it was. The
/// run after one that worked, which the host sends, makes the change.
#[test]
fn the_tasks_stay_until_the_service_runs_the_new_program() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    tools.run(&Guest::default(), &FIRST);
    let first = tools.programs();
    let mut files = FIRST;
    files[0].1 = "program 2";
    let clipboard = "powershell.exe -NoProfile -STA -File \"C:\\Program Files\\Guesthouse\\clipboard.ps1\"";
    let guest = Guest {
        service: true,
        other_tasks: vec![
            ("gpupv-setmode".to_owned(), "--headless powershell.exe -File setmode.ps1".to_owned()),
            ("gpupv-clipboard".to_owned(), format!("--headless {clipboard}")),
        ],
        processes: vec![(31, 30, clipboard.to_owned())],
        ..Guest::default()
    };
    let said = tools.run(&guest, &files);
    assert!(answer(&said).starts_with("handing over (agent "), "{said}");
    for left in ["unregister", "entry GuesthouseSession", "asked", "end process"] {
        assert!(!did_any(&said, left), "{left}: {said}");
    }
    assert_eq!(made(&tools, "guesthouse-session").len(), 2, "made, and the one before kept: {said}");
    let new = tools.programs().into_iter().find(|name| !first.contains(name)).unwrap();
    tools.hand_over_to(&new);
    let said = tools.run(&guest, &files);
    assert!(
        answer(&said).starts_with(
            "tools current; the session helper is new; took away the task gpupv-setmode; \
             took away the task gpupv-clipboard; ended 1 helper from before (agent "
        ),
        "{said}"
    );
    assert_eq!(made(&tools, "guesthouse-session").len(), 1, "{said}");
}

/// A copy for the session's helper that can't be written leaves the tasks, the Run key and the service
/// as they were, though the service's copy was made.
#[test]
fn a_helper_that_cant_be_made_changes_nothing() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    tools.run(&Guest::default(), &FIRST);
    let first = tools.programs();
    let helpers = made(&tools, "guesthouse-session");
    // Where the copy is written first, a folder with something in it, which the script can't clear.
    let blocked = tools.program().join("guesthouse-session-new.exe");
    fs::create_dir_all(&blocked).unwrap();
    fs::write(blocked.join("held"), "held").unwrap();
    let guest = Guest {
        service: true,
        other_tasks: vec![(
            "gpupv-setmode".to_owned(),
            "--headless powershell.exe -File setmode.ps1".to_owned(),
        )],
        ..Guest::default()
    };
    let mut files = FIRST;
    files[0].1 = "program 2";
    let said = tools.run(&guest, &files);
    assert!(answer(&said).starts_with("FAILED: "), "{said}");
    for left in ["unregister", "entry GuesthouseSession", "register", "new service", "stop service"] {
        assert!(!did_any(&said, left), "{left}: {said}");
    }
    assert_eq!(tools.programs().len(), 2, "the service's copy is made: {said}");
    assert_eq!(
        made(&tools, "guesthouse-session"),
        [helpers, vec!["guesthouse-session-new.exe".to_owned()]].concat(),
        "{said}"
    );
    assert!(first.iter().all(|name| tools.programs().contains(name)));
}

/// A hand-over still under way is left to finish.
#[test]
fn a_running_hand_over_is_left_alone() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    let said = tools
        .run(&Guest { old_task: true, service: true, hand_over_running: true, ..Guest::default() }, &FIRST);
    assert!(answer(&said).starts_with("handover running (agent "), "{said}");
    assert!(!did_any(&said, "register") && !did_any(&said, "unregister"), "{said}");
}

/// What a guest from before keeps in C:\gpupv, and the tasks that run something there.
fn older_guest(tools: &Tools) -> Guest {
    for (name, text) in [
        ("token.txt", "the token"),
        ("agent.ps1", "an older agent"),
        ("setmode.ps1", "an older setmode"),
        ("nv-store.ps1", "copy the store"),
        ("setup.log", "setup done"),
        ("idd/take-over-display.ps1", "an older take-over"),
        ("idd/pkg/GuesthouseDisplay.inf", "the driver"),
        ("cap/display.log", "taken over"),
        ("cap/setmode.txt", "the mode"),
        ("serial-driver/vioser.inf", "the serial driver"),
    ] {
        tools.put_old(name, text);
    }
    // The start's guest-rights.ps1 makes the results folder first, with the session scripts' files empty.
    fs::create_dir_all(tools.data().join("cap")).unwrap();
    fs::write(tools.data().join("cap").join("setmode.txt"), "").unwrap();
    let old = tools.old();
    let old = old.display();
    Guest {
        old_task: true,
        other_tasks: vec![
            (
                "gpupv-setmode".to_owned(),
                format!(
                    "--headless powershell.exe -NoProfile -ExecutionPolicy Bypass -File {old}\\setmode.ps1"
                ),
            ),
            (
                "guesthouse-display".to_owned(),
                format!(
                    "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{old}\\idd\\take-over-display.ps1\" 1920 1080 60"
                ),
            ),
            (
                "gpupv-nv-store".to_owned(),
                format!(
                    "-NoProfile -ExecutionPolicy Bypass -File {old}\\nv-store.ps1 -Status {old}\\nv-store-boot.status"
                ),
            ),
            ("someone-elses".to_owned(), "-File C:\\Tools\\backup.ps1".to_owned()),
        ],
        ..Guest::default()
    }
}

/// An older guest's folder goes to the new ones before anything else: the token for SYSTEM and
/// administrators alone before it has the token in it, the programs, the display driver's folder
/// with them, to Program Files, the rest to ProgramData, file by file, but for what is there already. Its tasks
/// run from the new places, but for the agent's, and the copies the console's work runs are refreshed.
/// The ones the session's helper replaces stay, from there, until the service runs its other end.
#[test]
fn an_older_guests_folder_moves_first() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    let guest = older_guest(&tools);
    let said = tools.run_refreshing(
        &guest,
        &FIRST,
        &[
            ("setmode.ps1", "setmode 2"),
            ("idd\\take-over-display.ps1", "take-over 2"),
            ("nothing.ps1", "no copy"),
        ],
    );
    let (program, data, old) = (tools.program(), tools.data(), tools.old());
    let token = data.join("token.txt");
    assert_eq!(fs::read_to_string(&token).unwrap(), "the token");
    let did = did(&said);
    assert_eq!(
        did[0], "icacls token.txt.new /inheritance:r /grant:r *S-1-5-18:(F) *S-1-5-32-544:(F)",
        "{said}"
    );
    assert!(!data.join("token.txt.new").exists());
    assert!(
        did.contains(&"set setmode.txt.part given rules of setmode.txt"),
        "the file it fills keeps its rules: {said}"
    );
    let parts = |place: &PathBuf| {
        fs::read_dir(place.join("cap"))
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".part"))
            .count()
    };
    assert_eq!(parts(&data), 0, "{said}");
    let log = fs::read_to_string(data.join("handover.log")).unwrap();
    assert!(log.trim_end().ends_with(" handing over"), "the hand-over's own word comes after this: {log}");
    for (place, name, text) in [
        (&program, "setmode.ps1", "setmode 2"),
        (&program, "nv-store.ps1", "copy the store"),
        (&program, "agent.ps1", "agent 1"),
        (&program, "idd/take-over-display.ps1", "take-over 2"),
        (&program, "idd/pkg/GuesthouseDisplay.inf", "the driver"),
        (&data, "setup.log", "setup done"),
        (&data, "serial-driver/vioser.inf", "the serial driver"),
        (&data, "cap/setmode.txt", "the mode"),
        (&data, "cap/display.log", "taken over"),
    ] {
        assert_eq!(fs::read_to_string(place.join(name)).unwrap(), text, "{name}: {said}");
    }
    assert!(!program.join("nothing.ps1").exists(), "only a copy the guest has is refreshed");
    assert!(old.join("token.txt").exists(), "the old folder stays until the hand-over");
    // Join-Path puts the separator of the system the test runs on.
    let at = |place: &PathBuf, name: &str| place.join(name).display().to_string();
    let moved = format!(
        "task gpupv-nv-store runs -NoProfile -ExecutionPolicy Bypass -File \"{}\" -Status \"{}\"",
        at(&program, "nv-store.ps1"),
        at(&data, "nv-store-boot.status")
    );
    assert!(did.contains(&moved.as_str()), "{moved}: {said}");
    for left in ["gpupv-agent", "someone-elses"] {
        assert!(!did_any(&said, &format!("task {left} ")), "{left}: {said}");
    }
    for moved in [
        format!(
            "task gpupv-setmode runs --headless powershell.exe -NoProfile -ExecutionPolicy Bypass -File \"{}\"",
            at(&program, "setmode.ps1")
        ),
        format!(
            "task guesthouse-display runs -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{}\" 1920 1080 60",
            program.join("idd").join("take-over-display.ps1").display()
        ),
    ] {
        assert!(did.contains(&moved.as_str()), "{moved}: {said}");
    }
    assert!(!did_any(&said, "unregister"), "{said}");
    let answer = answer(&said);
    assert!(
        answer.starts_with(&format!("handing over; moved 9 from {}; moved the task ", old.display())),
        "{said}"
    );
    assert!(
        answer.contains("; refreshed setmode.ps1")
            && answer.contains("; refreshed idd\\take-over-display.ps1"),
        "{said}"
    );
}

/// A path a task has in the old folder goes where it belongs with the quotes it had: single ones
/// stay single, as in a -Command's double quotes, and one with none gets double ones. One with none
/// inside double quotes can't get any without changing the command, and Program Files has a space,
/// so that task stays as it was, and the answer says so.
#[test]
fn a_moved_tasks_paths_keep_their_quotes() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    let mut guest = older_guest(&tools);
    let old = tools.old();
    let old = old.display();
    guest.other_tasks = vec![
        ("guarded".to_owned(), format!("-NoProfile -Command \"if ($x) {{ exit }}; & '{old}\\setmode.ps1'\"")),
        ("double".to_owned(), format!("-File \"{old}\\setmode.ps1\" -Log {old}\\setup.log")),
        ("inside".to_owned(), format!("-NoProfile -Command \"Get-Content {old}\\setup.log\"")),
        ("stuck".to_owned(), format!("-NoProfile -Command \"& {old}\\nv-store.ps1\"")),
    ];
    let said = tools.run(&guest, &FIRST);
    let setmode = tools.program().join("setmode.ps1").display().to_string();
    let log = tools.data().join("setup.log").display().to_string();
    for moved in [
        format!("task guarded runs -NoProfile -Command \"if ($x) {{ exit }}; & '{setmode}'\""),
        format!("task double runs -File \"{setmode}\" -Log \"{log}\""),
        format!("task inside runs -NoProfile -Command \"Get-Content {log}\""),
    ] {
        assert!(did(&said).contains(&moved.as_str()), "{moved}: {said}");
    }
    assert!(!did_any(&said, "task stuck "), "{said}");
    assert!(answer(&said).contains(&format!("; the task stuck still runs from {old}")), "{said}");
}

/// A move that fails changes nothing else, so the guest goes on as it was, and the next start tries
/// again.
#[test]
fn a_move_that_fails_leaves_the_guest_as_it_was() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    let guest = Guest { icacls_fails: true, ..older_guest(&tools) };
    let said = tools.run(&guest, &FIRST);
    assert!(answer(&said).starts_with("FAILED: the token's rules were not set (5) (agent "), "{said}");
    assert!(!tools.data().join("token.txt").exists() && !tools.data().join("token.txt.new").exists());
    assert!(!tools.program().join("agent.ps1").exists());
    assert_eq!(fs::read_to_string(tools.old().join("agent.ps1")).unwrap(), "an older agent");
    assert!(!did_any(&said, "register") && !did_any(&said, "task "), "{said}");
}

/// A token a move cut short left empty is moved again.
#[test]
fn a_token_left_empty_is_moved_again() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    let guest = older_guest(&tools);
    fs::create_dir_all(tools.data()).unwrap();
    fs::write(tools.data().join("token.txt"), "").unwrap();
    let said = tools.run(&guest, &FIRST);
    assert!(answer(&said).starts_with("handing over"), "{said}");
    assert_eq!(fs::read_to_string(tools.data().join("token.txt")).unwrap(), "the token");
}

/// What a hand-over couldn't take away goes at a later start, once no task runs the agent from it,
/// and nothing that is in the new folders already is taken from it again.
#[test]
fn what_is_left_of_the_old_folder_goes_later() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    tools.run(&Guest::default(), &FIRST);
    fs::write(tools.data().join("token.txt"), "the token").unwrap();
    tools.put_old("token.txt", "an older token");
    let said = tools.run(&Guest { service: true, ..Guest::default() }, &FIRST);
    assert!(
        answer(&said).starts_with(&format!("tools current; took away {} (agent ", tools.old().display())),
        "{said}"
    );
    assert!(!tools.old().exists());
    assert_eq!(fs::read_to_string(tools.data().join("token.txt")).unwrap(), "the token");
    assert!(!did_any(&said, "icacls"), "{said}");
}
