// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! What a stick asks of the guest's start-time task: `GHRUN.TXT`, a short list of things to run
//! from the stick, each with a name, the script that does it and the line its result is said
//! under. The graphics driver is the first entry; the clipboard's two parts (`clipboard_parts`)
//! ride the same list after it rather than a stick of their own.
//!
//! ```text
//! # Guesthouse: what this machine's start-time task runs from this disk.
//! request 1764460800-update
//! run<TAB>graphics-driver<TAB>guesthouse-graphics-driver.ps1<TAB>guesthouse: graphics-driver
//! ```
//!
//! `request` names this request, so a guest whose task keeps state of its own (Linux's, which
//! remembers the last request it carried out) does it once even when the version is the same.
//! Windows' task keeps no state: the stick is new for each request, and a result already in
//! `GHSTAT.TXT` is what says an entry was done.

/// The list's name on the stick: 8.3, as the stick is FAT16 and the status file beside it is too.
pub const RUN_FILE: &str = "GHRUN.TXT";

/// Every line the guest's own scripts say begins so (`windows::marker::GUEST_SAYS`).
pub const GUEST_SAYS: &str = crate::install::windows::marker::GUEST_SAYS;

/// The longest name, file name and request the list takes, so the guest's checks stay simple.
const LONGEST_NAME: usize = 32;
const LONGEST_FILE: usize = 64;
const LONGEST_REQUEST: usize = 40;

/// One thing for the start-time task to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Lowercase letters, digits and dashes: `graphics-driver`.
    pub name: &'static str,
    /// The script on the stick that does it, a PowerShell file for Windows.
    pub file: &'static str,
}

impl Entry {
    /// The start of every line the entry's result is said in: `guesthouse: graphics-driver`. The
    /// task passes on only lines that begin so, so one entry cannot speak for another.
    pub fn result_line(&self) -> String {
        format!("{GUEST_SAYS}{}", self.name)
    }

    fn is_valid(&self) -> bool {
        is_word(self.name, LONGEST_NAME)
            && self.file.len() <= LONGEST_FILE
            && self.file.ends_with(".ps1")
            && self.file.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    }
}

/// The graphics driver: its package's setup program run by `windows_task::graphics_driver_script`.
pub const GRAPHICS_DRIVER: Entry = Entry { name: "graphics-driver", file: "guesthouse-graphics-driver.ps1" };

/// virtio-win's serial driver, which the clipboard's port needs (`clipboard_parts::scripts`).
pub const VIRTIO_SERIAL: Entry = Entry { name: "virtio-serial", file: "guesthouse-virtio-serial.ps1" };

/// The clipboard's helper, compiled and named in the Run key (`clipboard_parts::scripts`).
pub const CLIPBOARD_HELPER: Entry =
    Entry { name: "clipboard-helper", file: "guesthouse-clipboard-helper.ps1" };

/// The shared folder's Windows drive mapping (`share::windows_share_script`).
pub const SHARED_FOLDER: Entry = Entry { name: "shared-folder", file: "guesthouse-shared-folder.ps1" };

/// Lowercase letters, digits and dashes, not empty, not too long.
fn is_word(text: &str, longest: usize) -> bool {
    !text.is_empty()
        && text.len() <= longest
        && text.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Whether `request` can name a request: what `request_id` makes, and what the guest's checks take.
pub fn is_request(request: &str) -> bool {
    is_word(request, LONGEST_REQUEST)
}

/// A request's name: when it was made and what it is (`1764460800-update`).
pub fn request_id(unix_seconds: u64, action: &str) -> String {
    format!("{unix_seconds}-{action}")
}

/// The list's text. Lines end with CRLF, as Windows' tools write them; Linux's task reads only the
/// `request` line and drops the CR.
pub fn text(request: &str, entries: &[Entry]) -> Result<String, String> {
    if !is_request(request) {
        return Err(format!("{request:?} cannot name a request."));
    }
    let mut text = String::from("# Guesthouse: what this machine's start-time task runs from this disk.\r\n");
    text += &format!("request {request}\r\n");
    for entry in entries {
        if !entry.is_valid() {
            return Err(format!("{:?} cannot be run from the disk.", entry.name));
        }
        text += &format!("run\t{}\t{}\t{}\r\n", entry.name, entry.file, entry.result_line());
    }
    Ok(text)
}

#[cfg(test)]
mod tests;
