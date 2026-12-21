// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! The three built-in folders have fixed names. No path from machine.json is used for them.
use crate::{launch, store};
use guesthouse_share_core::{Access, SelectedFolder, Share};
use serde::{Deserialize, Serialize};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub const NAMES: [&str; 3] = ["Desktop", "Documents", "Downloads"];

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Hidden,
    #[default]
    ReadOnly,
    Writable,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Folders {
    pub enabled: bool,
    pub modes: [Mode; 3],
}

pub fn save(machines: &Path, id: &str, choice: Folders) -> Result<(), String> {
    let machine = store::find(machines, id)?;
    crate::snapshots::refuse_unless_stopped(machines, &machine)?;
    if choice.enabled {
        if choice.modes == [Mode::Hidden; 3] {
            return Err("Select a folder or turn off Mac Folders.".into());
        }
        super::share_key(Path::new(&machine.folder)).map_err(|e| format!("Cannot create share key: {e}"))?;
    }
    store::update_settings_json(machines, id, |settings| {
        if settings["kind"] != launch::WINDOWS
            || settings["shared_folder"].as_str().is_some_and(|s| !s.is_empty())
        {
            return Err("Clear the Windows shared folder before choosing Mac Folders.".into());
        }
        settings["mac_folders"] = serde_json::to_value(choice).map_err(|e| e.to_string())?;
        Ok(())
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub path: PathBuf,
    name: String,
    device: u64,
    inode: u64,
    writable: bool,
}

fn access_error(name: &str, error: io::Error) -> String {
    if error.kind() == io::ErrorKind::PermissionDenied {
        return format!(
            "macOS denied access to {name}. Allow Guesthouse in System Settings → Privacy & Security → Files and Folders, or deselect {name}."
        );
    }
    format!("Cannot open {name} for Windows: {error}. Deselect {name} or restore the folder.")
}

pub(crate) fn resolve(
    home: &Path,
    support: Option<&Path>,
    machines: &[store::Machine],
    choice: Folders,
) -> Result<Vec<Grant>, String> {
    if !choice.enabled {
        return Ok(Vec::new());
    }
    let home = home.canonicalize().map_err(|e| format!("Cannot find the Mac home folder: {e}"))?;
    let mut grants = Vec::new();
    for (name, mode) in NAMES.into_iter().zip(choice.modes) {
        if mode == Mode::Hidden {
            continue;
        }
        let path = home.join(name);
        let meta = path.symlink_metadata().map_err(|e| access_error(name, e))?;
        if !meta.is_dir() {
            return Err(format!(
                "{name} must be a folder on this Mac. Links cannot be shared as Mac Folders."
            ));
        }
        let folder = path.to_str().ok_or("Mac Folders require UTF-8 paths.")?;
        if let Some(problem) = super::share_problem_with_home(Some(&home), support, machines, folder) {
            return Err(problem);
        }
        // Force the actual privacy check here, before the child server's socket startup deadline.
        std::fs::read_dir(&path)
            .and_then(|mut entries| entries.next().transpose())
            .map_err(|e| access_error(name, e))?;
        grants.push(Grant {
            path,
            name: name.into(),
            device: meta.dev(),
            inode: meta.ino(),
            writable: mode == Mode::Writable,
        });
    }
    if grants.is_empty() {
        return Err("Select a folder or turn off Mac Folders.".into());
    }
    Ok(grants)
}

/// Recheck the opened handles on every server start, including crash recovery.
pub fn open(key: &str, grants: &[Grant]) -> io::Result<Share> {
    let selected: Vec<_> = grants
        .iter()
        .map(|g| SelectedFolder {
            name: &g.name,
            path: &g.path,
            device: g.device,
            inode: g.inode,
            access: if g.writable { Access::ReadWrite } else { Access::ReadOnly },
        })
        .collect();
    Share::selected(key, &selected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn mac_folders_open_only_selected_directories_and_pin_their_identity() {
        let home = tempfile::tempdir().unwrap();
        let desktop = home.path().join("Desktop");
        let documents = home.path().join("Documents");
        fs::create_dir(&desktop).unwrap();
        fs::create_dir(&documents).unwrap();
        symlink(&documents, home.path().join("Downloads")).unwrap();
        let mut choice = Folders { enabled: true, modes: [Mode::ReadOnly, Mode::Hidden, Mode::Hidden] };
        let check = |choice| resolve(home.path(), None, &[], choice);
        let grants = check(choice).unwrap();
        assert_eq!(grants.len(), 1);
        assert!(!grants[0].writable);
        let env = serde_json::to_string(&grants).unwrap();
        assert!(!env.contains("Documents"));
        open("key", &serde_json::from_str::<Vec<Grant>>(&env).unwrap()).unwrap();
        choice.modes[2] = Mode::Writable;
        assert!(check(choice).is_err());
        fs::remove_dir(&desktop).unwrap();
        fs::rename(documents, desktop).unwrap();
        assert!(open("key", &grants).is_err());
        let denied = access_error("Desktop", io::ErrorKind::PermissionDenied.into());
        assert!(denied.contains("Desktop") && denied.contains("Files and Folders"));
        assert!(check(Folders::default()).unwrap().is_empty());
    }
}
