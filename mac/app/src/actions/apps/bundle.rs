// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Locally generated, ad-hoc signed launchers. Build privately, then publish
//! with a single exclusive rename relative to the open machine directory.
use guesthouse_core::app_windows::{label, shortcut_id};
use serde::{Deserialize, Serialize};
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::Command;

static LAUNCHER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/Osmose"));

pub(super) fn clean(name: &str) -> String {
    let mut out = String::new();
    for c in label(name).chars() {
        // Keep letters and numbers in the user's script. In particular no
        // controls, directional overrides, joiners, slashes, colons or XML.
        if !(c.is_alphanumeric() || " ._()+-".contains(c)) || (out.is_empty() && matches!(c, '.' | ' ')) {
            continue;
        }
        if out.len() + c.len_utf8() > 96 {
            break;
        }
        out.push(c);
    }
    let out = out.trim_end_matches([' ', '.']);
    if out.is_empty() { "Windows App".into() } else { out.to_owned() }
}

pub(super) fn folder(id: &str) -> String {
    format!("{} - {}", clean(id), &shortcut_id(id)[..12])
}

unsafe extern "C" {
    fn gh_osmose_register(path: *const libc::c_char) -> bool;
    fn gh_osmose_png(source: *const u8, length: usize, out: *mut u8, capacity: usize) -> usize;
}

// icp6 is a 64-pixel PNG. ic12 is the same size for a 32-point Retina icon.
fn icns(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut png = vec![0; 128 * 1024];
    // SAFETY: the two disjoint buffers live for this call and carry their lengths.
    let len = unsafe { gh_osmose_png(bytes.as_ptr(), bytes.len(), png.as_mut_ptr(), png.len()) };
    if len == 0 || len > png.len() {
        return None;
    }
    let size = (len + 8) as u32;
    let mut file = b"icns".to_vec();
    file.extend((8 + 2 * size).to_be_bytes());
    for kind in [b"icp6", b"ic12"] {
        file.extend(kind);
        file.extend(size.to_be_bytes());
        file.extend(&png[..len]);
    }
    Some(file)
}

fn build(path: &Path, id: &str, key: &str, name: &str, icon: Option<&[u8]>) -> io::Result<bool> {
    let machine = shortcut_id(id);
    let program = shortcut_id(key);
    let name = clean(name);
    let contents = path.join("Contents");
    fs::create_dir_all(contents.join("MacOS"))?;
    let binary = contents.join("MacOS/Osmose");
    fs::write(&binary, LAUNCHER)?;
    fs::set_permissions(binary, fs::Permissions::from_mode(0o755))?;
    let supplied = icon.filter(|bytes| !bytes.is_empty()).and_then(icns);
    let has_icon = supplied.is_some();
    let data =
        supplied.or_else(|| icns(&[])).ok_or_else(|| io::Error::other("Could not draw the Osmose icon."))?;
    fs::create_dir(contents.join("Resources"))?;
    fs::write(contents.join("Resources/Program.icns"), data)?;
    let info = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.ruxn.guesthouse.osmose.{machine}.{program}</string>
<key>CFBundleExecutable</key><string>Osmose</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleName</key><string>{name}</string>
<key>CFBundleVersion</key><string>1</string>
<key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
<key>GHMachine</key><string>{machine}</string>
<key>GHProgram</key><string>{program}</string>
<key>CFBundleIconFile</key><string>Program.icns</string>
</dict></plist>"#
    );
    fs::write(contents.join("Info.plist"), info)?;
    if !Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-", "--timestamp=none"])
        .arg(path)
        .output()?
        .status
        .success()
    {
        return Err(io::Error::other("Could not sign the local Osmose shortcut."));
    }
    Ok(has_icon)
}

