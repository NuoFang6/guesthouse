// SPDX-License-Identifier: GPL-2.0-or-later
//! Clipboard file trees. Each record is i32 name length, UTF-8 relative name, i32
//! file length (-1 for a directory), contents. Little endian, parents first.
//! No links, permissions, absolute paths or host paths on the wire.
use super::{MAX_FILES, dedup_guest_name, safe_guest_filename};
use crate::clipboard::MOST_DATA;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

fn invalid() -> io::Error {
    io::Error::other("Invalid name or file tree (100 entries, 64 MiB, 32 levels maximum)")
}

fn leaf(name: &str) -> io::Result<&str> {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    if safe_guest_filename(name).as_deref() != Ok(name)
        || matches!(stem.as_str(), "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(&stem[3..], "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
    {
        return Err(invalid());
    }
    Ok(name)
}

pub fn pack(paths: &[PathBuf]) -> io::Result<Vec<u8>> {
    let mut batch = Batch::default();
    let mut roots = HashSet::new();
    for path in paths {
        let name = dedup_guest_name(filename(path)?, &mut roots);
        batch.append(path, leaf(&name)?)?;
    }
    if batch.entries == 0 {
        return Err(invalid());
    }
    Ok(batch.data)
}

fn filename(path: &Path) -> io::Result<&str> {
    leaf(path.file_name().and_then(|n| n.to_str()).ok_or_else(invalid)?)
}

#[derive(Default)]
struct Batch {
    entries: usize,
    data: Vec<u8>,
}

impl Batch {
    fn append(&mut self, path: &Path, relative: &str) -> io::Result<()> {
        self.entries += 1;
        if self.entries > MAX_FILES || relative.len() > 4096 || relative.split('/').count() > 32 {
            return Err(invalid());
        }
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_dir() && !meta.is_file() {
            return Err(invalid());
        }
        let size = if meta.is_dir() { -1 } else { i32::try_from(meta.len()).map_err(|_| invalid())? };
        if self.data.len() + 8 + relative.len() + size.max(0) as usize > MOST_DATA as usize {
            return Err(invalid());
        }
        self.data.extend_from_slice(&(relative.len() as i32).to_le_bytes());
        self.data.extend_from_slice(relative.as_bytes());
        self.data.extend_from_slice(&size.to_le_bytes());
        if meta.is_dir() {
            for entry in fs::read_dir(path)? {
                let child = entry?.path();
                self.append(&child, &format!("{relative}/{}", filename(&child)?))?;
            }
        } else {
            let mut file =
                File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
            if !file.metadata()?.is_file() {
                return Err(invalid());
            }
            let start = self.data.len();
            self.data.resize(start + size as usize, 0);
            file.read_exact(&mut self.data[start..])?;
            if file.read(&mut [0])? != 0 {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

pub struct Staged {
    _folder: tempfile::TempDir,
    pub roots: Vec<PathBuf>,
}

fn number(data: &mut &[u8]) -> io::Result<i32> {
    let mut raw = [0; 4];
    data.read_exact(&mut raw)?;
    Ok(i32::from_le_bytes(raw))
}

/// Keep this owner alive as long as Finder may still ask for the URLs.
pub fn stage(mut data: &[u8]) -> io::Result<Staged> {
    if data.is_empty() || data.len() as u64 > MOST_DATA {
        return Err(invalid());
    }
    let folder = tempfile::Builder::new()
        .prefix("guesthouse-clip-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let mut roots = Vec::new();
    let mut names = HashSet::new();
    while !data.is_empty() {
        let count = number(&mut data)? as usize;
        if count > 4096 || names.len() >= MAX_FILES {
            return Err(invalid());
        }
        let name =
            std::str::from_utf8(data.split_off(..count).ok_or_else(invalid)?).map_err(|_| invalid())?;
        if name.split('/').count() > 32 || !names.insert(name.to_lowercase()) {
            return Err(invalid());
        }
        for part in name.split('/') {
            leaf(part)?;
        }
        let path = folder.path().join(name);
        match number(&mut data)? {
            -1 => fs::create_dir(&path)?,
            n if n >= 0 => {
                let bytes = data.split_off(..n as usize).ok_or_else(invalid)?;
                File::create_new(&path)?.write_all(bytes)?;
            }
            _ => return Err(invalid()),
        }
        if !name.contains('/') {
            roots.push(path);
        }
    }
    Ok(Staged { _folder: folder, roots })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn folders_conflicts_limits_and_cleanup() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("Ü");
        fs::create_dir_all(dir.join("empty")).unwrap();
        fs::write(dir.join("a"), b"a\0b").unwrap();
        let data = pack(&[dir.clone(), dir.clone()]).unwrap();
        let files = stage(&data).unwrap();
        assert_eq!(files.roots.len(), 2);
        let root = files.roots[1].clone();
        assert!(root.ends_with("Ü (2)") && root.join("empty").is_dir());
        assert_eq!(fs::read(root.join("a")).unwrap(), b"a\0b");
        drop(files);
        assert!(!root.exists());
        assert!(stage(&data[..data.len() - 1]).is_err());
        for name in ["..", "CON.txt", "a:b", "x.", "x ", "LPT¹", "a\\b"] {
            assert!(leaf(name).is_err());
        }
        std::os::unix::fs::symlink(&dir, dir.join("link")).unwrap();
        assert!(pack(std::slice::from_ref(&dir)).is_err());
        fs::remove_file(dir.join("link")).unwrap();
        File::create(dir.join("huge")).unwrap().set_len(MOST_DATA).unwrap();
        assert!(pack(&[dir]).is_err());
    }

    #[test]
    fn rejects_escape_aliases_or_overlong_lists_before_publishing_urls() {
        fn entry(name: &str, size: i32) -> Vec<u8> {
            [&(name.len() as i32).to_le_bytes()[..], name.as_bytes(), &size.to_le_bytes()].concat()
        }
        for name in ["../escape", "/absolute", "C:/file", "missing/parent", "x//file", "dir/../x"] {
            assert!(stage(&entry(name, 0)).is_err(), "{name}");
        }
        assert!(stage(&[entry("A", 0), entry("a", 0)].concat()).is_err());
        assert!(stage(&entry("x", -2)).is_err());
        assert!(stage(&entry("truncated", 100)).is_err());
        let mut files = Vec::new();
        for n in 0..MAX_FILES {
            files.extend(entry(&format!("f{n}"), 0));
        }
        assert_eq!(stage(&files).unwrap().roots.len(), MAX_FILES);
        files.extend(entry("extra", 0));
        assert!(stage(&files).is_err());
    }
}
