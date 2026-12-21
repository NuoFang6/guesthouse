// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Reinstalling an existing stopped machine in place (`Op::StartOver`).

use super::Agent;
use super::install::{Tools, prepare_install_info, validate_tools};
use super::lock;
use crate::install::machine::default_sizes;
use crate::install::plan::Guest;
use crate::install::state::{self, Source};
use crate::store::{self, MACHINE_FILE};
#[cfg(test)]
use guesthouse_basics::json_file::write_json;
use std::fs;
use std::path::Path;

const FILES_TO_WIPE: [&str; 13] = [
    "disk.img",
    "vars.fd",
    "stick.img",
    "answers.iso",
    "install.json",
    "driver-version.txt",
    "driver-request.json",
    "driver-update.json",
    "driver-update-last.json",
    "start-task.txt",
    "helper-version.txt",
    "clipboard-parts.json",
    "screen-mode",
];

const DIRS_TO_WIPE: [&str; 3] = ["installer-boot", "snapshots", "answers"];

const TRANSIENT_KEYS: [&str; 11] = [
    "disc",
    "manual_linux",
    "installer",
    "installer_driver",
    "installer_language",
    "answer_disc",
    "installer_kernel",
    "installer_initrd",
    "installer_command_line",
    "stick",
    "disk_image",
];

impl Agent {
    /// Wipes an existing stopped machine's disk, snapshots, and install artifacts, then starts a
    /// fresh install under the same machine id and name.
    pub(in crate::agent) fn start_over(
        &self,
        id: &str,
        guest_override: Option<&str>,
        file: Option<String>,
        tools: Tools,
    ) -> Result<(), String> {
        {
            let slots = lock(&self.shared.slots);
            if let Some(slot) = slots.get(id)
                && (slot.status().is_alive() || slot.install.is_running())
            {
                return Err("Shut the machine down before starting over.".into());
            }
        }
        let machines = &self.shared.config.machines;
        let existing = store::find(machines, id)?;
        let folder = Path::new(&existing.folder);
        let guest = match guest_override {
            Some(word) => {
                Guest::from_name(word).ok_or_else(|| format!("{word} is not a guest this can install."))?
            }
            None => state::load(folder).map(|prev| prev.guest).unwrap_or_else(|| {
                if existing.kind == crate::launch::WINDOWS { Guest::Windows } else { Guest::Ubuntu }
            }),
        };
        if guest == Guest::Windows && file.is_none() {
            return Err("Choose the Windows 11 installer (.iso) to start over.".into());
        }
        let custom_account = validate_tools(guest, &tools)?;
        let cores = tools.sizes.cores.unwrap_or(existing.cores);
        let memory_mb = tools.sizes.memory_mb.unwrap_or(existing.memory_mb);
        let existing_disk_gb =
            fs::metadata(&existing.disk).ok().map(|meta| (meta.len() / (1024 * 1024 * 1024)).max(32));
        let disk_gb = tools.sizes.disk_gb.or(existing_disk_gb).unwrap_or(default_sizes(guest, 4).2);

        reset_machine(folder, guest, cores, memory_mb)?;

        let source = file.map_or(Source::Download, |path| Source::File { path });
        let info = prepare_install_info(id, guest, source, disk_gb, custom_account, &tools);
        {
            let mut slots = lock(&self.shared.slots);
            let slot = slots.entry(id.to_string()).or_default();
            slot.status = None;
            slot.install.tools = tools;
            slot.install.info = Some(info.clone());
        }
        let _ = state::save(folder, &info);
        self.publish_install(id, info);
        self.spawn_install(id);
        Ok(())
    }
}

fn wipe_machine_state(folder: &Path) -> Result<(), String> {
    for name in FILES_TO_WIPE {
        let path = folder.join(name);
        if path.exists() {
            fs::remove_file(&path).map_err(|e| format!("Cannot remove {}: {e}", path.display()))?;
        }
    }
    for dir in DIRS_TO_WIPE {
        let path = folder.join(dir);
        if path.exists() {
            fs::remove_dir_all(&path).map_err(|e| format!("Cannot remove {}: {e}", path.display()))?;
        }
    }
    Ok(())
}

