// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The run folder on Windows, where the owner and the access list say who may do what in it.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use windows_sys::Win32::Foundation::{GENERIC_ALL, GENERIC_WRITE};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DELETE_CHILD,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_WRITE_ATTRIBUTES,
    FILE_WRITE_EA, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
};

use crate::os::security::{
    ADMINISTRATORS, CREATOR_OWNER, Descriptor, OWNER_RIGHTS, SYSTEM, access_of, create_folder, own_user,
};

#[cfg(test)]
mod tests;

/// Each of these lets somebody put something in our files' place, or give themselves the right to.
const CHANGES: u32 = GENERIC_ALL
    | GENERIC_WRITE
    | FILE_ADD_FILE
    | FILE_ADD_SUBDIRECTORY
    | FILE_DELETE_CHILD
    | FILE_WRITE_ATTRIBUTES
    | FILE_WRITE_EA
    | DELETE
    | WRITE_DAC
    | WRITE_OWNER;

/// The folders above are not looked at. Whoever may rename one of them could put another in its place, so they
/// are taken to be the user's own, as the ones the app makes under the user's profile are. On a second drive
/// Windows lets everybody who signed in rename folders, and to refuse those would refuse most people's. The
/// PID file helps there: while it is open, Windows renames none of the folders it is in.
pub(super) fn validate_or_create(run_dir: &Path) -> Result<(), String> {
    let user = own_user().map_err(|e| format!("find out which user this is: {e}"))?;
    let failed = |what: &str, e: io::Error| format!("{what} run_dir {}: {e}", run_dir.display());
    let folder = match open_itself(run_dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => {
            match create(run_dir, &user) {
                // Another VMM was quicker. Its folder is looked at like any that was there.
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                made => made.map_err(|e| failed("create", e))?,
            }
            open_itself(run_dir)
        }
        opened => opened,
    };
    check(&folder.map_err(|e| failed("open", e))?, &user)
        .map_err(|e| format!("run_dir {} {e}", run_dir.display()))
}

/// Open the folder, or the link in its place, to look at it.
fn open_itself(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL);
    options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    options.open(path)
}

/// For the user, Windows and its administrators, like the folders of a user's profile, and whatever the
/// folder above lets others do. All in it inherits this.
fn create(path: &Path, user: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let access = format!("O:{user}D:P(A;OICI;FA;;;{user})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
    create_folder(path, &Descriptor::from_text(&access)?)
}

fn check(folder: &File, user: &str) -> Result<(), String> {
    let meta = folder.metadata().map_err(|e| format!("can't be looked at: {e}"))?;
    // A junction is one of these too.
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err("must not be a link or a junction".to_string());
    }
    if !meta.is_dir() {
        return Err("is not a directory".to_string());
    }
    let access = access_of(folder).map_err(|e| format!("doesn't say who may open it: {e}"))?;
    let ours = |who: &str| [user, SYSTEM, ADMINISTRATORS].contains(&who);
    if !ours(&access.owner) {
        return Err(format!("belongs to another user, {}", access.owner));
    }
    // These two stand for the owner, and for us, who make what is in it.
    let trusted = |who: &str| ours(who) || [CREATOR_OWNER, OWNER_RIGHTS].contains(&who);
    match access.allowed.iter().find(|entry| entry.what & CHANGES != 0 && !trusted(&entry.who)) {
        Some(entry) => {
            Err(format!("can be changed by others: {} has the rights {:#x}", entry.who, entry.what))
        }
        None => Ok(()),
    }
}