fn directory(root: &Path, machine: &str, create: bool) -> io::Result<File> {
    let mut dir =
        File::options().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW_ANY).open(root)?;
    for part in ["Applications", "Guesthouse", &folder(machine)] {
        let name = CString::new(part).unwrap();
        let fd = dir.as_raw_fd();
        // SAFETY: dir stays open and name is one terminated path component.
        if create && unsafe { libc::mkdirat(fd, name.as_ptr(), 0o700) } != 0 {
            let error = io::Error::last_os_error();
            if error.kind() != ErrorKind::AlreadyExists {
                return Err(error);
            }
        }
        // SAFETY: as above. Never follow a replaced component.
        let child = unsafe {
            libc::openat(fd, name.as_ptr(), libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        };
        if child < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat returned a new descriptor and transfers ownership.
        dir = unsafe { File::from_raw_fd(child) };
        let meta = dir.metadata()?;
        // SAFETY: geteuid has no preconditions.
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
            return Err(ErrorKind::PermissionDenied.into());
        }
    }
    Ok(dir)
}

fn exclusive(from: &File, source: &str, to: &File, dest: &str) -> io::Result<()> {
    let source = CString::new(source).unwrap();
    let dest = CString::new(dest).unwrap();
    // SAFETY: both directories and both single-component names outlive renameatx_np.
    let result = unsafe {
        libc::renameatx_np(
            from.as_raw_fd(),
            source.as_ptr(),
            to.as_raw_fd(),
            dest.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Receipt {
    pub name: String,
    number: u16,
    inode: u64,
    device: u64,
}

const STAGED: &str = "Osmose.app";

impl Receipt {
    pub fn file(&self) -> String {
        let name = clean(&self.name);
        if self.number == 1 { format!("{name}.app") } else { format!("{name} ({}).app", self.number) }
    }

    pub fn register(&self, root: &Path, id: &str) -> bool {
        let path = root.join("Applications/Guesthouse").join(folder(id)).join(self.file());
        let Ok(path) = CString::new(path.as_os_str().as_encoded_bytes()) else {
            return false;
        };
        // SAFETY: the C string outlives the synchronous registration.
        unsafe { gh_osmose_register(path.as_ptr()) }
    }

    pub fn install(
        root: &Path,
        machine: &str,
        key: &str,
        title: &str,
        icon: Option<&[u8]>,
    ) -> io::Result<(Self, bool)> {
        let dir = directory(root, machine, true)?;
        let stage = tempfile::tempdir()?;
        let path = stage.path().join(STAGED);
        let installed_icon = build(&path, machine, key, title, icon)?;
        let meta = path.metadata()?;
        let from = File::open(stage.path())?;
        let mut receipt = Self { name: clean(title), number: 1, inode: meta.ino(), device: meta.dev() };
        for number in 1..=256 {
            receipt.number = number;
            match exclusive(&from, STAGED, &dir, &receipt.file()) {
                Ok(()) => return Ok((receipt, installed_icon)),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("Too many shortcuts with this name."))
    }

    pub fn remove(&self, root: &Path, machine: &str) -> io::Result<()> {
        let dir = directory(root, machine, false)?;
        let file = self.file();
        let name = CString::new(file.as_str()).unwrap();
        // SAFETY: dir and name remain valid for openat. Refuse symlinks and ordinary files.
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fd is newly owned.
        let opened = unsafe { File::from_raw_fd(fd) };
        let meta = opened.metadata()?;
        if (meta.dev(), meta.ino()) != (self.device, self.inode) {
            return Err(io::Error::other("Another item has replaced the shortcut."));
        }
        let stage = tempfile::tempdir()?;
        let to = File::open(stage.path())?;
        exclusive(&dir, &file, &to, STAGED)?;
        // Verify again after the move. Never recursively delete a replacement.
        let path = stage.keep();
        let moved = path.join(STAGED).symlink_metadata()?;
        if (moved.dev(), moved.ino()) != (self.device, self.inode) {
            exclusive(&to, STAGED, &dir, &file)?;
            fs::remove_dir(path)?;
            return Err(io::Error::other("The shortcut changed during removal."));
        }
        fs::remove_dir_all(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const RED: &str = "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAYAAACqaXHeAAAAlElEQVR4nO3QMREAMBDDsPAn/YWhoR60+7zb7mfTAVoDdIDWAB2gNUAHaA3QAVoDdIDWAB2gNUAHaA3QAVoDdIDWAB2gNUAHaA3QAVoDdIDWAB2gNUAHaA3QAVoDdIDWAB2gNUAHaA3QAVoDdIDWAB2gNUAHaA3QAVoDdIDWAB2gNUAHaA3QAVoDdIDWAB2gNUAHaA9DiOHSbdjxEgAAAABJRU5ErkJggg==";

    #[test]
    fn app_windows_clean_components_are_visible_bounded_and_not_paths() {
        for s in ["", " ...", ".:/\\\0\n", "\u{202e}\u{200d}\u{fe0f}\u{2800}"] {
            assert_eq!(clean(s), "Windows App");
        }
        let name = clean(&format!(" .../\\:<>\u{2066}筆記帳\u{200b}\t{}", "é".repeat(90)));
        assert!(name.starts_with("筆記帳 ") && name.len() <= 96);
        assert_eq!(clean(&name), name);
        assert_ne!(folder("a/b"), folder("ab"));
    }

    #[test]
    fn app_windows_bundle_is_signed_has_only_ids_and_a_decoded_icon() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let png = guesthouse_basics::text::base64_decode(RED).unwrap();
        assert!(icns(b"fake").is_none());
        assert_ne!(icns(&[]).unwrap(), icns(&png).unwrap());
        let mut bad = png.clone();
        bad[19] = 32;
        assert!(icns(&bad).is_none());
        let (receipt, icon) =
            Receipt::install(&root, "win", "menu:Tools/Private", "../Editor: <", Some(&png)).unwrap();
        assert!(icon);
        let path = root.join("Applications/Guesthouse").join(folder("win")).join(receipt.file());
        let info = path.join("Contents/Info.plist");
        let text = fs::read_to_string(&info).unwrap();
        assert!(text.contains(&shortcut_id("win")) && text.contains(&shortcut_id("menu:Tools/Private")));
        assert!(!text.contains("Private") && !text.contains("menu:"));
        let resource = path.join("Contents/Resources/Program.icns");
        let probe = Command::new("/usr/bin/sips")
            .args(["-g", "pixelWidth", "-g", "pixelHeight"])
            .arg(&resource)
            .output()
            .unwrap();
        let size = String::from_utf8_lossy(&probe.stdout);
        assert!(
            probe.status.success() && size.contains("pixelWidth: 64") && size.contains("pixelHeight: 64"),
            "{size}"
        );
        let icon = fs::read(resource).unwrap();
        assert_eq!(&icon[..4], b"icns");
        assert_eq!(&icon[4..8], &(icon.len() as u32).to_be_bytes());
        assert_eq!(&icon[8..12], b"icp6");
        let verify = || {
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--strict", "--verbose=2"])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        };
        assert!(verify());
        fs::write(info, text.replace("Editor", "Changed")).unwrap();
        assert!(!verify());
    }

    #[test]
    fn app_windows_bundle_creation_and_removal_leave_other_items_and_symlinks_alone() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let apps = root.join("Applications");
        let outside = root.join("outside");
        fs::create_dir(&outside).unwrap();
        symlink(&outside, &apps).unwrap();
        let install = |key| Receipt::install(&root, "win", key, "Editor", None);
        assert!(install("calc.exe").is_err());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        fs::remove_file(&apps).unwrap();
        let first = install("calc.exe").unwrap().0;
        let second = install("notepad.exe").unwrap().0;
        assert_ne!(first.file(), second.file());
        let dir = apps.join("Guesthouse").join(folder("win"));
        fs::rename(dir.join(first.file()), dir.join("moved")).unwrap();
        fs::create_dir(dir.join(first.file())).unwrap();
        assert!(first.remove(&root, "win").is_err());
        second.remove(&root, "win").unwrap();
        assert!(!dir.join(second.file()).exists());
        assert!(dir.join(first.file()).is_dir() && dir.join("moved").is_dir());
    }
}
