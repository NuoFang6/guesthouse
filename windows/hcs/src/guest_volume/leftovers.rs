//! The names of the new files that `GuestVolume` writes beside a guest's file, and the removal of one that a crash or a
//! power cut left there before it took the file's name.

use super::{Entry, GuestVolume, split};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

impl GuestVolume {
    /// Removes what was left of writing the file at `relative`. Nobody may be writing it now. The guest's own files stay:
    /// only a file goes, and only with a name exactly as [`new_name`] makes them for this one.
    pub fn remove_leftovers(&self, relative: impl AsRef<Path>) -> io::Result<()> {
        let relative = relative.as_ref();
        let (folder, name) = split(relative)?;
        let folder: PathBuf = folder.into_iter().collect();
        let there = match self.read_dir(&folder) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            there => there?,
        };
        for (found, entry) in there {
            if matches!(entry, Entry::File { .. }) && is_new_name(&found, name) {
                self.remove_file(folder.join(found))?;
            }
        }
        Ok(())
    }
}

/// A name for a new file beside `name` that nothing has.
pub(super) fn new_name(name: &OsStr) -> OsString {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    with(name, std::process::id(), stamp, NEXT.fetch_add(1, Ordering::Relaxed))
}

fn with(name: &OsStr, process: u32, stamp: u128, number: u64) -> OsString {
    let mut new = OsString::from(".");
    new.push(name);
    new.push(format!(".{process}-{stamp}-{number}.part"));
    new
}

/// Whether `found` is a name that [`new_name`] can have given for `name`.
fn is_new_name(found: &OsStr, name: &OsStr) -> bool {
    let numbers = || {
        let (_, last) = found.to_str()?.strip_suffix(".part")?.rsplit_once('.')?;
        let mut numbers = last.splitn(3, '-');
        Some((numbers.next()?.parse().ok()?, numbers.next()?.parse().ok()?, numbers.next()?.parse().ok()?))
    };
    // Made again from its numbers, so that nothing that only looks like it passes.
    numbers().is_some_and(|(process, stamp, number)| with(name, process, stamp, number) == found)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Scratch, junction};
    use super::*;
    use std::fs;
    use std::process::Command;

    const FILE: &str = r"Windows\Panther\unattend.xml";
    const CUT_OFF: &str = "GUESTHOUSE_TEST_CUT_OFF_IN";

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn what_a_write_leaves_that_ends_before_the_rename_is_removed() {
        if let Some(root) = std::env::var_os(CUT_OFF) {
            // This process ends with everything written and nothing renamed, and nothing gets to clear up.
            let _ = GuestVolume::open(Path::new(&root)).unwrap().replace(Path::new(FILE), None, |file| {
                io::Write::write_all(file, b"new")?;
                std::process::exit(7)
            });
            unreachable!();
        }
        let scratch = Scratch::new("cut-off");
        let volume = scratch.open();
        volume.write(FILE, "old").unwrap();
        let test =
            "guest_volume::leftovers::tests::what_a_write_leaves_that_ends_before_the_rename_is_removed";
        let cut = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test])
            .env(CUT_OFF, &scratch.volume)
            .output()
            .unwrap();
        assert_eq!(cut.status.code(), Some(7), "{}", String::from_utf8_lossy(&cut.stderr));
        let folder = scratch.volume.join(r"Windows\Panther");
        let left = names(&folder);
        assert_eq!(left.len(), 2, "{left:?}");
        assert_eq!(fs::read_to_string(folder.join(&left[0])).unwrap(), "new", "{left:?}");

        volume.remove_leftovers(FILE).unwrap();
        assert_eq!(names(&folder), ["unattend.xml"]);
        assert_eq!(volume.read(FILE, 10).unwrap(), b"old");
    }

    #[test]
    fn nothing_of_the_guests_own_is_removed_with_it() {
        let scratch = Scratch::new("leftovers");
        let volume = scratch.open();
        volume.remove_leftovers(FILE).unwrap();
        let folder = scratch.volume.join(r"Windows\Panther");
        fs::create_dir_all(&folder).unwrap();
        let guests = [
            "unattend.xml",
            "unattend.xml.1-2-3.part",
            ".unattend.xml.part",
            ".unattend.xml.1-2.part",
            ".unattend.xml.1-2-3-4.part",
            ".unattend.xml.1-2-x.part",
            ".unattend.xml.1-2-+3.part",
            ".unattend.xml.01-2-3.part",
            ".unattend.xml.4294967296-2-3.part",
            ".unattend.xml.1-2-3.part.txt",
            ".Unattend.xml.1-2-3.part",
            ".other.xml.1-2-3.part",
            ".unattend.xml.old.1-2-3.part",
        ];
        for name in guests {
            fs::write(folder.join(name), "the guest's").unwrap();
        }
        // Our name, but no file.
        fs::create_dir(folder.join(".unattend.xml.1-2-4.part")).unwrap();
        fs::write(scratch.host.join("kept"), "the host's").unwrap();
        junction(&folder.join(".unattend.xml.1-2-5.part"), &scratch.host);
        let before = names(&folder);
        fs::write(folder.join(".unattend.xml.1-2-9.part"), "ours").unwrap();
        assert_eq!(names(&folder).len(), before.len() + 1);

        volume.remove_leftovers(FILE).unwrap();
        assert_eq!(names(&folder), before);
        assert!(scratch.host.join("kept").exists());
    }

    #[test]
    fn a_folder_that_is_a_link_is_not_looked_into() {
        let scratch = Scratch::new("leftovers-link");
        fs::create_dir(scratch.volume.join("Windows")).unwrap();
        fs::write(scratch.host.join(".unattend.xml.1-2-3.part"), "the host's").unwrap();
        junction(&scratch.volume.join(r"Windows\Panther"), &scratch.host);
        assert!(scratch.open().remove_leftovers(FILE).is_err());
        assert_eq!(names(&scratch.host), [".unattend.xml.1-2-3.part"]);
    }
}
