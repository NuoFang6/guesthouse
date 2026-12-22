//! The scripts that start, stop and ask the viewer's helpers in the session, as the agent runs them.

use crate::{Scratch, guest_script, quote, shell};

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
