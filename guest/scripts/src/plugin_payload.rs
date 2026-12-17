//! The plugins' payloads in Windows (windows/plugin-payload.ps1), which the Linux host sends at each
//! start of a machine with plugins and when one is taken off while it runs. Program Files and
//! ProgramData are folders of a scratch folder, and Windows' services, processes, Run key, folder rules,
//! installers and the session at the console are stood in for by functions, which are found before the
//! commands of the same names, so nothing here changes this PC.

use crate::{Said, Scratch, guest_script, names, quote, run, shell};
use std::fs;
use std::path::PathBuf;

/// The stand-ins. `$owners` gives, by the folder Program Files or ProgramData stand in for, `pf` or
/// `pd`, the owner its Guesthouse Plugins folder has at each look, in turn, or a script that does
/// something to the folder and says the owner, and then the administrators; its rules are the ones
/// the script gives it, and at the next look also those in `$extra` by the same name. `$services` and `$run` are what is
/// there before, `$codes` each installer's exit code by its name, `$processes` what runs, and
/// `$startFails` makes a service fail to start.
const STAND_INS: &str = r##"
$global:did = [System.Collections.ArrayList]::new()
function Note([string]$Text) { [void]$global:did.Add($Text) }
$global:owners = @{}
$global:extra = @{}
$global:services = @{}
$global:run = @{}
$global:codes = @{}
$global:processes = @()
$global:ended = [System.Collections.ArrayList]::new()
function Get-NetFirewallRule { [CmdletBinding()] param($DisplayName)
    if ($global:failQuery) { Write-Error -Category PermissionDenied 'query denied' }
    if ($DisplayName -and -not $global:rules) { Write-Error -Category ObjectNotFound 'no matching rules' }
    foreach ($rule in $global:rules) { [pscustomobject]@{ DisplayName = $rule } } }
function Remove-NetFirewallRule { [CmdletBinding()] param($InputObject)
    if ($global:deny) { throw 'access denied' }
    Note "removed rule $($InputObject.DisplayName)" }
function Get-Acl { [CmdletBinding()] param($LiteralPath)
    $root = Split-Path -Leaf (Split-Path -Parent $LiteralPath)
    $owner = 'BA'
    $queue = @($global:owners[$root] | Where-Object { $null -ne $_ })
    if ($queue.Count) {
        $owner = $queue[0]
        $global:owners[$root] = @($queue | Select-Object -Skip 1)
    }
    if ($owner -is [scriptblock]) { $owner = & $owner $LiteralPath }
    $users = if ($root -eq 'pf') { '(A;OICI;0x1200a9;;;BU)' } else { '' }
    $more = $global:extra[$root]
    $global:extra.Remove($root)
    [pscustomobject]@{ Sddl = "O:${owner}G:SYD:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)$users$more" } }
function icacls.exe { Note "icacls $(Split-Path -Leaf $args[0]) $($args[1..9] -join ' ')"; $global:LASTEXITCODE = 0 }
function Get-Service { [CmdletBinding()] param($Name) if ($global:services.ContainsKey($Name)) { [pscustomobject]@{ Name = $Name } } }
function Start-Service { [CmdletBinding()] param($Name) if ($global:startFails) { throw 'Cannot start service' }; Note "start service $Name" }
function sc.exe { Note "sc $args"; if ($args[0] -eq 'delete') { $global:services.Remove($args[1]) } }
function New-Service { [CmdletBinding()] param($Name, $BinaryPathName, $DisplayName, $Description, $StartupType)
    $global:services[$Name] = $BinaryPathName
    Note "new service $Name $StartupType $BinaryPathName as $DisplayName" }
function Get-CimInstance { [CmdletBinding()] param($ClassName, $Filter)
    if ($ClassName -eq 'Win32_Process') { $global:processes | Where-Object { $_.ProcessId -notin $global:ended } }
    else { [pscustomobject]@{ Filter = $Filter } } }
