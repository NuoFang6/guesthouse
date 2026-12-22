//! session.ps1 with the program itself, in Windows PowerShell, on a Windows with no service of
//! Guesthouse's: what it says has to come back through the program whole and in time. Only on Windows,
//! where CI runs it; guest/scripts has the script's own tests.
#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn quoted(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "''"))
}

/// Guesthouse's two folders, somewhere of the test's.
struct Folders(PathBuf);

impl Folders {
    fn new(name: &str) -> Self {
        let folder =
            std::env::temp_dir().join(format!("guesthouse-session-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(folder.join(r"pf\Guesthouse")).unwrap();
        std::fs::create_dir_all(folder.join(r"pd\Guesthouse")).unwrap();
        let program = folder.join(r"pf\Guesthouse\guesthouse-guest.exe");
        std::fs::copy(env!("CARGO_BIN_EXE_guesthouse-guest"), program).unwrap();
        Self(folder)
    }

    fn run(&self, script: &str) -> Vec<String> {
        let client = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\session.ps1");
        let command = format!(
            "$ErrorActionPreference = 'Stop'\n$env:ProgramFiles = {}\n$env:ProgramData = {}\n. {}\n{script}",
            quoted(&self.0.join("pf")),
            quoted(&self.0.join("pd")),
            quoted(&client)
        );
        let done = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &command])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&done.stdout).into_owned();
        assert!(done.stderr.is_empty(), "{said}\n{}", String::from_utf8_lossy(&done.stderr));
        said.lines().map(|line| line.trim_end().to_owned()).filter(|line| !line.is_empty()).collect()
    }
}

impl Drop for Folders {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn with_no_service_everything_says_so_at_once() {
    let folders = Folders::new("none");
    let begun = Instant::now();
    let said = folders.run(
        "$r = Invoke-SessionCommand (\"'a' `\"b`\"`n\" + ('x' * 100000)) -Seconds 600\n\"$($r.Ran) $($r.Nobody) $($r.Trouble)\"\n\
         $r = Invoke-SessionScript -File 'C:\\Program Files\\Guesthouse\\display.ps1' -Seconds 600\n$r.Trouble\n\
         \"user [$(Get-SessionUser)]\"\n\
         $helperDeadline = New-HelperDeadline 60\nStop-ViewerHelper clipboard 2000 $helperDeadline\n\
         Start-ViewerHelper -Name clipboard -Port 8766 -Deadline $helperDeadline -Tell",
    );
    let none = "the service didn't answer";
    let start = format!("not started: {none}");
    assert_eq!(said, [&format!("False False {none}"), none, "user []", &start]);
    assert!(begun.elapsed() < Duration::from_secs(60), "{:?}", begun.elapsed());
}

/// A key a helper was started with is gone once it is stopped, whether the service is there or not.
#[test]
fn a_stop_takes_the_key_and_a_request_it_does_not_know_is_refused() {
    let folders = Folders::new("key");
    let keys = folders.0.join(r"pd\Guesthouse\keys");
    std::fs::create_dir_all(&keys).unwrap();
    std::fs::write(keys.join("files.key"), "00aa").unwrap();
    let said = folders.run(
        "Get-ViewerHelperKey files\nStop-ViewerHelper files\n\"left [$(Get-ViewerHelperKey files)]\"\n\
         Start-ViewerHelper -Name '..\\files' -Port 8767",
    );
    assert_eq!(
        said,
        [
            "00aa",
            "left []",
            "not started: guesthouse-guest.exe doesn't know this (64): update Guesthouse Tools"
        ]
    );
    assert!(!keys.join("files.key").exists());
}
