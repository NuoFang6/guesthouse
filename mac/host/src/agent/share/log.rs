// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Follow rmhost's open log across writes and across agent adoption. Its stdout
//! and stderr share a file. A write needn't end on a line or character boundary.

use crate::remote::{self, LogEvent};
use crate::watch::Watch;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::Path;
use std::time::Duration;

const BLOCK: usize = 16 * 1024;
// Leave room for rmhost's JSON list of trusted devices. Drop a longer line
// through the newline, so its tail can never become an event of its own.
const MAX_LINE: usize = 1024 * 1024;
const RETRY: Duration = Duration::from_millis(200);
// Notice a superseded generation even when its log will never grow again.
const RECHECK: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct Log {
    source: Option<Source>,
    offset: u64,
    partial: Vec<u8>,
    skipping: bool,
}

struct Source {
    file: File,
    identity: (u64, u64),
    watch: Option<Watch>,
}

impl Log {
    pub(super) fn read(&mut self, path: &Path, mut on_event: impl FnMut(LogEvent)) -> io::Result<()> {
        let mut meta = fs::metadata(path)?;
        if self.source.as_ref().is_none_or(|s| s.identity != (meta.dev(), meta.ino())) {
            let file = File::open(path)?;
            // Arm before sampling length. Writes during the read wake the next wait.
            let watch = Watch::changes(&file).ok();
            meta = file.metadata()?;
            let source = Source { file, identity: (meta.dev(), meta.ino()), watch };
            *self = Self { source: Some(source), ..Self::default() };
        }
        if meta.len() < self.offset {
            self.offset = 0;
            self.partial.clear();
            self.skipping = false;
        }
        // Stop at this snapshot even if rmhost is printing continuously.
        let mut block = [0; BLOCK];
        while self.offset < meta.len() {
            let count = (meta.len() - self.offset).min(BLOCK as u64) as usize;
            let file = &self.source.as_ref().unwrap().file;
            let n = file.read_at(&mut block[..count], self.offset)?;
            if n == 0 {
                break;
            }
            self.offset += n as u64;
            for piece in block[..n].split_inclusive(|&byte| byte == b'\n') {
                self.skipping |= self.partial.len() + piece.len() > MAX_LINE;
                if !self.skipping {
                    self.partial.extend_from_slice(piece);
                }
                if piece.ends_with(b"\n") {
                    if !self.skipping
                        && let Ok(line) = str::from_utf8(&self.partial)
                        && let Some(event) = remote::parse_line(line)
                    {
                        on_event(event);
                    }
                    self.partial.clear();
                    self.skipping = false;
                }
            }
        }
        Ok(())
    }

    pub(super) fn wait(&self, left: Duration) {
        if let Some(watch) = self.source.as_ref().and_then(|s| s.watch.as_ref())
            && watch.wait(left.min(RECHECK)).is_ok()
        {
            return;
        }
        std::thread::sleep(left.min(RETRY));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn only_complete_new_lines_are_delivered_after_adoption() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let mut log = Log::default();
        let mut seen = Vec::new();
        file.write_all(b"rmhost: viewer left\nrmhost: viewer \"M\xc3").unwrap();
        log.read(file.path(), |e| seen.push(e)).unwrap();
        assert_eq!(seen, [LogEvent::ViewerLeft]);
        log.read(file.path(), |_| panic!("duplicate event")).unwrap();
        file.write_all(b"\xa4rz\" 640x480\r\n").unwrap();
        log.read(file.path(), |e| seen.push(e)).unwrap();
        assert_eq!(seen, [LogEvent::ViewerLeft, LogEvent::Viewer("März".into())]);
    }

    #[test]
    fn truncation_and_replacement_discard_old_fragments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        let mut log = Log::default();
        fs::write(&path, "rmhost: viewer left\nrmhost: viewer ").unwrap();
        log.read(&path, |_| {}).unwrap();
        fs::write(&path, "rmhost: viewer left\n").unwrap();
        let mut seen = Vec::new();
        log.read(&path, |e| seen.push(e)).unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, "rmhost: viewer left\n").unwrap();
        log.read(&path, |e| seen.push(e)).unwrap();
        assert_eq!(seen, [LogEvent::ViewerLeft, LogEvent::ViewerLeft]);
    }

    #[test]
    fn long_or_invalid_lines_do_not_hide_the_next_event() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&vec![b'x'; MAX_LINE + 1]).unwrap();
        let mut log = Log::default();
        log.read(file.path(), |_| panic!("fragment")).unwrap();
        file.write_all(b"rmhost: viewer left\n\xff\nrmhost: viewer left\n").unwrap();
        let mut seen = Vec::new();
        log.read(file.path(), |e| seen.push(e)).unwrap();
        assert_eq!(seen, [LogEvent::ViewerLeft]);
    }
}
