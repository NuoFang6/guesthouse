// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Turning a URL into a path in the shared folder, and refusing any that leads out of it. Links count:
//! a path is judged by where it really goes, even if what it points at doesn't exist yet. The file
//! system is only ever touched through `anchored`, so this is a filter and not what keeps a path inside.

use crate::anchored::Root;
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

/// Past this many links in one path, it's a loop.
const MOST_LINKS: u32 = 40;

pub struct Folder {
    root: PathBuf,
    pub files: Root,
}

impl Folder {
    pub fn new(root: &Path) -> io::Result<Self> {
        let root = fs::canonicalize(root)?;
        Ok(Self { files: Root::new(&root)?, root })
    }

    pub fn selected(root: &Path, device: u64, inode: u64) -> io::Result<Self> {
        let mut files = Root::new(root)?;
        let opened = rustix::fs::fstat(&files.handle)?;
        if opened.st_dev as u64 != device || opened.st_ino != inode {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        files.strict = true;
        Ok(Self { files, root: root.into() })
    }

    pub fn is_root(&self, path: &Path) -> bool {
        path.as_os_str().is_empty()
    }

    fn holds(&self, path: &Path) -> bool {
        path.starts_with(&self.root)
    }

    /// The path of a URL from the folder's root, or `None` if it leads out of the folder.
    pub fn path_of(&self, target: &str) -> Option<PathBuf> {
        self.checked_paths(target).map(|(path, _)| path)
    }

    fn checked_paths(&self, target: &str) -> Option<(PathBuf, PathBuf)> {
        if raw_url_path(target).windows(3).any(|bytes| bytes.eq_ignore_ascii_case(b"%2f")) {
            return None;
        }
        let url = url_path(target);
        let mut path = PathBuf::new();
        for part in url.split(|byte| *byte == b'/').filter(|part| !matches!(*part, b"" | b".")) {
            if part == b".." || part.contains(&0) || part.contains(&b'\\') {
                return None;
            }
            path.push(OsStr::from_bytes(part));
        }
        // A virtual drive never follows links, even for metadata or as a path filter.
        if self.files.strict {
            return Some((path.clone(), path));
        }
        let Some(name) = path.file_name() else { return Some((path, PathBuf::new())) };
        let parent = real_path_from(self.root.clone(), path.parent()?)?;
        if !self.holds(&parent) {
            return None;
        }
        let entry = parent.strip_prefix(&self.root).ok()?.join(name);
        let real = real_path_from(parent, Path::new(name))?;
        Some((entry, real.strip_prefix(&self.root).ok()?.to_owned()))
    }

    /// Whether every link at or under `from` still leads inside the folder once it is at `to`, as a link
    /// keeps its words and a relative one means something else at another depth. One that already led
    /// out from where it was may go where it leads to the same place.
    pub fn links_stay_inside(&self, from: &Path, to: &Path, links: &[(PathBuf, PathBuf)]) -> bool {
        if self.files.strict {
            return links.is_empty();
        }
        let at = |base: &Path, place: &Path| {
            let base = self.root.join(base);
            if place.as_os_str().is_empty() { base } else { base.join(place) }
        };
        links.iter().all(|(place, text)| {
            let seen_from = |link: PathBuf| real_path(&link.parent()?.join(text));
            let now = seen_from(at(to, place));
            now.as_ref().is_some_and(|real| self.holds(real))
                || (now.is_some() && now == seen_from(at(from, place)))
        })
    }

    /// Where a URL really leads, for what follows links. An absolute link means nothing to `anchored`,
    /// which treats the folder as the root of everything, so it gets the path with its links undone.
    pub fn followed_path_of(&self, target: &str) -> Option<PathBuf> {
        self.checked_paths(target).map(|(_, resolved)| resolved)
    }
}

/// The part of a URL that names a path, as it was sent.
pub fn raw_url_path(target: &str) -> Vec<u8> {
    let after_host =
        target.split_once("://").map_or(target, |(_, rest)| rest.find('/').map_or("", |at| &rest[at..]));
    after_host.split(['?', '#']).next().unwrap_or("").as_bytes().to_vec()
}

/// The part of a URL that names a path, decoded.
pub fn url_path(target: &str) -> Vec<u8> {
    unquote(&raw_url_path(target))
}

fn unquote(text: &[u8]) -> Vec<u8> {
    let mut decoded = Vec::with_capacity(text.len());
    let hex = |at: usize| Some(char::from(*text.get(at)?).to_digit(16)? as u8);
    let mut at = 0;
    while at < text.len() {
        match (text[at], hex(at + 1), hex(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                decoded.push(high << 4 | low);
                at += 3;
            }
            (byte, ..) => {
                decoded.push(byte);
                at += 1;
            }
        }
    }
    decoded
}

/// A path as a URL holds it.
pub fn quote(text: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut quoted = String::with_capacity(text.len());
    for &byte in text {
        if byte.is_ascii_alphanumeric() || b"/_.-~".contains(&byte) {
            quoted.push(char::from(byte));
        } else {
            quoted.push('%');
            quoted.push(char::from(HEX[usize::from(byte >> 4)]));
            quoted.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    quoted
}

/// Where a path really leads, following links through parts that exist and keeping the rest as it
/// is. `None` for a loop of links. `fs::canonicalize` won't do, as it refuses a path that doesn't
/// exist, and a link to nowhere is what a guest would write through.
fn real_path(path: &Path) -> Option<PathBuf> {
    real_path_from(PathBuf::from("/"), path)
}

fn real_path_from(mut done: PathBuf, path: &Path) -> Option<PathBuf> {
    let mut pending: VecDeque<OsString> = names(path).into();
    let mut links = 0;
    while let Some(name) = pending.pop_front() {
        if name == ".." {
            done.pop();
            continue;
        }
        let next = done.join(&name);
        match fs::read_link(&next) {
            Ok(target) => {
                links += 1;
                if links > MOST_LINKS {
                    return None;
                }
                if target.is_absolute() {
                    done = PathBuf::from("/");
                }
                for part in names(&target).into_iter().rev() {
                    pending.push_front(part);
                }
            }
            Err(_) => done = next,
        }
    }
    Some(done)
}

fn names(path: &Path) -> Vec<OsString> {
    path.components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_owned()),
            Component::ParentDir => Some(OsString::from_vec(b"..".to_vec())),
            Component::RootDir | Component::CurDir | Component::Prefix(_) => None,
        })
        .collect()
}
