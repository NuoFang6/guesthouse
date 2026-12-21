// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! A process can run for days. Read only the ends of its log for the failure notice.

use super::REASON_LIMIT;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const WINDOW: u64 = 64 * 1024;

pub(super) fn first(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    File::open(path).ok()?.take(WINDOW).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(line.chars().take(REASON_LIMIT).collect())
}

/// Only consider output since adoption, or the new file if it has shrunk.
pub(super) fn last(path: &Path, since: u64, skip: Option<&str>, prefix: &str) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let end = file.metadata().ok()?.len();
    let since = if since > end { 0 } else { since };
    // Include the preceding byte so a line exactly WINDOW bytes long still counts.
    let start = since.max(end.saturating_sub(WINDOW + 1));
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(end - start).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    // Never interpret the middle of a long line as a new diagnostic.
    let text = if start > since { text.split_once('\n')?.1 } else { &text };
    let line = text
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty() && !skip.is_some_and(|s| line.starts_with(s)))?;
    Some(line.trim_start_matches(prefix).chars().take(REASON_LIMIT).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn a_partial_line_at_the_tail_boundary_is_never_a_new_message() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().set_len(WINDOW * 4).unwrap();
        file.seek(SeekFrom::End(0)).unwrap();
        writeln!(file, "fatal error").unwrap();
        assert_eq!(last(file.path(), 0, None, ""), None);
        writeln!(file, "rmhost: display closed\n\n").unwrap();
        assert_eq!(last(file.path(), 0, None, "rmhost: ").as_deref(), Some("display closed"));
        let before = file.as_file().metadata().unwrap().len();
        assert_eq!(last(file.path(), before, None, ""), None);
        std::fs::write(file.path(), "new file").unwrap();
        assert_eq!(last(file.path(), before, None, "").as_deref(), Some("new file"));
    }
}
