//! What a Windows guest takes its machine's clock for.
//!
//! Windows takes it for its local time unless it's told otherwise. On Guesthouse's own VMM it keeps UTC, so a guest
//! that isn't told is wrong by its time zone, and the time sync doesn't put that right at its first start. The guest
//! is told by its answer file, as on a Linux host. That is written when the machine starts and not when it's made, as
//! nobody knows until then which VMM runs it first. A machine stays with that one, so what the guest was told can't
//! be wrong for it later.

use crate::guest::ANSWER_FILE_PATH;
use crate::record::Record;
use guesthouse_hcs::guest_volume::GuestVolume;
use std::io::{self, ErrorKind};
use std::path::Path;

/// The first pass over a new Windows, which ends in a restart. The answer file has none without this.
const UTC: &str = r#"  <settings pass="specialize">
    <component name="Microsoft-Windows-Deployment" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <RunSynchronous>
        <RunSynchronousCommand wcm:action="add"><Order>1</Order><Path>reg add HKLM\SYSTEM\CurrentControlSet\Control\TimeZoneInformation /v RealTimeIsUniversal /t REG_DWORD /d 1 /f</Path></RunSynchronousCommand>
      </RunSynchronous>
    </component>
  </settings>
"#;
/// What it goes before.
const NEXT: &str = "  <settings pass=\"oobeSystem\">\n";
/// Far more than the answer file has. A longer one isn't Guesthouse's.
const MOST: u64 = 1 << 20;

/// Tells the guest on `disk` whether its machine's clock keeps UTC, while it isn't set up yet. From then on what is at
/// the answer file's place is the guest's own, and isn't even read. An answer file that Windows has begun with, or that
/// isn't Guesthouse's, is left as it is.
pub(super) fn tell(disk: &Path, windows: &GuestVolume, keeps_utc: bool) -> Result<(), String> {
    if Record::load(disk)?.installed {
        return Ok(());
    }
    put(windows, keeps_utc)
        .map_err(|error| format!("Windows couldn't be told what its machine's clock keeps: {error}"))
}

fn put(windows: &GuestVolume, keeps_utc: bool) -> io::Result<()> {
    let answers = match windows.read(ANSWER_FILE_PATH, MOST) {
        Ok(answers) => answers,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if answers.len() as u64 == MOST {
        return Ok(());
    }
    let Ok(answers) = String::from_utf8(answers) else { return Ok(()) };
    match with(&answers, keeps_utc) {
        Some(told) => windows.write(ANSWER_FILE_PATH, told),
        None => Ok(()),
    }
}

/// The answers with that in them or without it, if they change.
fn with(answers: &str, keeps_utc: bool) -> Option<String> {
    if !keeps_utc {
        // From a start on Guesthouse's own VMM in which no guest ran.
        return answers.contains(UTC).then(|| answers.replace(UTC, ""));
    }
    let (before, after) = answers.split_once(NEXT)?;
    (!answers.contains("pass=\"specialize\"")).then(|| [before, UTC, NEXT, after].concat())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest::answer_file;
    use std::fs;

    #[test]
    fn a_new_windows_is_told_of_the_clock_that_its_machine_has() {
        let root = std::env::temp_dir().join(format!("gh-clock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let file = root.join(ANSWER_FILE_PATH);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let windows = GuestVolume::open(&root).unwrap();
        let read = || fs::read_to_string(&file).unwrap();
        let disk = root.join("win.vhdx");
        let is_set_up = |installed| Record { installed, ..Record::default() }.save(&disk).unwrap();
        is_set_up(false);
        // No answer file, so none is made.
        tell(&disk, &windows, true).unwrap();
        assert!(!file.exists());

        let made = answer_file("me & you", "a <word>", "de-DE");
        fs::write(&file, &made).unwrap();
        // Hyper-V's machines have the answers as they were made.
        tell(&disk, &windows, false).unwrap();
        assert_eq!(read(), made);
        // Once, however often it's started.
        for _ in 0..2 {
            tell(&disk, &windows, true).unwrap();
            assert_eq!(read().replacen(UTC, "", 1), made);
            assert!(read().find(UTC).unwrap() < read().find(NEXT).unwrap());
        }
        // A Linux host's guests are told by the same command.
        let command = UTC.split("<Path>").nth(1).unwrap().split("</Path>").next().unwrap();
        assert!(include_str!("../../../../guest/windows/autounattend.xml").contains(command));
        // If no guest ran, Hyper-V may be the first after all.
        tell(&disk, &windows, false).unwrap();
        assert_eq!(read(), made);

        // Windows notes in the file what it's done with, and that stays.
        tell(&disk, &windows, true).unwrap();
        let begun = read().replace("pass=\"specialize\"", "pass=\"specialize\" wasPassProcessed=\"true\"");
        fs::write(&file, &begun).unwrap();
        for keeps_utc in [true, false] {
            tell(&disk, &windows, keeps_utc).unwrap();
            assert_eq!(read(), begun);
        }

        // Nothing at its place keeps one that is set up from starting.
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        for keeps_utc in [true, false] {
            assert!(tell(&disk, &windows, keeps_utc).unwrap_err().contains("clock"));
            is_set_up(true);
            tell(&disk, &windows, keeps_utc).unwrap();
            is_set_up(false);
        }
        drop(windows);
        fs::remove_dir_all(&root).unwrap();
    }
}