function Invoke-CimMethod { [CmdletBinding()] param($InputObject, $MethodName, $Arguments)
    Note "$MethodName $($InputObject.Filter) to run as $($Arguments.StartName)"
    [pscustomobject]@{ ReturnValue = 0 } }
function Stop-Process { [CmdletBinding()] param($Id, [switch]$Force) [void]$global:ended.Add($Id); Note "end process $Id" }
function Get-Process { [CmdletBinding()] param($Id) }
function Get-ItemProperty { [CmdletBinding()] param($LiteralPath, $Name)
    if ($global:run.ContainsKey($Name)) { [pscustomobject]@{ $Name = $global:run[$Name] } } }
function New-ItemProperty { [CmdletBinding()] param($Path, $Name, $Value, $PropertyType, [switch]$Force)
    $global:run[$Name] = $Value
    Note "run value $Name = $Value" }
function Remove-ItemProperty { [CmdletBinding()] param($LiteralPath, $Name, [switch]$Force)
    $global:run.Remove($Name)
    Note "no run value $Name" }
function Start-Process { [CmdletBinding()] param($FilePath, $ArgumentList, [switch]$PassThru, $WindowStyle)
    $leaf = Split-Path -Leaf $FilePath
    Note "install with $leaf $ArgumentList"
    $code = if ($global:codes.ContainsKey($leaf)) { $global:codes[$leaf] } else { 0 }
    $done = [pscustomobject]@{ Handle = 1; ExitCode = $code }
    $done | Add-Member -MemberType ScriptMethod -Name WaitForExit -Value { param($Milliseconds)
        if (-not $global:hang) { return $true }
        if ($null -eq $Milliseconds) { Note 'wait after kill'; return }
        $false }
    $done | Add-Member -MemberType ScriptMethod -Name Kill -Value { Note 'kill installer' }
    $done | Add-Member -MemberType ScriptMethod -Name Dispose -Value { if ($global:hang) { Note 'dispose installer' } }
    $done }
"##;

/// The SHA-256 of "svc", "tray" and "setup", the files' stand-in bytes.
const SVC: &str = "348c658682ae8701d3e9d21f191872491cf15e6acbb1681770b1cb787c1cf7ff";
const TRAY: &str = "ad9a0cab12eef90639233b67f4e8fec1a6b87333519f84eb42d912d3fe13e2fb";
const SETUP: &str = "8fb6d5f37e8055ce720bd0b1d56587f88c0071f285966ba17e72b2b12672aa73";

/// A payload with a service, a session program and an installer, as the host gives it.
fn echo(digest: &str, account: &str, key: &str) -> String {
    format!(
        r#"{{"Id":"echo","Name":"Echo","Digest":"{digest}","Account":"{account}","Service":"bin/svc.exe","Session":"bin/tray.exe","RunOnce":[{{"Program":"setup.exe","Args":["/S","/D=a b"]}}],"Files":[{{"Path":"bin/svc.exe","Sha256":"{SVC}"}},{{"Path":"bin/tray.exe","Sha256":"{TRAY}"}},{{"Path":"setup.exe","Sha256":"{SETUP}"}}],"Key":"{key}"}}"#
    )
}