fn reset_machine(folder: &Path, guest: Guest, cores: u32, memory_mb: u64) -> Result<(), String> {
    let path = folder.join(MACHINE_FILE);
    let text = store::read_settings(&path).map_err(|e| format!("Cannot read {MACHINE_FILE}: {e}"))?;
    let mut settings: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("{MACHINE_FILE} is not valid: {e}"))?;
    let Some(object) = settings.as_object_mut() else {
        return Err(format!("{MACHINE_FILE} is not valid."));
    };
    for key in TRANSIENT_KEYS {
        object.remove(key);
    }
    // Keys older versions wrote for a choice of graphics device; a fresh install has none.
    for key in ["option_rom", "graphics", "graphics_device", "default_graphics_device", "guest_graphics"] {
        object.remove(key);
    }
    object.insert("kind".into(), guest.machine_kind().into());
    object.insert("cores".into(), cores.into());
    object.insert("memory_mb".into(), memory_mb.into());
    object.insert("disk".into(), "disk.img".into());
    object.insert("firmware_code".into(), "code.fd".into());
    object.insert("firmware_vars".into(), "vars.fd".into());
    // Prepare the replacement before deleting a disk. Even a small edit can push
    // a hand-written file over the limit when it is formatted for saving.
    let staged = tempfile::tempdir_in(folder).map_err(|e| format!("Cannot prepare {MACHINE_FILE}: {e}"))?;
    crate::create::write_settings(staged.path(), &settings)
        .map_err(|e| format!("Cannot write {MACHINE_FILE}: {e}"))?;
    wipe_machine_state(folder)?;
    fs::rename(staged.path().join(MACHINE_FILE), path)
        .map_err(|e| format!("Cannot replace {MACHINE_FILE}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{Config, InstallConfig};
    use crate::install::machine::create_machine;
    use std::time::Duration;

    #[test]
    fn wipe_and_reset_preserves_user_flags_and_clears_transient_install_files() {
        let root = std::env::temp_dir().join(format!("gh-start-over-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let machines = root.join("Machines");
        fs::create_dir_all(&machines).unwrap();
        let id = create_machine(&machines, "Win", Guest::Windows, 4, 8192).unwrap();
        let folder = machines.join(&id);
        let mut settings: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(folder.join(MACHINE_FILE)).unwrap()).unwrap();
        settings["start_with_pc"] = true.into();
        settings["installer"] = "/tmp/old.iso".into();
        settings["manual_linux"] = true.into();
        write_json(&folder.join(MACHINE_FILE), &settings).unwrap();
        fs::write(folder.join("disk.img"), "old").unwrap();
        fs::create_dir_all(folder.join("snapshots")).unwrap();
        fs::write(folder.join("snapshots/1.img"), "snap").unwrap();

        let tools = [
            "driver-update.json",
            "driver-update-last.json",
            "start-task.txt",
            "helper-version.txt",
            "clipboard-parts.json",
        ];
        for file in tools {
            fs::write(folder.join(file), "old").unwrap();
        }
        reset_machine(&folder, Guest::Ubuntu, 2, 4096).unwrap();
        for file in tools {
            assert!(!folder.join(file).exists(), "{file}");
        }

        assert!(!folder.join("disk.img").exists());
        assert!(!folder.join("snapshots").exists());
        let updated: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(folder.join(MACHINE_FILE)).unwrap()).unwrap();
        assert_eq!(updated["start_with_pc"], true);
        assert_eq!(updated["kind"], "linux");
        assert_eq!(updated["cores"], 2);
        assert!(updated.get("installer").is_none());
        assert!(updated.get("manual_linux").is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_reinstall_keeps_the_disk_when_the_new_settings_do_not_fit() {
        let dir = tempfile::tempdir().unwrap();
        let disk = dir.path().join("disk.img");
        let file = dir.path().join(MACHINE_FILE);
        fs::write(&disk, "original").unwrap();
        let settings = serde_json::json!({"future": "x".repeat(store::MAX_SETTINGS_BYTES - 64)}).to_string();
        fs::write(&file, &settings).unwrap();
        let error = reset_machine(dir.path(), Guest::Ubuntu, 2, 4096).unwrap_err();
        assert!(error.contains("Cannot write machine.json"));
        assert_eq!(fs::read_to_string(file).unwrap(), settings);
        assert_eq!(fs::read_to_string(disk).unwrap(), "original");
    }

    #[test]
    fn start_over_refuses_running_machine_and_missing_windows_iso() {
        let root = std::env::temp_dir().join(format!("gh-start-over-guard-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let machines = root.join("Machines");
        fs::create_dir_all(&machines).unwrap();
        let id = create_machine(&machines, "Win", Guest::Windows, 4, 8192).unwrap();
        let agent = Agent::new(Config {
            machines: machines.clone(),
            qemu: None,
            native_vmm: None,
            rmhost: None,
            pvg_host: None,
            share: None,
            vdec: None,
            install: InstallConfig { fake: true, driver_dir: None, firmware_dir: None },
            signed: false,
            shutdown_timeout: Duration::from_secs(5),
            second_press_after: Duration::from_millis(200),
            start_timeout: Duration::from_secs(5),
        });
        assert!(agent.start_over(&id, Some("windows"), None, Tools::default()).unwrap_err().contains("iso"));
        lock(&agent.shared.slots).entry(id.clone()).or_default().status = Some(crate::state::Status::Running);
        assert!(agent.start_over(&id, Some("ubuntu"), None, Tools::default()).unwrap_err().contains("Shut"));
        let _ = fs::remove_dir_all(&root);
    }
}
