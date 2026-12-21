// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Windows ends a line with CR LF, Linux and macOS with LF.

/// Text from a Windows guest, with the line ends the host uses.
pub fn to_linux_line_ends(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// Text for a Windows guest, which expects its own line ends. Every LF becomes CR LF, so a CR LF
/// already in the text is not told apart and gains a CR, as on the Linux host today.
pub fn to_windows_line_ends(text: &str) -> String {
    text.replace('\n', "\r\n")
}
