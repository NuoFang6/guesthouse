// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Clipboard file trees. Each record is i32 name length, UTF-8 relative name, i32
//! file length (-1 for a directory), contents. Little endian, parents first.
//! No links, permissions, absolute paths or host paths on the wire.
use super::{MAX_FILES, dedup_guest_name, safe_guest_filename};
use crate::clipboard::MOST_DATA;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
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
    pack_cancellable(paths, || false)
}

pub fn pack_cancellable(paths: &[PathBuf], cancelled: impl Fn() -> bool) -> io::Result<Vec<u8>> {
    let mut batch = Batch::default();
    let mut roots = HashSet::new();
    for path in paths {
        let name = dedup_guest_name(filename(path)?, &mut roots);
        batch.append(path, leaf(&name)?, &cancelled)?;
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
    fn append(&mut self, path: &Path, relative: &str, cancelled: &impl Fn() -> bool) -> io::Result<()> {
        if cancelled() {
            return Err(io::Error::other("File transfer cancelled"));
        }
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
                self.append(&child, &format!("{relative}/{}", filename(&child)?), cancelled)?;
            }
        } else {
            let mut file =
                File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
            if !file.metadata()?.is_file() {
                return Err(invalid());
            }
            let end = self.data.len() + size as usize;
            while self.data.len() < end {
                if cancelled() {
                    return Err(io::Error::other("File transfer cancelled"));
                }
                let start = self.data.len();
                self.data.resize(end.min(start + 256 * 1024), 0);
                file.read_exact(&mut self.data[start..])?;
            }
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

fn incoming_leaf(part: &str) -> io::Result<()> {
    leaf(part)?;
    if part.to_ascii_lowercase().ends_with(".app")
        || part.chars().any(|c| matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
    {
        return Err(invalid());
    }
    Ok(())
}

fn quarantine(file: &File) -> io::Result<()> {
    let seconds = std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_secs();
    let value = format!("0081;{seconds:08x};Guesthouse;");
    // SAFETY: the open descriptor and value bytes stay alive throughout the call.
    let rc = unsafe {
        libc::fsetxattr(
            file.as_raw_fd(),
            c"com.apple.quarantine".as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            0,
        )
    };
    if rc == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// How a staging folder's name starts; the number of the process that owns it follows.
const STAGE_PREFIX: &str = "guesthouse-clip-";

/// Removes the staging folders in `dir` whose process is gone: a viewer that crashed or was
/// killed never ran `Staged`'s drop, and up to 64 MiB a folder would wait for the system's own
/// cleaning of the temporary folder. Only this user's folders, and only real folders.
fn sweep_stale_in(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    // SAFETY: no arguments, no failure.
    let me = unsafe { libc::getuid() };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(rest) = name.to_str().and_then(|name| name.strip_prefix(STAGE_PREFIX)) else { continue };
        let Some(pid) = rest.split_once('-').and_then(|(pid, _)| pid.parse::<libc::pid_t>().ok()) else {
            continue;
        };
        let Ok(meta) = fs::symlink_metadata(entry.path()) else { continue };
        // SAFETY: signal 0 sends nothing; it only says whether the process exists.
        let gone = pid > 0
            && unsafe { libc::kill(pid, 0) } == -1
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        if gone && meta.is_dir() && std::os::unix::fs::MetadataExt::uid(&meta) == me {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Keep this owner alive as long as Finder may still ask for the URLs.
pub fn stage(mut data: &[u8]) -> io::Result<Staged> {
    if data.is_empty() || data.len() as u64 > MOST_DATA {
        return Err(invalid());
    }
    static SWEPT: std::sync::Once = std::sync::Once::new();
    SWEPT.call_once(|| sweep_stale_in(&std::env::temp_dir()));
    let folder = tempfile::Builder::new()
        .prefix(&format!("{STAGE_PREFIX}{}-", std::process::id()))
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
            incoming_leaf(part)?;
        }
        // A root lands directly in the folder the person drops or pastes into, where a name with
        // a leading dot is invisible in Finder and may be read as configuration there (a shell's
        // startup file in the home folder, an editor's or a build tool's file in a project).
        // Inside a folder that came along, such names stay: the person sees the folder arrive.
        if !name.contains('/') && name.starts_with('.') {
            return Err(invalid());
        }
        let path = folder.path().join(name);
        match number(&mut data)? {
            -1 => {
                fs::DirBuilder::new().mode(0o700).create(&path)?;
                let dir = File::options()
                    .read(true)
                    .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                    .open(&path)?;
                quarantine(&dir)?;
            }
            n if n >= 0 => {
                let bytes = data.split_off(..n as usize).ok_or_else(invalid)?;
                let mut file = File::options().write(true).create_new(true).mode(0o600).open(&path)?;
                quarantine(&file)?;
                file.write_all(bytes)?;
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
    fn incoming_tree_is_private_and_quarantined() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("資料");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("notes.txt"), "hello").unwrap();
        let staged = stage(&pack(&[dir]).unwrap()).unwrap();
        let root = &staged.roots[0];
        assert_eq!(fs::metadata(root.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        for (path, mode) in [(root.clone(), 0o700), (root.join("notes.txt"), 0o600)] {
            let file = File::open(path).unwrap();
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, mode);
            let mut value = [0u8; 128];
            // SAFETY: the buffer is writable for its entire length and the descriptor is live.
            let n = unsafe {
                libc::fgetxattr(
                    file.as_raw_fd(),
                    c"com.apple.quarantine".as_ptr(),
                    value.as_mut_ptr().cast(),
                    value.len(),
                    0,
                    0,
                )
            };
            assert!(n > 0);
            assert!(value[..n as usize].starts_with(b"0081;"));
            assert!(value[..n as usize].ends_with(b";Guesthouse;"));
        }
    }

    fn entry(name: &str, size: i32) -> Vec<u8> {
        [&(name.len() as i32).to_le_bytes()[..], name.as_bytes(), &size.to_le_bytes()].concat()
    }

    fn quarantine_of(path: &Path) -> Option<Vec<u8>> {
        let file = File::open(path).unwrap();
        let mut value = [0u8; 128];
        // SAFETY: the buffer is writable for its entire length and the descriptor is live.
        let n = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                c"com.apple.quarantine".as_ptr(),
                value.as_mut_ptr().cast(),
                value.len(),
                0,
                0,
            )
        };
        (n > 0).then(|| value[..n as usize].to_vec())
    }

    #[test]
    fn a_hidden_root_is_refused_and_a_hidden_name_inside_a_folder_passes() {
        for name in [".zshenv", ".git", ".DS_Store", ".hidden.txt"] {
            assert!(stage(&entry(name, 0)).is_err(), "{name}");
            assert!(stage(&[entry("seen", 0), entry(name, -1)].concat()).is_err(), "{name}");
        }
        let staged = stage(&[entry("project", -1), entry("project/.gitignore", 0)].concat()).unwrap();
        assert_eq!(staged.roots.len(), 1);
        assert!(staged.roots[0].join(".gitignore").is_file());
    }

    #[test]
    fn staging_folders_of_a_process_that_is_gone_are_swept_and_a_living_ones_stay() {
        let tmp = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let dead = child.id();
        child.wait().unwrap();
        let stale = tmp.path().join(format!("{STAGE_PREFIX}{dead}-abc123"));
        let ours = tmp.path().join(format!("{STAGE_PREFIX}{}-abc123", std::process::id()));
        let other = tmp.path().join(format!("{STAGE_PREFIX}{dead}.sock"));
        let link = tmp.path().join(format!("{STAGE_PREFIX}{dead}-link"));
        for dir in [&stale, &ours] {
            fs::create_dir_all(dir.join("root")).unwrap();
            fs::write(dir.join("root/file"), b"x").unwrap();
        }
        fs::write(&other, b"").unwrap();
        std::os::unix::fs::symlink(&ours, &link).unwrap();
        sweep_stale_in(tmp.path());
        assert!(!stale.exists());
        assert!(ours.join("root/file").is_file() && other.is_file() && link.is_symlink());
        // A staged tree carries this process's number, so the next viewer's sweep knows it.
        let staged = stage(&entry("a", 0)).unwrap();
        let folder = staged.roots[0].parent().unwrap().file_name().unwrap().to_str().unwrap();
        assert!(folder.starts_with(&format!("{STAGE_PREFIX}{}-", std::process::id())));
    }

    /// Two spellings APFS holds to be one name (composed and decomposed, or a case pair the
    /// set of seen names does not fold) cannot make one entry replace another: each entry is
    /// created new, so the second fails and the whole tree with it.
    #[test]
    fn names_that_collide_only_on_the_volume_fail_the_whole_tree() {
        for (one, other) in [("\u{e9}.txt", "e\u{301}.txt"), ("\u{1c5}", "\u{1c4}")] {
            assert!(stage(&[entry(one, 1), b"a".to_vec(), entry(other, 1), b"b".to_vec()].concat()).is_err());
            assert!(stage(&[entry(one, -1), entry(other, -1)].concat()).is_err());
            assert!(stage(&[entry(one, -1), entry(other, 1), b"b".to_vec()].concat()).is_err());
        }
    }

    /// What Finder does with a drop or a paste is a copy or a move of the staged roots. Both
    /// keep the quarantine mark and the modes without an execute bit, on every entry.
    #[test]
    fn quarantine_and_modes_survive_a_copy_and_a_move_out_of_the_staging_folder() {
        let data = [entry("tool.command", 3), b"ls\n".to_vec(), entry("dir", -1), entry("dir/run.sh", 0)];
        let staged = stage(&data.concat()).unwrap();
        let target = tempfile::tempdir().unwrap();
        let copied = target.path().join("tool.command");
        fs::copy(&staged.roots[0], &copied).unwrap();
        let moved = target.path().join("dir");
        fs::rename(&staged.roots[1], &moved).unwrap();
        for (path, mode) in [(copied, 0o600), (moved.clone(), 0o700), (moved.join("run.sh"), 0o600)] {
            let value = quarantine_of(&path).unwrap_or_else(|| panic!("{} lost its mark", path.display()));
            assert!(value.starts_with(b"0081;"));
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, mode);
        }
    }

    #[test]
    fn incoming_names_allow_international_text_and_exclude_app_bundles_and_bidi_controls() {
        for name in ["Übung.txt", "資料", "مجلد", "sample.app.txt"] {
            incoming_leaf(name).unwrap();
        }
        for name in ["Test.App", "sample.APP", "note\u{202e}.txt", "\u{2066}test"] {
            assert!(incoming_leaf(name).is_err());
        }
    }

    #[test]
    fn cancellation_stops_packing_inside_a_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("sample");
        File::create(&file).unwrap().set_len(1 << 20).unwrap();
        let checks = std::cell::Cell::new(0);
        let result = pack_cancellable(std::slice::from_ref(&file), || {
            checks.set(checks.get() + 1);
            checks.get() == 3
        });
        assert_eq!(result.unwrap_err().to_string(), "File transfer cancelled");
        assert_eq!(checks.get(), 3);
        assert_eq!(pack(&[file]).unwrap().len(), (1 << 20) + 8 + "sample".len());
    }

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
