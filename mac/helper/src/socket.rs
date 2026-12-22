// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Sockets for one machine.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::Path;

/// Binds a socket in the place of any file there, one only this process's user may connect to,
/// whatever the folder's mode: QEMU's and the control socket both. A socket
/// takes its mode from the umask at the bind, so the mask is narrowed for the bind and the mode
/// set after: the socket is never open to others. The mask is the process's; a file another
/// thread makes meanwhile is made private too, never more open.
pub fn bind_private(path: &Path) -> io::Result<UnixListener> {
    let _ = fs::remove_file(path);
    // SAFETY: umask only swaps the process's mask, and the old one is put back.
    let before = unsafe { libc::umask(0o077) };
    let bound = UnixListener::bind(path);
    unsafe { libc::umask(before) };
    let listener = bound?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}
