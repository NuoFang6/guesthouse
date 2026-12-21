//! guest/windows/agent.ps1, run for real on this PC's loopback with a token file of its own, asked the
//! way the host asks it: a line with the token and the script in Base64, and the answer until it closes.

use crate::{Scratch, guest_script, quote, shell, shell_command};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
/// PowerShell takes a while to start on a busy PC.
const STARTING: Duration = Duration::from_secs(60);
/// A display key nothing has, so the script names no display of this PC's.
const NO_VIDEO_KEY: &str = "HKCU:\\Software\\guesthouse-test-no-such-key";

fn base64(data: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let bytes = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let number = (u32::from(bytes[0]) << 16) | (u32::from(bytes[1]) << 8) | u32::from(bytes[2]);
        for at in 0..4 {
            if at <= chunk.len() {
                out.push(char::from(LETTERS[((number >> (18 - 6 * at)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The agent, running, which is ended when this goes.
struct Agent {
    child: Child,
    port: u16,
    _scratch: Scratch,
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Agent {
    fn start(shell: &str) -> Self {
        Self::launch(shell, &guest_script("agent.ps1"), "")
    }

    fn launch(shell: &str, script_path: &Path, extra_args: &str) -> Self {
        let scratch = Scratch::new();
        let token_file = scratch.path("token.txt");
        std::fs::write(&token_file, format!("{TOKEN}\r\n")).unwrap();
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
        let cmd = format!(
            "& {} -TokenFile {} -HostAddress 127.0.0.1 -ListenAddress 127.0.0.1 -Port {port} -VideoKey '{NO_VIDEO_KEY}' -AnyMachine {extra_args}",
            quote(script_path),
            quote(&token_file)
        );
        let child = shell_command(shell)
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &cmd])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut running = Self { child, port, _scratch: scratch };
        let deadline = Instant::now() + STARTING;
        let conn = loop {
            if let Some(code) = running.child.try_wait().unwrap() {
                panic!("agent exited before listening: {code}");
            }
            assert!(Instant::now() < deadline, "agent listen timeout");
            if let Ok(s) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)) {
                break s;
            }
            thread::sleep(Duration::from_millis(100));
        };
        let remaining = deadline.saturating_duration_since(Instant::now()).max(Duration::from_secs(1));
        assert_eq!(send_and_read(conn, TOKEN, "Write-Output 'up'", remaining).trim(), "up");
        running
    }

    fn ask(&self, token: &str, script: &str) -> String {
        let conn = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).unwrap();
        send_and_read(conn, token, script, Duration::from_secs(30))
    }
}

fn send_and_read(mut conn: TcpStream, token: &str, script: &str, timeout: Duration) -> String {
    conn.set_read_timeout(Some(timeout)).unwrap();
    writeln!(conn, "{token} {}", base64(script.as_bytes())).unwrap();
    let mut reply = String::new();
    conn.read_to_string(&mut reply).expect("agent closes stream after replying");
    reply
}

#[test]
fn the_agent_runs_a_script_with_the_token_and_nothing_without_it() {
    let Some(shell) = shell() else { return };
    let agent = Agent::start(shell);
    assert_eq!(agent.ask(TOKEN, "Write-Output 'ran it'").trim(), "ran it");
    assert_eq!(agent.ask("ffffffffffffffffffffffffffffffff", "Write-Output 'ran it'"), "");
}

/// Verifies only `$script:token` updates the live agent's token across requests.
#[test]
fn token_rotation_requires_script_scope() {
    let Some(shell) = shell() else { return };
    let agent = Agent::start(shell);
    let next = "fedcba9876543210fedcba9876543210";
    assert_eq!(agent.ask(TOKEN, &format!("$token = '{next}'; 'ok'")).trim(), "ok");
    assert_eq!(agent.ask(next, "Write-Output 'yes'"), "");
    assert_eq!(agent.ask(TOKEN, &format!("$script:token = '{next}'; 'ok'")).trim(), "ok");
    assert_eq!(agent.ask(next, "Write-Output 'yes'").trim(), "yes");
    assert_eq!(agent.ask(TOKEN, "Write-Output 'yes'"), "");
}

#[test]
fn a_connection_that_sends_nothing_does_not_hold_up_the_next() {
    let Some(shell) = shell() else { return };
    let agent = Agent::start(shell);
    let idle: Vec<TcpStream> =
        (0..3).map(|_| TcpStream::connect((Ipv4Addr::LOCALHOST, agent.port)).unwrap()).collect();
    let started = Instant::now();
    assert_eq!(agent.ask(TOKEN, "Write-Output 'ran it'").trim(), "ran it");
    assert!(started.elapsed() < Duration::from_secs(5), "it waited {:?} behind them", started.elapsed());
    drop(idle);
}

/// A helper's start carries the helper in Base64, which makes a line of megabytes.
#[test]
fn a_line_of_megabytes_is_read_whole() {
    let Some(shell) = shell() else { return };
    let agent = Agent::start(shell);
    let script = format!("$helper = '{}'\nWrite-Output $helper.Length", "a".repeat(2 << 20));
    assert_eq!(agent.ask(TOKEN, &script).trim(), (2 << 20).to_string());
}

/// Verifies `-RestartOnChange` causes the agent to exit cleanly after its script changes.
#[test]
fn restart_on_change_exits_after_script_update() {
    let Some(shell) = shell() else { return };
    let scratch = Scratch::new();
    let copy = scratch.path("agent.ps1");
    std::fs::copy(guest_script("agent.ps1"), &copy).unwrap();
    let mut agent = Agent::launch(shell, &copy, "-RestartOnChange");
    let cmd = format!("Add-Content -LiteralPath {} -Value '# updated'; 'done'", quote(&copy));
    assert_eq!(agent.ask(TOKEN, &cmd).trim(), "done");
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(st) = agent.child.try_wait().unwrap() {
            break st;
        }
        assert!(Instant::now() < deadline, "agent did not exit after update");
        thread::sleep(Duration::from_millis(100));
    };
    assert!(status.success(), "{status}");
}

/// Verifies the agent stays running after script edits when `-RestartOnChange` is omitted.
#[test]
fn without_restart_on_change_agent_stays_running() {
    let Some(shell) = shell() else { return };
    let scratch = Scratch::new();
    let copy = scratch.path("agent.ps1");
    std::fs::copy(guest_script("agent.ps1"), &copy).unwrap();
    let mut agent = Agent::launch(shell, &copy, "");
    let cmd = format!("Add-Content -LiteralPath {} -Value '# updated'; 'done'", quote(&copy));
    assert_eq!(agent.ask(TOKEN, &cmd).trim(), "done");
    thread::sleep(Duration::from_secs(3));
    assert!(agent.child.try_wait().unwrap().is_none());
    assert_eq!(agent.ask(TOKEN, "'alive'").trim(), "alive");
}

#[test]
fn helper_scripts_clear_quit_file_and_bound_start_waits() {
    let stop = std::fs::read_to_string(guest_script("helper-stop.ps1")).unwrap();
    let stopped = stop.find("Stop-ViewerHelper $helperName 2000").expect("helper stop call");
    let cleared = stop
        .rfind("Remove-Item -LiteralPath 'C:\\ProgramData\\Guesthouse\\app-windows.quit'")
        .expect("quit cleanup");
    assert!(cleared > stopped, "quit marker must be removed after stopping helper");

    let start = std::fs::read_to_string(guest_script("helper-start.ps1")).unwrap();
    let clear_at = start
        .find("if ($helperName -eq 'app-windows') { Remove-Item -LiteralPath 'C:\\ProgramData\\Guesthouse\\app-windows.quit'")
        .unwrap();
    let task_start_at = start.find("Start-ViewerHelper -Name $helperName").unwrap();
    assert!(clear_at < task_start_at, "helper-start must remove app-windows.quit before starting the helper");
    assert!(start.contains("-Deadline $helperDeadline"), "helper-start must keep to the host's wait");
    let session_src = std::fs::read_to_string(guest_script("session.ps1")).unwrap();
    assert!(session_src.contains("if ((Get-HelperLeft $Deadline) -le $keptMs"), "missing deadline bound");
}

#[test]
fn helper_start_and_stop_scripts_parse_cleanly() {
    let Some(shell) = shell() else { return };
    for name in ["helper-stop.ps1", "helper-start.ps1", "clipboard-ask.ps1", "window-size-ask.ps1"] {
        let script = guest_script(name);
        let command = format!(
            "$errors = $null; [void][System.Management.Automation.Language.Parser]::ParseFile({}, [ref]$null, [ref]$errors); \
             if ($errors.Count -gt 0) {{ $errors | ForEach-Object {{ $_.Message }}; exit 1 }}; 'parsed'",
            quote(&script)
        );
        let said = crate::run(shell, &command);
        assert_eq!(said.last(), "parsed", "{name}: {said}");
        assert_eq!(said.code, Some(0), "{name}: {said}");
    }
}

/// A start names the helper and nothing else: Guesthouse's program is the helper. A guest whose
/// session's helper isn't that program, as one whose tools couldn't be brought up to date, says so
/// and starts nothing; one whose is starts it, opens the port only for the helpers the host reaches
/// itself, and takes away what hosts sent for the helpers before.
#[test]
fn a_helper_starts_only_where_the_program_is_the_session_s_helper() {
    let Some(shell) = shell() else { return };
    let scratch = Scratch::new();
    let program = scratch.path("Guesthouse");
    std::fs::create_dir_all(&program).unwrap();
    std::fs::write(program.join("guesthouse-guest.exe"), "program 1").unwrap();
    std::fs::write(
        program.join("session.ps1"),
        "function Start-ViewerHelper([string]$Name, [int]$Port, $Deadline, [switch]$Tell) { \"start $Name $Port $Deadline tell $Tell\" }",
    )
    .unwrap();
    for sent in ["clipboard.ps1", "app-windows.cs", "helper-proof.cs"] {
        std::fs::write(program.join(sent), "from before").unwrap();
    }
    let said = crate::run(
        shell,
        &format!(
            "$env:ProgramFiles = {folder}
            $helperDeadline = 'the deadline'
            $global:rules = @()
            function Get-NetFirewallRule($DisplayName, $ErrorAction) {{ $global:rules | Where-Object {{ $_ -like \"$DisplayName *\" }} }}
            function New-NetFirewallRule($DisplayName, $Direction, $Protocol, $LocalPort, $RemoteAddress, $Action) {{
                $global:rules += \"$DisplayName $LocalPort $RemoteAddress\"
            }}
            $global:runs = $null
            function Get-ItemProperty($LiteralPath, $Name, $ErrorAction) {{ if ($global:runs) {{ [pscustomobject]@{{ GuesthouseSession = $global:runs }} }} }}
            function Start-Helper([string]$Name) {{ $helperName = $Name; & {{ . {start} }} }}
            $program = [IO.Path]::Combine($env:ProgramFiles, 'Guesthouse')
            \"none: $(Start-Helper files)\"
            $global:runs = '\"{{0}}\"' -f (Join-Path $program 'guesthouse-session-0123456789ab.exe')
            \"before: $(Start-Helper files)\"
            \"left: $((Get-ChildItem -LiteralPath $program -Name | Sort-Object) -join ' ')\"
            $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $program 'guesthouse-guest.exe')).Hash.Substring(0, 12).ToLowerInvariant()
            $global:runs = '\"{{0}}\"' -f (Join-Path $program \"guesthouse-session-$hash.exe\")
            \"files: $(Start-Helper files)\"
            \"again: $(Start-Helper files)\"
            \"clipboard: $(Start-Helper clipboard)\"
            \"app windows: $(Start-Helper app-windows)\"
            \"window size: $(Start-Helper window-size)\"
            \"other: $(Start-Helper lean)\"
            \"rules: $($global:rules -join ', ')\"
            \"left: $((Get-ChildItem -LiteralPath $program -Name | Sort-Object) -join ' ')\"",
            folder = quote(scratch.path("").as_path()),
            start = quote(&guest_script("helper-start.ps1")),
        ),
    );
    assert_eq!(said.code, Some(0), "{said}");
    assert_eq!(
        said.lines(),
        [
            "none: not available: update Guesthouse Tools",
            "before: not available: update Guesthouse Tools",
            "left: app-windows.cs clipboard.ps1 guesthouse-guest.exe helper-proof.cs session.ps1",
            "files: start files 8767 the deadline tell True",
            "again: start files 8767 the deadline tell True",
            "clipboard: start clipboard 8766 the deadline tell False",
            "app windows: start app-windows 8769 the deadline tell True",
            "window size: start window-size 8768 the deadline tell False",
            "other: not started: no helper lean",
            "rules: gpupv-files 8767 10.0.2.2, gpupv-app-windows 8769 10.0.2.2",
            "left: guesthouse-guest.exe session.ps1",
        ],
        "{said}"
    );
}
