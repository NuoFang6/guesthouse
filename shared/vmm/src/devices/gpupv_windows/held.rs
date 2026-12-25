// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Records of work that a guest program's process held back in place of giving it to the card.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use guesthouse_gpupv::ProgramId;

/// Of one run of the VMM. The guest decides how much there is to record.
const MOST_FILES: u32 = 20_000;
const MOST_BYTES: u64 = 4 << 30;

pub struct Records {
    folder: PathBuf,
    /// Files and bytes so far.
    written: Mutex<(u32, u64)>,
}

impl Records {
    /// The folder has to be there.
    pub fn new(folder: &Path) -> io::Result<Self> {
        if !folder.metadata()?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(Self { folder: folder.to_owned(), written: Mutex::default() })
    }

    /// Writes one to a file of its own, whose name says when it came. No file is ever written over.
    pub fn add(&self, program: ProgramId, record: &[u8]) -> io::Result<()> {
        let mut written = self.written.lock().unwrap_or_else(|e| e.into_inner());
        let (files, bytes) = *written;
        let bytes = bytes + record.len() as u64;
        if files >= MOST_FILES || bytes > MOST_BYTES {
            return Err(io::Error::other("there are too many records"));
        }
        *written = (files + 1, bytes);
        let name = format!("work-{files:05}-program-{:x}.bin", program.0);
        OpenOptions::new().write(true).create_new(true).open(self.folder.join(name))?.write_all(record)
    }
}
