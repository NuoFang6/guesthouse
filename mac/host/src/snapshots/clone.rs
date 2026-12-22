// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! APFS clones, the only way a snapshot is made: a clone is instant and shares the file's blocks until
//! either side changes. There is no fallback to a copy, as a copy of a disk of a hundred gigabytes or
//! more would take that much room and a long while without anyone having chosen to. And what a clone
//! holds of its own, as the file's allocated size counts the blocks it shares too.

use std::ffi::CString;
use std::io;
use std::mem;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// A clone of `from` at `to`, which must not be there yet. `what` names the file for the sentence
/// that says why it could not be made: "Windows 11's disk".
pub fn clone_file(from: &Path, to: &Path, what: &str) -> Result<(), String> {
    let (source, target) = (c_path(from)?, c_path(to)?);
    // SAFETY: both are nul-terminated paths that outlive the call. No flags: a link is followed, so a
    // disk that is a symbolic link is cloned as what it points at.
    if unsafe { libc::clonefile(source.as_ptr(), target.as_ptr(), 0) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    Err(match error.raw_os_error() {
        Some(libc::ENOTSUP) => format!(
            "{what} is on a volume that can't make clones, so a snapshot of it would be a full copy of \
             all {}. Snapshots are taken only where they share space with the machine, on an APFS volume.",
            size_text(from)
        ),
        Some(libc::EXDEV) => format!(
            "{what} is on another volume than the machine's folder, where its snapshots are kept, so a \
             snapshot couldn't share space with it."
        ),
        _ => format!("Cannot clone {} to {}: {error}", from.display(), to.display()),
    })
}

/// A folder of clones of the regular files in `from` and the folders in it, at `to`, which must not
/// be there yet: the vTPM's state. Anything else (a link, a socket) is passed over. `what` names it
/// for the sentence that says why a clone could not be made.
pub fn clone_folder(from: &Path, to: &Path, what: &str) -> Result<(), String> {
    std::fs::create_dir(to).map_err(|e| format!("Cannot make {}: {e}", to.display()))?;
    let entries = std::fs::read_dir(from).map_err(|e| format!("Cannot read {}: {e}", from.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("Cannot read {}: {e}", from.display()))?;
        let kind = entry.file_type().map_err(|e| format!("Cannot read {}: {e}", entry.path().display()))?;
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        if kind.is_dir() {
            clone_folder(&source, &target, what)?;
        } else if kind.is_file() {
            clone_file(&source, &target, what)?;
        }
    }
    Ok(())
}

/// What the regular files in `folder` and the folders in it hold that nothing else shares, added
/// up; `None` where the volume doesn't say for one of them.
pub fn private_bytes_within(folder: &Path) -> Option<u64> {
    let mut sum = 0;
    for entry in std::fs::read_dir(folder).ok()?.flatten() {
        let kind = entry.file_type().ok()?;
        if kind.is_dir() {
            sum += private_bytes_within(&entry.path())?;
        } else if kind.is_file() {
            sum += private_bytes(&entry.path())?;
        }
    }
    Some(sum)
}

/// The bytes `path` holds that no other file shares with it, which deleting it would free: none
/// just after it is cloned, and more as one side or the other changes. `None` where the volume
/// doesn't say, as one without clones doesn't.
pub fn private_bytes(path: &Path) -> Option<u64> {
    /// What getattrlist writes for the attributes asked of it, in this order.
    #[repr(C)]
    struct Reply {
        length: u32,
        returned: libc::attribute_set_t,
        private_size: libc::off_t,
    }
    let path = c_path(path).ok()?;
    // SAFETY: both are plain old data, for which all zeros is a value.
    let (mut asked, mut reply): (libc::attrlist, Reply) = unsafe { (mem::zeroed(), mem::zeroed()) };
    asked.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    // Which were returned is asked too, as a volume that doesn't keep the private size leaves it out.
    asked.commonattr = libc::ATTR_CMN_RETURNED_ATTRS;
    // The extended common attributes are asked for in the fork group, as getattrlist(2) says.
    asked.forkattr = libc::ATTR_CMNEXT_PRIVATESIZE;
    let options = libc::FSOPT_ATTR_CMN_EXTENDED | libc::FSOPT_NOFOLLOW;
    // SAFETY: the path is nul-terminated, and the reply buffer is as large as the size passed.
    let done = unsafe {
        libc::getattrlist(
            path.as_ptr(),
            (&mut asked as *mut libc::attrlist).cast(),
            (&mut reply as *mut Reply).cast(),
            mem::size_of::<Reply>(),
            options,
        )
    };
    let given = reply.returned.forkattr & libc::ATTR_CMNEXT_PRIVATESIZE != 0;
    (done == 0 && given).then(|| u64::try_from(reply.private_size).unwrap_or(0))
}

/// The file's size in whole gigabytes, as the app says a disk's.
fn size_text(path: &Path) -> String {
    const GIB: u64 = 1 << 30;
    match std::fs::metadata(path) {
        Ok(found) => format!("{} GB", found.len().div_ceil(GIB)),
        Err(_) => "of it".to_owned(),
    }
}

fn c_path(path: &Path) -> Result<CString, String> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| format!("{} has a nul in its name", path.display()))
}
