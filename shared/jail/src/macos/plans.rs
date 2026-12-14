//! The plans of the Mac's helpers that are known in full.

use super::{Access, Place, Plan, Rule};
use std::path::Path;

/// The keeper of the graphics process: it binds its socket before it goes in, and after that it
/// only accepts on that socket, passes on the descriptors it holds, looks whether QEMU's socket has
/// closed, and at its end removes its own socket file. Of all that only the removal needs a rule.
/// `socket` should be the spelling [`super::resolve`] gives, and the keeper should remove it by
/// that spelling: a link on the way, as `/var` or `/tmp` is, would need reading.
pub fn keeper(socket: &Path) -> Plan {
    Plan { rules: vec![Rule::allow(Access::Unlink, Place::Exactly(socket.to_owned()))], ..Plan::nothing() }
}

/// How a folder helper shares its folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Folder {
    /// The guest may read.
    ReadOnly,
    /// The guest may also write, make and remove files and folders below the folder, not the folder
    /// itself, and change no metadata.
    Writable,
    /// As [`Folder::Writable`], and the guest may also change modes and times below the folder, as a
    /// project's build does: macOS checks `futimens` against every kind of writing.
    Project,
}

/// `guesthouse-fsd`'s profile, rule for rule, for the folder at `root`: no network, no programs,
/// no services, nothing outside the folder, and never a file's access control list, flags, owner,
/// extended attributes or set-id bits.
pub fn folder(root: &Path, mode: Folder) -> Plan {
    let root = root.to_owned();
    let mut rules = vec![Rule::allow(Access::Read, Place::Under(root.clone()))];
    if mode != Folder::ReadOnly {
        rules.push(Rule::allow(Access::Change, Place::Below(root.clone())));
    }
    if mode == Folder::Project {
        rules.push(Rule::allow(Access::AnyWrite, Place::Below(root)));
    }
    rules.push(Rule::deny(Access::Metadata, Place::Anywhere));
    Plan { rules, ..Plan::nothing() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BELOW: &str = "(require-all (subpath (param \"PATH0\")) (require-not (literal (param \"PATH0\"))))";

    /// What `fsd-sandbox.h` says once its two `if`s are decided, as WRITE and METADATA decide them.
    fn fsd(write: bool, metadata: bool) -> String {
        let mut text = String::from(
            "(version 1)\n(deny default)\n(allow file-read-data file-read-metadata (subpath (param \"PATH0\")))\n",
        );
        if write {
            text += &format!("(allow file-write-data file-write-create file-write-unlink {BELOW})\n");
        }
        if metadata {
            text += &format!("(allow file-write* {BELOW})\n");
        }
        text + "(deny file-write-acl file-write-flags file-write-owner file-write-xattr file-write-setugid)\n"
    }

    #[test]
    fn the_folder_helper_s_three_modes_are_fsd_s_profile() {
        let root = Path::new("/Users/someone/Shared");
        assert_eq!(folder(root, Folder::ReadOnly).profile().text, fsd(false, false));
        assert_eq!(folder(root, Folder::Writable).profile().text, fsd(true, false));
        assert_eq!(folder(root, Folder::Project).profile().text, fsd(true, true));
        let profile = folder(root, Folder::Project).profile();
        assert_eq!(profile.parameters, [("PATH0".to_owned(), root.as_os_str().as_encoded_bytes().to_vec())]);
    }

    #[test]
    fn the_keeper_may_remove_its_socket_and_nothing_else() {
        let profile = keeper(Path::new("/private/tmp/run/host.keep")).profile();
        assert_eq!(
            profile.text,
            "(version 1)\n(deny default)\n(allow file-write-unlink (literal (param \"PATH0\")))\n"
        );
        assert_eq!(profile.parameters[0].1, b"/private/tmp/run/host.keep");
    }
}
