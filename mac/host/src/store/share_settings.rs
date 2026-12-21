// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Shared-folder and VirtIO-FS setting validators and mutators for `machine.json`.

use super::{MACHINE_FILE, Machine, find, list, read_settings, update_settings_json};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Default metadata cache lifetime for Linux VirtIO-FS shares, in milliseconds.
pub(crate) const DEFAULT_VIRTIOFS_CACHE_MS: u32 = 1000;
pub(crate) const MAX_VIRTIOFS_CACHE_MS: u32 = 5000;

pub(super) fn deserialize_virtiofs_cache_ms<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<u32>, D::Error> {
    let ms = Option::<u32>::deserialize(input)?;
    if ms.is_some_and(|v| v > MAX_VIRTIOFS_CACHE_MS) {
        return Err(serde::de::Error::custom("shared_folder_virtiofs_cache_ms must be between 0 and 5000"));
    }
    Ok(ms)
}

/// Bind permission to the selected directory even if a symlink is retargeted or the
/// directory is replaced while the machine is off.
#[derive(Deserialize, Serialize, Debug, PartialEq, Eq)]
pub(crate) struct VirtioFsFolder {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl VirtioFsFolder {
    pub(super) fn resolve(folder: &str) -> Result<Self, String> {
        use std::os::unix::fs::MetadataExt;
        let path = fs::canonicalize(folder).map_err(|e| e.to_string())?;
        let metadata = path.metadata().map_err(|e| e.to_string())?;
        // SAFETY: getuid reads the calling process's real user ID without arguments.
        let owner = unsafe { libc::getuid() };
        if !metadata.is_dir() || path.to_str().is_none() || metadata.uid() != owner {
            return Err("Choose a folder owned by your Mac account with a UTF-8 path.".into());
        }
        Ok(Self { path, device: metadata.dev(), inode: metadata.ino() })
    }
}

impl Machine {
    /// Check the directory again when applying a choice made against an earlier listing.
    pub(crate) fn virtiofs_path(&self, folder: &str) -> Result<PathBuf, String> {
        let current = VirtioFsFolder::resolve(folder)?;
        if self.virtiofs_folder.as_ref() != Some(&current) {
            return Err("The shared folder changed. Check the folder and try again.".into());
        }
        Ok(current.path)
    }

