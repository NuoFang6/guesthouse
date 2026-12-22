//! take-over-display.ps1 with the program itself, in Windows PowerShell, on a Windows without the
//! display driver: it asks Windows for the driver's device, finds none and says so at once, and no
//! display changes. Only on Windows, where CI runs it; guest/scripts has the script's own tests.
#![cfg(windows)]

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn without_the_driver_it_says_so_and_changes_nothing() {
    let folder = std::env::temp_dir().join(format!("guesthouse-take-over-test-{}", std::process::id()));
    std::fs::create_dir_all(folder.join("Guesthouse")).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_guesthouse-guest"), folder.join(r"Guesthouse\guesthouse-guest.exe"))
        .unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(r"..\..\drivers\windows-display\setup\take-over-display.ps1");
    let begun = Instant::now();
    let done = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command"])
        .arg(format!("$env:ProgramFiles = '{}'\n& '{}' 1280 720 60", folder.display(), script.display()))
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&folder);
    let said = String::from_utf8_lossy(&done.stdout).into_owned();
    assert!(done.stderr.is_empty(), "{said}\n{}", String::from_utf8_lossy(&done.stderr));
    let (time, what) = said.trim().split_once(' ').unwrap_or_default();
    assert_eq!(what, "our display's device is none, leaving things as they are", "{said}");
    assert_eq!(time.len(), "2026-12-11T20:42:56".len(), "{said}");
    assert!(begun.elapsed() < Duration::from_secs(25), "it waited for a monitor: {:?}", begun.elapsed());
}
