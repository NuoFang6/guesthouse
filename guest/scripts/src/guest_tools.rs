//! guest-tools.ps1, which puts Guesthouse's own part into a guest and keeps it up to date, and the
//! hand-over it starts, run for real in a folder of the test's with a Windows that is only told of
//! ([`stand_in`]). A story is what a guest goes through, one step after another.

use crate::{Said, Scratch, guest_script, quote, run, shell};
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

mod handover;
mod setup_tools;
mod stand_in;

/// The files a start sends. The program comes first.
const FIRST: [(&str, &str); 6] = [
    ("guesthouse-guest.exe", "program 1"),
    (
        "session.ps1",
        "function Send-SessionRequest([string]$Request) { Add-Did \"asked the helpers to $Request\" }",
    ),
    ("helper-link.ps1", "the link"),
    ("console.ps1", "the console's work"),
    ("handover.ps1", "the hand-over"),
    ("uninstall.ps1", "the uninstaller"),
];

/// What a guest has when a story begins, but for its files.
#[derive(Clone, Copy, Default)]
struct Guest {
    /// The service runs, with the copy of the program that is in the folder.
    service: bool,
    /// The `gpupv-agent` task runs: its program and its arguments.
    task: Option<(&'static str, &'static str)>,
    /// The version the entry in Settings > Apps says.
    entry_version: Option<&'static str>,
    /// The version of the host that starts it.
    host_version: Option<&'static str>,
}

enum Step<'a> {
    Start(&'a [(&'static str, &'static str)]),
    HandOver,
}

/// The folders of one guest, whose files last from one run to the next.
struct Tools(Scratch);

impl Tools {
    fn new() -> Self {
        let scratch = Scratch::new();
        fs::create_dir_all(scratch.path("ProgramData")).unwrap();
        fs::create_dir_all(scratch.path("Program Files")).unwrap();
        Self(scratch)
    }

    /// A guest whose service runs the copy of `program`, the way a start of 0.20.0 to 0.22.0 left it.
    fn of_0_22(program: &str) -> Self {
        let tools = Self::new();
        let folder = tools.program();
        fs::create_dir_all(&folder).unwrap();
        for (name, body) in FIRST.iter().skip(1) {
            fs::write(folder.join(name), body).unwrap();
        }
        fs::write(folder.join("guesthouse-guest.exe"), program).unwrap();
        fs::write(folder.join("agent.ps1"), "the agent as a script").unwrap();
        fs::write(folder.join("guesthouse-agent-000000000000.exe"), program).unwrap();
        fs::write(folder.join("guesthouse-session-000000000000.exe"), program).unwrap();
        tools
    }

    fn program(&self) -> PathBuf {
        self.0.path("Program Files").join("Guesthouse")
    }

    fn run(&self, guest: &Guest, files: &[(&'static str, &'static str)]) -> Said {
        self.story(guest, &[Step::Start(files)])
    }