    /// Use pinned dev/ino verification when VirtIO-FS was explicitly selected, otherwise
    /// resolve and validate the folder directly when auto-promoting legacy Linux 9p shares.
    pub(crate) fn virtiofs_path_or_resolve(&self, folder: &str) -> Result<PathBuf, String> {
        if self.shared_folder_virtiofs {
            self.virtiofs_path(folder)
        } else {
            VirtioFsFolder::resolve(folder).map(|f| f.path)
        }
    }
}

/// Select the transport without changing the existing folder or increasing its permissions.
pub fn set_share_virtiofs(machines: &Path, id: &str, enabled: bool) -> Result<(), String> {
    let machine = find(machines, id)?;
    crate::snapshots::refuse_unless_stopped(machines, &machine)?;
    update_settings_json(machines, id, |settings| {
        if enabled {
            if settings["kind"] != crate::launch::LINUX
                || settings["shared_folder_read_only"] != true
                || settings["shared_folder"].as_str().is_none_or(str::is_empty)
            {
                return Err("Choose a shared folder on a Linux machine and turn on Read Only first.".into());
            }
            settings["shared_folder_virtiofs"] = true.into();
        } else if settings["shared_folder_virtiofs"] == true
            || !settings["shared_folder_virtiofs_write"].is_null()
        {
            // A VirtIO-FS grant does not authorize writes through 9p.
            settings["shared_folder_read_only"] = true.into();
        }
        if let Some(fields) = settings.as_object_mut() {
            if !enabled {
                fields.remove("shared_folder_virtiofs");
            }
            if !enabled || !machine.shared_folder_virtiofs {
                fields.remove("shared_folder_virtiofs_project");
                fields.remove("shared_folder_virtiofs_cache_ms");
            }
            fields.remove("shared_folder_virtiofs_write");
        }
        Ok(())
    })
}

/// Set the metadata cache lifetime for the selected VirtIO-FS share.
pub(crate) fn set_share_cache_ms(machines: &Path, machine: &Machine, ms: u32) -> Result<(), String> {
    if ms > MAX_VIRTIOFS_CACHE_MS {
        return Err(format!("Share cache lifetime must be between 0 and {MAX_VIRTIOFS_CACHE_MS} ms."));
    }
    crate::snapshots::refuse_unless_stopped(machines, machine)?;
    update_settings_json(machines, &machine.id, |settings| {
        if settings["kind"] != crate::launch::LINUX
            || settings["shared_folder_virtiofs"] != true
            || settings["shared_folder"].as_str().is_none_or(str::is_empty)
        {
            return Err("Turn on VirtIO-FS for a Linux shared folder before setting a cache lifetime.".into());
        }
        if ms == DEFAULT_VIRTIOFS_CACHE_MS {
            settings.as_object_mut().unwrap().remove("shared_folder_virtiofs_cache_ms");
        } else {
            settings["shared_folder_virtiofs_cache_ms"] = ms.into();
        }
        Ok(())
    })
}

/// Change access for the folder shown to the user. Choosing a folder never grants
/// VirtIO-FS writes, even when the previous folder was writable.
pub fn set_share_read_only(machines: &Path, machine: &Machine, read_only: bool) -> Result<(), String> {
    if !machine.shared_folder_virtiofs {
        return set_shared_folder(machines, &machine.id, machine.shared_folder.as_deref(), read_only);
    }
    set_virtiofs_grant(machines, machine, Grant::Write, !read_only)
}

/// Expose dotfiles only on an existing VirtIO-FS share, without changing Read Only.
pub fn set_share_project_files(machines: &Path, machine: &Machine, enabled: bool) -> Result<(), String> {
    if !machine.shared_folder_virtiofs {
        return Err("Turn on VirtIO-FS before changing Project Files.".into());
    }
    set_virtiofs_grant(machines, machine, Grant::ProjectFiles, enabled)
}

enum Grant {
    Write,
    ProjectFiles,
}

fn set_virtiofs_grant(machines: &Path, machine: &Machine, grant: Grant, enabled: bool) -> Result<(), String> {
    let key = match grant {
        Grant::Write => "shared_folder_virtiofs_write",
        Grant::ProjectFiles => "shared_folder_virtiofs_project",
    };
    let folder = machine.shared_folder.as_deref().ok_or("Choose a shared folder first.")?;
    let current = find(machines, &machine.id)?;
    crate::snapshots::refuse_unless_stopped(machines, &current)?;
    update_settings_json(machines, &machine.id, |settings| {
        if settings["kind"] != crate::launch::LINUX
            || settings["shared_folder_virtiofs"] != true
            || settings["shared_folder"] != folder
        {
            return Err("The shared folder settings changed. Check the folder and try again.".into());
        }
        if enabled {
            machine.virtiofs_path(folder)?;
            let all = list(machines).map_err(|e| e.to_string())?;
            if let Some(problem) = crate::share::share_problem(machines.parent(), &all.machines, folder) {
                return Err(problem);
            }
            settings[key] = serde_json::to_value(&machine.virtiofs_folder).map_err(|e| e.to_string())?;
        } else if let Some(fields) = settings.as_object_mut() {
            fields.remove(key);
        }
        if matches!(grant, Grant::Write) {
            settings["shared_folder_read_only"] = (!enabled).into();
        }
        Ok(())
    })
}

/// Updates machine `id`'s shared folder and read-only flag in `machine.json`. On Windows machines,
/// ensures `share.key` exists so the in-guest WebDAV address is known immediately.
pub fn set_shared_folder(
    machines: &Path,
    id: &str,
    folder: Option<&str>,
    read_only: bool,
) -> Result<(), String> {
    let machine = find(machines, id)?;
    let clean = folder.map(str::trim).filter(|path| !path.is_empty());
    if let Some(folder) = clean {
        let all = list(machines).map(|listing| listing.machines).unwrap_or_default();
        if let Some(problem) = crate::share::share_problem(machines.parent(), &all, folder) {
            return Err(problem);
        }
    }
    let file = Path::new(&machine.folder).join(MACHINE_FILE);
    let text = read_settings(&file).map_err(|e| format!("Cannot read {MACHINE_FILE}: {e}"))?;
    let mut settings: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("{MACHINE_FILE} is not valid: {e}"))?;
    let virtiofs = settings["shared_folder_virtiofs"] == true;
    if settings["mac_folders"]["enabled"] == true && clean.is_some() {
        return Err("Turn off Mac Folders before choosing a shared folder.".into());
    }
    if virtiofs {
        crate::snapshots::refuse_unless_stopped(machines, &machine)?;
    }
    let replaced = settings["shared_folder"].as_str() != clean;
    settings["shared_folder"] = clean.into();
    if let Some(fields) = settings.as_object_mut() {
        if replaced {
            fields.remove("share_quarantine");
        }
        if clean.is_none() {
            fields.remove("shared_folder_virtiofs");
        }
        fields.remove("shared_folder_virtiofs_write");
        fields.remove("shared_folder_virtiofs_project");
        fields.remove("shared_folder_virtiofs_cache_ms");
    }
    settings["shared_folder_read_only"] = (virtiofs || read_only).into();
    crate::create::write_settings(Path::new(&machine.folder), &settings)
        .map_err(|e| format!("Cannot write {MACHINE_FILE}: {e}"))?;
    if clean.is_some() && machine.kind == crate::launch::WINDOWS {
        crate::share::share_key(Path::new(&machine.folder))
            .map_err(|e| format!("Cannot create share key: {e}"))?;
    }
    Ok(())
}
