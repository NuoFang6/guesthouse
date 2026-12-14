// SPDX-License-Identifier: GPL-2.0-or-later
//! Shared folder launch preparation inside the agent.

use super::Agent;
use crate::launch::{self, Launch, ShareWay, SharedFolder};
use crate::store::Machine;
use crate::tools::{self, Places, Tool};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

impl Agent {
    /// Populates `launch.shared_folder` (and builds a fresh Windows drive-mapping stick when
    /// needed) if `machine` has a shared folder configured.
    pub(super) fn resolve_shared_folder(
        &self,
        id: &str,
        machine: &Machine,
        qemu: &Path,
        share_program: Option<&str>,
        launch: &mut Launch,
    ) -> Result<(), String> {
        let Some(folder) = machine.shared_folder.as_deref().filter(|path| !path.is_empty()) else {
            return Ok(());
        };
        let all = crate::store::list(&self.shared.config.machines)
            .map(|listing| listing.machines)
            .unwrap_or_default();
        if let Some(problem) = crate::share::share_problem(self.shared.config.machines.parent(), &all, folder)
        {
            return Err(problem);
        }
        match launch.kind.as_str() {
            launch::WINDOWS => {
                let program = match share_program.filter(|path| !path.is_empty()) {
                    Some(path) => PathBuf::from(path),
                    None => match &self.shared.config.share {
                        Some(path) => path.clone(),
                        None => {
                            tools::locate(
                                Tool::Share,
                                &Places::on_this_mac(Tool::Share, None, None, self.shared.config.signed),
                            )?
                            .path
                        }
                    },
                };
                let key = crate::share::share_key(Path::new(&machine.folder))
                    .map_err(|e| format!("cannot prepare shared folder key: {e}"))?;
                let socket = crate::probe::webdav_socket(qemu, &program);
                launch.shared_folder = Some(SharedFolder {
                    path: PathBuf::from(folder),
                    read_only: machine.shared_folder_read_only,
                    way: ShareWay::WebDav { program, key: key.clone(), socket },
                });
                if launch.stick.is_none() {
                    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
                    match crate::share::prepare_windows_share_stick(&launch.run_dir, &key, now) {
                        Ok(stick) => launch.stick = Some(stick),
                        Err(err) => {
                            eprintln!("guesthouse-agent: {id}: share stick not created: {err}");
                        }
                    }
                }
                Ok(())
            }
            launch::LINUX => {
                if !crate::probe::qemu_has_virtfs(qemu) {
                    return Err(
                        "This QEMU build does not support virtio-9p shared folders (--enable-virtfs). Rebuild QEMU or clear the machine's shared folder."
                            .to_string(),
                    );
                }
                launch.shared_folder = Some(SharedFolder {
                    path: PathBuf::from(folder),
                    read_only: machine.shared_folder_read_only,
                    way: ShareWay::Virtio9p { mount_tag: launch::SHARE_MOUNT_TAG.to_string() },
                });
                Ok(())
            }
            _ => Err("Shared folders are supported for Windows and Linux machines only.".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{Config, InstallConfig};
    use crate::store;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let root =
                std::env::temp_dir().join(format!("gh-agent-share-{name}-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn fake_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn setup_machine(root: &Path, id: &str, kind: &str, shared: &Path) -> (PathBuf, Machine) {
        let machines = root.join("Support/Machines");
        let machine_dir = machines.join(id);
        fs::create_dir_all(&machine_dir).unwrap();
        for f in ["disk.img", "code.fd", "vars.fd"] {
            fs::write(machine_dir.join(f), "").unwrap();
        }
        let json = serde_json::json!({
            "name": id,
            "kind": kind,
            "cores": 2,
            "memory_mb": 2048,
            "disk": "disk.img",
            "firmware_code": "code.fd",
            "firmware_vars": "vars.fd",
            "shared_folder": shared.display().to_string(),
            "shared_folder_read_only": true,
        });
        fs::write(machine_dir.join(store::MACHINE_FILE), json.to_string()).unwrap();
        let machine = store::find(&machines, id).unwrap();
        (machines, machine)
    }

    #[test]
    fn resolves_windows_webdav_and_linux_9p_shares() {
        let scratch = Scratch::new("both");
        let shared = scratch.0.join("Shared");
        fs::create_dir_all(&shared).unwrap();
        let fake_share = fake_script(&scratch.0, "guesthouse-share", "exit 0");
        let no_9p_qemu = fake_script(&scratch.0, "qemu-no-9p", "echo 'name \"pvg-fwd\"'");
        let yes_9p_qemu = fake_script(&scratch.0, "qemu-yes-9p", "echo 'name \"virtio-9p-pci\"'");

        let (machines, win) = setup_machine(&scratch.0, "win", "windows", &shared);
        let agent = Agent::new(Config {
            machines: machines.clone(),
            qemu: Some(yes_9p_qemu.clone()),
            rmhost: None,
            pvg_host: None,
            share: Some(fake_share.clone()),
            vdec: None,
            install: InstallConfig::default(),
            signed: false,
            shutdown_timeout: Duration::from_secs(5),
            second_press_after: Duration::from_secs(1),
            start_timeout: Duration::from_secs(5),
        });
        let mut win_launch = win.launch.clone().unwrap();
        agent.resolve_shared_folder("win", &win, &no_9p_qemu, None, &mut win_launch).unwrap();
        assert!(matches!(
            win_launch.shared_folder,
            Some(SharedFolder { read_only: true, way: ShareWay::WebDav { .. }, .. })
        ));
        assert_eq!(launch::qemu_env(&win_launch).len(), 3);

        let (_, lin) = setup_machine(&scratch.0, "lin", "linux", &shared);
        let mut lin_launch = lin.launch.clone().unwrap();
        assert!(agent.resolve_shared_folder("lin", &lin, &no_9p_qemu, None, &mut lin_launch).is_err());
        agent.resolve_shared_folder("lin", &lin, &yes_9p_qemu, None, &mut lin_launch).unwrap();
        assert!(matches!(
            lin_launch.shared_folder,
            Some(SharedFolder { read_only: true, way: ShareWay::Virtio9p { .. }, .. })
        ));
    }
}
