// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Keeps other programs from writing to an image this process uses. Windows does it itself: a file is opened
//! with what others may do meanwhile, and whoever wants more is refused, for as long as it is open.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

use crate::os::open_nofollow;

/// The last user of the image can take a moment to go, and a virus scanner to finish.
const LAST_USER_LEAVES: Duration = Duration::from_secs(2);
const LOOK_AGAIN: Duration = Duration::from_millis(50);

/// Opens the image or other file at `path` as `options` say, with nobody else to write to it or to remove it until it is
/// closed. Others may read it, but another VM doesn't start on one that is written to.
pub(crate) fn open_claimed(options: &mut OpenOptions, path: &Path) -> io::Result<File> {
    open_within(options, path, LAST_USER_LEAVES)
}

fn open_within(options: &mut OpenOptions, path: &Path, patience: Duration) -> io::Result<File> {
    let end = Instant::now() + patience;
    options.share_mode(FILE_SHARE_READ);
    loop {
        match open_nofollow(options, path) {
            Err(err) if err.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {}
            other => return other,
        }
        if Instant::now() >= end {
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                "the file is in use: another VM or program has it open. Stop that one first",
            ));
        }
        std::thread::sleep(LOOK_AGAIN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(path: &Path, write: bool) -> io::Result<File> {
        open_within(File::options().read(true).write(write), path, Duration::ZERO)
    }

    #[test]
    fn an_image_has_one_writer_or_any_number_of_readers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disk.raw");
        std::fs::write(&path, [0; 512]).unwrap();

        let writer = open(&path, true).unwrap();
        for write in [true, false] {
            assert_eq!(open(&path, write).unwrap_err().kind(), io::ErrorKind::ResourceBusy, "{write}");
        }
        assert!(File::options().write(true).open(&path).is_err(), "nor may another program write");
        assert!(std::fs::remove_file(&path).is_err());
        assert!(std::fs::read(&path).is_ok(), "a program that lets others write may look");
        drop(writer);

        let _one = open(&path, false).unwrap();
        let _other = open(&path, false).unwrap();
        assert_eq!(open(&path, true).unwrap_err().kind(), io::ErrorKind::ResourceBusy);
    }

    #[test]
    fn the_last_user_gets_a_moment_to_go() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disk.raw");
        std::fs::write(&path, [0; 512]).unwrap();
        let last = open(&path, true).unwrap();
        let leaving = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(last);
        });
        open_claimed(File::options().read(true).write(true), &path).unwrap();
        leaving.join().unwrap();
    }
}