    fn story(&self, guest: &Guest, steps: &[Step]) -> Said {
        let mut script = format!(
            "$env:ProgramFiles = {}\n$env:ProgramData = {}\n$guestTools = {}\n$handover = {}\n{}\n",
            quote(&self.0.path("Program Files")),
            quote(&self.0.path("ProgramData")),
            quote(&guest_script("guest-tools.ps1")),
            quote(&guest_script("handover.ps1")),
            stand_in::WINDOWS,
        );
        if let Some(version) = guest.entry_version {
            let key = r"HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\GuesthouseGuestTools";
            writeln!(script, "$global:registry['{key}'] = @{{ DisplayVersion = '{version}' }}").unwrap();
        }
        if guest.service {
            let copies = made(self, "guesthouse-agent");
            let copy = quote(&self.program().join(&copies[0]));
            writeln!(script, "[void](New-Service 'GuesthouseAgent' ('\"{{0}}\" \"{{1}}\"' -f {copy}, $env:ProgramData) -StartupType Automatic)").unwrap();
            writeln!(script, "Start-Service 'GuesthouseAgent'").unwrap();
            let helpers = made(self, "guesthouse-session");
            if let Some(helper) = helpers.first() {
                let helper = quote(&self.program().join(helper));
                let key = r"HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Run";
                writeln!(
                    script,
                    "$global:registry['{key}'] = @{{ GuesthouseSession = '\"' + {helper} + '\"' }}"
                )
                .unwrap();
            }
        }
        if let Some((program, arguments)) = guest.task {
            let fill = |text: &str| text.replace("PROGRAM", &self.program().display().to_string());
            let program = quote(&PathBuf::from(fill(program)));
            let arguments = quote(&PathBuf::from(fill(arguments)));
            writeln!(script, "[void](Register-ScheduledTask 'gpupv-agent' (New-ScheduledTaskAction {program} {arguments}))\nStart-ScheduledTask 'gpupv-agent'").unwrap();
        }
        script.push_str("$global:did.Clear()\n");
        for step in steps {
            match step {
                Step::Start(files) => {
                    script.push_str("Invoke-Start @{\n");
                    for (name, body) in *files {
                        let body = body.replace('\'', "''");
                        writeln!(script, "'{name}' = [Text.Encoding]::UTF8.GetBytes('{body}')").unwrap();
                    }
                    writeln!(script, "}} '{}'", guest.host_version.unwrap_or("9.9.9")).unwrap();
                }
                Step::HandOver => script.push_str("Invoke-Handover\n"),
            }
        }
        let said = run(shell().unwrap(), &script);
        assert_eq!(said.code, Some(0), "{said}");
        assert!(said.stderr.trim().is_empty(), "{said}");
        said
    }
}

/// The copies of the program for one part of it, by name.
fn made(tools: &Tools, part: &str) -> Vec<String> {
    let names = crate::names(&tools.program());
    names.into_iter().filter(|name| name.starts_with(&format!("{part}-"))).collect()
}

/// The lines of one kind that one step of a story wrote, the first step being 0.
fn told<'a>(said: &'a Said, step: usize, kind: &str) -> Vec<&'a str> {
    let lines = said.lines();
    let mut steps = lines.split(|line| line.starts_with("== "));
    let step = steps.nth(step + 1).unwrap_or_else(|| panic!("no step {step}: {said}"));
    step.iter().filter_map(|line| line.strip_prefix(kind)?.strip_prefix(": ")).collect()
}

fn answer(said: &Said) -> &str {
    told(said, 0, "answer")[0]
}

fn did(said: &Said) -> Vec<&str> {
    told(said, 0, "did")
}

/// A guest's first tools, as Guesthouse Tools' setup puts them in: the service starts with Windows, and
/// nothing is handed over.
#[test]
fn a_new_guest_gets_the_program_and_its_service() {
    if shell().is_none() {
        return;
    }
    let tools = Tools::new();
    let said = tools.run(&Guest::default(), &FIRST);
    assert!(answer(&said).starts_with("tools installed; the session helper is new (agent "), "{said}");
    let copy = &made(&tools, "guesthouse-agent")[0];
    assert_eq!(told(&said, 0, "service"), [format!("GuesthouseAgent {copy} Automatic Stopped")], "{said}");
    let mut files: Vec<&str> = FIRST.iter().map(|(name, _)| *name).collect();
    let helper = &made(&tools, "guesthouse-session")[0];
    files.extend([copy.as_str(), helper.as_str()]);
    files.sort_unstable();
    let mut have = told(&said, 0, "file");
    have.sort_unstable();
    assert_eq!(have, files, "{said}");
    assert!(told(&said, 0, "task").is_empty(), "{said}");
    // The next start has nothing to do.
    let said = tools.run(&Guest { service: true, ..Guest::default() }, &FIRST);
    assert!(answer(&said).starts_with("tools current"), "{said}");
}