fn asked(step: &str, payloads: &[String], sent: &[&str]) -> String {
    let sent: Vec<String> = sent.iter().map(|id| format!("\"{id}\"")).collect();
    format!(r#"{{"Step":"{step}","Payloads":[{}],"Sent":[{}]}}"#, payloads.join(","), sent.join(","))
}

struct Guest {
    scratch: Scratch,
}

impl Guest {
    fn new() -> Self {
        let scratch = Scratch::new();
        let helper = scratch.path("pf/Guesthouse/session.ps1");
        fs::create_dir_all(helper.parent().unwrap()).unwrap();
        fs::write(helper, "function Invoke-SessionCommand { Note \"in the session: $($args[0])\" }\n")
            .unwrap();
        Self { scratch }
    }

    fn program(&self, inside: &str) -> PathBuf {
        self.scratch.path("pf").join("Guesthouse Plugins").join(inside.split('/').collect::<PathBuf>())
    }

    fn data(&self, inside: &str) -> PathBuf {
        self.scratch.path("pd").join("Guesthouse Plugins").join(inside.split('/').collect::<PathBuf>())
    }

    fn put(&self, path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// The files of echo, as the host sends them ahead of the apply step.
    fn send_echo(&self, setup: &str) {
        for (file, text) in [("bin/svc.exe", "svc"), ("bin/tray.exe", "tray"), ("setup.exe", setup)] {
            self.put(self.data("echo/incoming").join(file), text);
        }
    }

    /// Runs `before`, then the script as the host sends it, and says what it said and what it did.
    fn run(&self, before: &str, asked: &str) -> Said {
        let Some(shell) = shell() else { panic!("no shell") };
        let script = fs::read_to_string(guest_script("plugin-payload.ps1")).unwrap();
        // Get-Acl above supplies the Windows security descriptors. On Unix
        // the .NET constructor for the directory ACL is unavailable. Stand
        // in only for creation, retaining both root and ownership checks.
        #[cfg(not(windows))]
        let script = {
            let begin = script.find("$made = [Security.AccessControl.DirectorySecurity]::new()").unwrap();
            let end = script[begin..].find("if (-not (Test-Root $Root $Rules))").unwrap() + begin;
            let mut patched = script;
            patched.replace_range(begin..end, "[void][IO.Directory]::CreateDirectory($Root)\n        ");
            patched
        };
        run(
            shell,
            &format!(
                "{STAND_INS}
                $env:ProgramFiles = {pf}
                $env:ProgramData = {pd}
                {before}
                $payloads = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes('{asked}'))
                {script}
                $global:did | ForEach-Object {{ \"did: $_\" }}",
                pf = quote(&self.scratch.path("pf")),
                pd = quote(&self.scratch.path("pd")),
            ),
        )
    }
}

fn said(said: &Said) -> Vec<&str> {
    said.lines().into_iter().filter(|line| !line.starts_with("did: ")).collect()
}

fn did(said: &Said) -> Vec<&str> {
    said.lines().into_iter().filter_map(|line| line.strip_prefix("did: ")).collect()
}

#[test]
fn a_payload_is_installed_once_and_then_kept_with_each_starts_key() {
    let Some(_) = shell() else { return };
    let guest = Guest::new();
    let ready = guest.run("", &asked("ready", &[echo("one", "system", "")], &[]));
    assert_eq!(said(&ready), ["send echo", "ready"], "{ready}");
    assert!(guest.data("echo/incoming/bin").is_dir(), "{ready}");
    guest.send_echo("setup");
    let applied = guest.run("", &asked("apply", &[echo("one", "system", "key-1")], &["echo"]));
    assert_eq!(said(&applied), ["installed echo", "applied"], "{applied}");
    let svc = guest.program("echo/bin/svc.exe");
    let tray = guest.program("echo/bin/tray.exe");
    assert_eq!(
        did(&applied),
        [
            "icacls echo /setowner *S-1-5-18 /T /C /L".to_owned(),
            "icacls echo /reset /T /C /L".to_owned(),
            "install with setup.exe /S \"/D=a b\"".to_owned(),
            format!(
                "new service GuesthousePlugin_echo Automatic \"{}\" as Echo (Guesthouse plugin)",
                svc.display()
            ),
            "sc failure GuesthousePlugin_echo reset= 86400 actions= restart/5000/restart/10000/restart/30000"
                .to_owned(),
            "start service GuesthousePlugin_echo".to_owned(),
            format!("run value GuesthousePlugin_echo = \"{}\"", tray.display()),
            format!("in the session: Start-Process -FilePath '{}'", tray.display()),
        ],
        "{applied}"
    );
    assert_eq!(names(&guest.program("echo")), ["bin/svc.exe", "bin/tray.exe", "setup.exe"]);
    assert_eq!(
        names(&guest.data("echo")),
        ["installed.txt", "key.txt"],
        "the files went in, and the state folder is empty"
    );
    assert!(guest.data("echo/state").is_dir());
    assert_eq!(fs::read_to_string(guest.data("echo/key.txt")).unwrap(), "key-1");
    let again = guest.run("", &asked("ready", &[echo("one", "system", "")], &[]));
    assert_eq!(said(&again), ["ready"], "{again}");
    let kept = guest.run("", &asked("apply", &[echo("one", "system", "key-2")], &[]));
    assert_eq!(said(&kept), ["kept echo", "applied"], "{kept}");
    assert_eq!(fs::read_to_string(guest.data("echo/key.txt")).unwrap(), "key-2");
    let changed = guest.run("", &asked("ready", &[echo("two", "system", "")], &[]));
    assert_eq!(said(&changed), ["send echo", "ready"], "a new digest is installed again: {changed}");
    let behind = guest.run("", &asked("apply", &[echo("two", "system", "key-3")], &[]));
    assert_eq!(said(&behind), ["behind echo", "applied"], "files that didn't come: {behind}");
    assert_eq!(fs::read_to_string(guest.data("echo/installed.txt")).unwrap().trim(), "one");
}

#[test]
fn a_file_that_is_not_the_one_given_or_a_failed_installer_installs_nothing() {
    let Some(_) = shell() else { return };
    let guest = Guest::new();
    guest.run("", &asked("ready", &[echo("one", "system", "")], &[]));
    guest.send_echo("tampered");
    let applied = guest.run("", &asked("apply", &[echo("one", "system", "key")], &["echo"]));
    assert_eq!(
        said(&applied),
        ["FAILED echo: setup.exe is not the file its manifest gives the SHA-256 of", "applied"],
        "{applied}"
    );
    assert!(did(&applied).is_empty(), "{applied}");
    assert!(!guest.program("echo").exists());
    guest.run("", &asked("ready", &[echo("one", "system", "")], &[]));
    guest.send_echo("setup");
    let failed = guest
        .run("$global:codes['setup.exe'] = 1", &asked("apply", &[echo("one", "system", "key")], &["echo"]));
    assert_eq!(said(&failed), ["FAILED echo: setup.exe ended with 1", "applied"], "{failed}");
    assert!(!guest.data("echo/installed.txt").exists(), "the next start tries again: {failed}");
}

#[test]
fn a_restart_or_a_service_that_wont_start_is_said_and_a_local_service_gets_its_rights() {
    let Some(_) = shell() else { return };
    let guest = Guest::new();
    guest.run("", &asked("ready", &[echo("one", "local-service", "")], &[]));
    guest.send_echo("setup");
    let applied = guest.run(
        "$global:codes['setup.exe'] = 3010; $global:startFails = $true",
        &asked("apply", &[echo("one", "local-service", "key")], &["echo"]),
    );
    assert_eq!(
        said(&applied),
        ["restart echo setup.exe", "STOPPED echo: Cannot start service", "installed echo", "applied"],
        "{applied}"
    );
    let done = did(&applied);
    let rules: Vec<&str> = done.iter().copied().filter(|line| line.starts_with("icacls")).collect();
    assert_eq!(
        rules,
        [
            "icacls echo /setowner *S-1-5-18 /T /C /L",
            "icacls echo /reset /T /C /L",
            "icacls echo /grant:r *S-1-5-19:(OI)(CI)RX /L",
            "icacls state /grant:r *S-1-5-19:(OI)(CI)M /L",
        ],
        "what an earlier version was given goes first: {applied}"
    );
    assert!(
        done.contains(&"Change Name = 'GuesthousePlugin_echo' to run as NT AUTHORITY\\LocalService"),
        "{applied}"
    );
    guest.run("", &asked("ready", &[echo("two", "system", "")], &[]));
    guest.send_echo("setup");
    let system = guest.run("", &asked("apply", &[echo("two", "system", "key")], &["echo"]));
    let rules: Vec<&str> = did(&system).into_iter().filter(|line| line.starts_with("icacls")).collect();
    assert_eq!(
        rules,
        ["icacls echo /setowner *S-1-5-18 /T /C /L", "icacls echo /reset /T /C /L"],
        "a version that runs as SYSTEM leaves LOCAL SERVICE nothing: {system}"
    );
}

#[test]
fn a_plugin_no_longer_wanted_goes_with_all_it_has() {
    let Some(_) = shell() else { return };
    let guest = Guest::new();
    guest.put(guest.program("old/bin/old.exe"), "old");
    guest.put(guest.data("old/installed.txt"), "digest");
    guest.put(guest.data("old/state/settings.json"), "{}");
    let old = guest.program("old/bin/old.exe");
    let before = format!(
        "$global:services['GuesthousePlugin_old'] = 'old'
        $global:run['GuesthousePlugin_old'] = 'old'
        $global:processes = @([pscustomobject]@{{ ProcessId = 7; ExecutablePath = {} }}, [pscustomobject]@{{ ProcessId = 8; ExecutablePath = 'C:\\Tools\\old.exe' }})",
        quote(&old)
    );
    let applied = guest.run(&before, &asked("apply", &[], &[]));
    assert_eq!(said(&applied), ["removed old", "applied"], "{applied}");
    assert_eq!(
        did(&applied),
        [
            "sc stop GuesthousePlugin_old",
            "sc delete GuesthousePlugin_old",
            "no run value GuesthousePlugin_old",
            "end process 7",
        ],
        "{applied}"
    );
    assert!(!guest.scratch.path("pf").join("Guesthouse Plugins").exists(), "{applied}");
    assert!(!guest.scratch.path("pd").join("Guesthouse Plugins").exists(), "{applied}");
    assert!(guest.scratch.path("pf/Guesthouse/session.ps1").exists(), "Guesthouse's own folder stays");
}

#[test]
fn a_folder_someone_else_made_first_goes_before_anything_is_put_in() {
    let Some(_) = shell() else { return };
    let guest = Guest::new();
    guest.put(guest.data("planted.txt"), "not Guesthouse's");
    let ready = guest.run(
        "$global:owners['pd'] = @('S-1-5-21-1-2-3-1001')",
        &asked("ready", &[echo("one", "system", "")], &[]),
    );
    assert_eq!(said(&ready), ["send echo", "ready"], "{ready}");
    assert!(!guest.data("planted.txt").exists(), "{ready}");
    guest.put(guest.data("planted.txt"), "a user's rule in a folder of the administrators");
    let given = guest.run(
        "$global:extra['pd'] = '(A;OICI;FA;;;S-1-5-21-1-2-3-1001)'",
        &asked("ready", &[echo("one", "system", "")], &[]),
    );
    assert_eq!(said(&given), ["send echo", "ready"], "{given}");
    assert!(!guest.data("planted.txt").exists(), "{given}");
    let refused = guest
        .run("", &asked("ready", &[echo("one", "system", "").replace("bin/svc.exe", "../svc.exe")], &[]));
    assert_eq!(
        said(&refused),
        ["FAILED plugin payloads: ../svc.exe is not a path in a payload"],
        "{refused}"
    );
}

#[test]
fn a_folder_taken_in_the_moment_it_is_made_stops_every_payload() {
    let Some(_) = shell() else { return };
    let guest = Guest::new();
    guest.put(guest.data("planted.txt"), "not Guesthouse's");
    let user = "S-1-5-21-1-2-3-1001";
    let taken = guest.run(
        &format!("$global:owners['pd'] = @('{user}', '{user}')"),
        &asked("ready", &[echo("one", "system", "")], &[]),
    );
    let root = guest.scratch.path("pd").join("Guesthouse Plugins");
    assert_eq!(
        said(&taken),
        [format!(
            "FAILED plugin payloads: {} was made by someone else in the moment it was made",
            root.display()
        )],
        "{taken}"
    );
    let filled = guest.run(
        &format!(
            "$global:owners['pd'] = @('{user}', {{ param($Path) Set-Content -LiteralPath (Join-Path $Path 'x.txt') 'x'; 'BA' }})"
        ),
        &asked("ready", &[echo("one", "system", "")], &[]),
    );
    assert_eq!(
        said(&filled),
        [format!(
            "FAILED plugin payloads: something was put in {} in the moment it was made",
            root.display()
        )],
        "{filled}"
    );
    assert!(!guest.data("echo").exists(), "{filled}");
}

#[test]
fn a_timed_out_installer_is_stopped_waited_for_and_disposed() {
    let Some(_) = shell() else { return };
    let guest = Guest::new();
    guest.send_echo("setup");
    let answer = guest.run("$global:hang = $true", &asked("apply", &[echo("one", "system", "")], &["echo"]));
    assert!(said(&answer).iter().any(|line| line.contains("did not end within 300 seconds")), "{answer}");
    assert!(did(&answer).ends_with(&["kill installer", "wait after kill", "dispose installer"]), "{answer}");
    assert!(!guest.data("echo/installed.txt").exists());
}

#[test]
fn removing_the_last_plugin_checks_both_roots_before_touching_either() {
    let Some(_) = shell() else { return };
    for root in ["pf", "pd"] {
        let guest = Guest::new();
        guest.put(guest.data("echo/installed.txt"), "kept");
        let file = guest.scratch.path("pf/Guesthouse Plugins/echo/service.exe");
        guest.put(file.clone(), "kept");
        let answer = guest
            .run(&format!("$global:owners['{root}'] = @('S-1-5-21-1-2-3-1001')"), &asked("apply", &[], &[]));
        assert_eq!(
            said(&answer),
            ["FAILED plugin payloads: untrusted plugin root during removal"],
            "{answer}"
        );
        assert!(did(&answer).is_empty());
        assert!(file.exists() && guest.data("echo/installed.txt").exists());
    }
}

#[cfg(unix)]
#[test]
fn a_link_in_preserved_state_stops_acl_changes() {
    let Some(_) = shell() else { return };
    let guest = Guest::new();
    guest.send_echo("setup");
    let state = guest.data("echo/state/nested");
    fs::create_dir_all(&state).unwrap();
    std::os::unix::fs::symlink(guest.scratch.path("pd"), state.join("loop")).unwrap();
    let answer = guest.run("", &asked("apply", &[echo("two", "local-service", "")], &["echo"]));
    assert!(said(&answer).iter().any(|s| s.contains("unexpected reparse point")), "{answer}");
    assert!(!did(&answer).iter().any(|s| s.starts_with("icacls")), "{answer}");
}

#[test]
fn live_removal_retires_only_obsolete_plugin_rules_and_reports_failures() {
    let Some(_) = shell() else { return };
    let guest = Guest::new();
    let rules =
        "$global:rules = @('guesthouse-plugin.echo.port','guesthouse-plugin.echo-old.port','other.rule')";
    let request = asked("apply", &[echo("one", "system", "")], &[]);
    let answer = guest.run(rules, &request);
    assert_eq!(did(&answer), ["removed rule guesthouse-plugin.echo-old.port"], "{answer}");
    let empty = asked("apply", &[], &[]);
    let answer = guest.run(rules, &empty);
    assert_eq!(
        did(&answer),
        ["removed rule guesthouse-plugin.echo.port", "removed rule guesthouse-plugin.echo-old.port"],
        "{answer}"
    );
    let answer = guest.run(&format!("{rules}\n$global:deny = $true"), &empty);
    assert!(
        said(&answer).iter().any(|s| s.starts_with("FAILED plugin payloads: firewall cleanup failed")),
        "{answer}"
    );
}

#[test]
fn no_firewall_rules_is_a_clean_apply_but_a_failed_lookup_stays_pending() {
    let Some(_) = shell() else { return };
    let guest = Guest::new();
    let empty = asked("apply", &[], &[]);
    let answer = guest.run("", &empty);
    assert_eq!(said(&answer), ["applied"], "{answer}");
    assert!(did(&answer).is_empty(), "{answer}");
    let answer = guest.run("$global:failQuery = $true", &empty);
    assert_eq!(
        said(&answer),
        ["FAILED plugin payloads: firewall cleanup failed: query denied", "applied"],
        "{answer}"
    );
}
