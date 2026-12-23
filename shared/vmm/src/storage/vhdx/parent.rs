// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Finds the disk another one is made on, as each of a machine's snapshots is.

use std::fs::File;
use std::io;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Arc;

use super::bits::{Guid, damaged};
use super::header::Headers;
use super::layout::Locator;
use super::medium::Medium;
use super::{Options, VhdxBackend, has_extension};
use crate::storage::{BlockFlushMode, share};

/// A machine shows up to 32 snapshots, and keeps deleted ones that others are made on.
const LONGEST_CHAIN: usize = 128;

/// Opens the disk that the one at `child` is made on, only to be read. `above` are the files of the disks that
/// are made on it, `child` the last of them, and `memory` is what they leave for tables.
pub(super) fn open(
    child: &Path,
    locator: &Locator,
    above: Vec<PathBuf>,
    memory: u64,
) -> io::Result<Arc<VhdxBackend>> {
    let refused = |why: String| {
        let what = format!("the disk {} is made on can't be used: {why}", child.display());
        io::Error::new(io::ErrorKind::InvalidData, what)
    };
    if above.len() > LONGEST_CHAIN {
        return Err(damaged(format!("more than {LONGEST_CHAIN} disks are made on each other")));
    }
    let mut why = Vec::new();
    for path in locator.paths.iter().filter_map(|path| place(child, path)) {
        // The first that is the right one is the only one opened with all that it is made on. Otherwise each
        // disk of a chain would have the rest of it opened once for each of its paths.
        match is_it(&path, locator.linkage) {
            // Disks get renamed, so the path from one to the other can lead back to where it started. One that
            // was never written to has the same data as the one it is made on.
            Ok(true) if above.contains(&real(&path)) => {
                why.push(format!("{} is made on itself", path.display()));
            }
            Ok(true) => {
                let options = Options {
                    serial: String::new(),
                    flush_mode: BlockFlushMode::None,
                    read_only: true,
                    above,
                    memory,
                };
                return match VhdxBackend::open(&path, options) {
                    Ok(parent) if parent.data_guid() == locator.linkage => Ok(Arc::new(parent)),
                    Ok(_) => Err(refused(format!("{} was written to just now", path.display()))),
                    Err(e) => Err(refused(format!("{}: {e}", path.display()))),
                };
            }
            Ok(false) => why.push(format!("{} was written to since", path.display())),
            Err(e) => why.push(format!("{}: {e}", path.display())),
        }
    }
    why.dedup();
    if why.is_empty() {
        why.push("it names no place on this computer".into());
    }
    Err(refused(why.join("; ")))
}

/// Whether the disk at `path` holds the data that `linkage` stands for.
fn is_it(path: &Path, linkage: Guid) -> io::Result<bool> {
    let file = share::open_claimed(File::options().read(true), path)?;
    Ok(Headers::read(&Medium::File(file))?.data_guid() == linkage)
}

/// The one path of a file that has many.
pub(super) fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

/// Where `path`, from the file of `child`, is. Only on a drive of this computer's or beside the child: a disk
/// from somebody else must not have this one sign in to a server.
fn place(child: &Path, path: &str) -> Option<PathBuf> {
    let path = Path::new(path);
    if !has_extension(path) {
        return None;
    }
    let mut parts = path.components();
    let first = parts.next()?;
    let Component::Prefix(prefix) = first else {
        let relative = parts
            .chain([first])
            .all(|part| matches!(part, Component::CurDir | Component::ParentDir | Component::Normal(_)));
        return relative.then(|| child.parent().unwrap_or(Path::new("")).join(path));
    };
    let local = match prefix.kind() {
        Prefix::Disk(_) | Prefix::VerbatimDisk(_) => true,
        Prefix::Verbatim(name) => name.to_str().is_some_and(|name| name.starts_with("Volume{")),
        _ => false,
    };
    (local && path.has_root()).then(|| path.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_has_an_end() {
        let locator = Locator { linkage: Guid::ZERO, paths: Vec::new() };
        for (count, wanted) in
            [(LONGEST_CHAIN, "it names no place"), (LONGEST_CHAIN + 1, "more than 128 disks")]
        {
            let above = (0..count).map(|number| format!(r"C:\\vm\\{number}.vhdx").into()).collect();
            let error = open(Path::new(r"C:\\vm\\disk.vhdx"), &locator, above, 0).err().unwrap().to_string();
            assert!(error.contains(wanted), "{error}");
        }
    }

    #[test]
    fn a_parent_is_looked_for_on_this_computer_only() {
        let child = Path::new(r"C:\vm\disk.vhdx");
        for (path, found) in [
            (r".\snapshots\1.vhdx", r"C:\vm\.\snapshots\1.vhdx"),
            (r"..\base.VHDX", r"C:\vm\..\base.VHDX"),
            ("base.avhdx", r"C:\vm\base.avhdx"),
            (r"C:\vm\base.vhdx", r"C:\vm\base.vhdx"),
            (r"\\?\C:\vm\base.vhdx", r"\\?\C:\vm\base.vhdx"),
            (
                r"\\?\Volume{50477093-dcbb-46c0-bbd4-9c8f17282909}\base.vhdx",
                r"\\?\Volume{50477093-dcbb-46c0-bbd4-9c8f17282909}\base.vhdx",
            ),
        ] {
            assert_eq!(place(child, path), Some(found.into()), "{path}");
        }
        for path in [
            r"\\server\share\base.vhdx",
            r"\\?\UNC\server\share\base.vhdx",
            r"\\.\PhysicalDrive0",
            r"\\.\pipe\base.vhdx",
            r"\\?\GLOBALROOT\Device\Mup\server\base.vhdx",
            r"\base.vhdx",
            "C:base.vhdx",
            r"C:\vm\secret.raw",
            "",
        ] {
            assert_eq!(place(child, path), None, "{path}");
        }
        assert_eq!(place(Path::new("disk.vhdx"), "base.vhdx"), Some("base.vhdx".into()));
    }
}
