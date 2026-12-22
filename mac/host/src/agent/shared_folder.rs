// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Shared folder launch preparation inside the agent.

use super::Agent;
use crate::launch::{self, Launch, ShareWay, SharedFolder};
use crate::store::Machine;
use crate::tools::{self, Places, Tool};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

impl Agent {
    /// Populates `launch.shared_folder` for a native `guesthouse-vmm` run (VirtIO-FS via Kosm-Bus
    /// for Linux, or WebDAV via `share.sock` + `--net-guestfwd` for Windows).
    pub(super) fn resolve_shared_folder_native(
        &self,
        machine: &Machine,
        vmm_bin: &Path,
        qemu: Option<&Path>,
        share_program: Option<&str>,
        launch: &mut Launch,
    ) -> Result<Option<PathBuf>, String> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        self.resolve_shared_folder_native_with_home(
            machine,
            vmm_bin,
            qemu,
            share_program,
            home.as_deref(),
            launch,
        )
    }

    fn resolve_shared_folder_native_with_home(
        &self,
        machine: &Machine,
        vmm_bin: &Path,
        qemu: Option<&Path>,
        share_program: Option<&str>,
        home: Option<&Path>,
        launch: &mut Launch,
    ) -> Result<Option<PathBuf>, String> {
        if !machine.mac_folders.enabled && machine.shared_folder.is_none() {
            return Ok(None);
        }
        let all = crate::store::list(&self.shared.config.machines)
            .map(|listing| listing.machines)
            .map_err(|e| format!("Cannot check machine disks before sharing: {e}"))?;
        let support = self.shared.config.machines.parent();
        let folders = if machine.mac_folders.enabled {
            if launch.kind != launch::WINDOWS || machine.shared_folder.is_some() {
                return Err("Mac Folders require Windows and a free shared drive.".into());
            }
            let home = home.ok_or("Cannot find the Mac home folder.")?;
            crate::share::folders::resolve(home, support, &all, machine.mac_folders)?
        } else {
            Vec::new()
        };
        let folder = if let Some(first) = folders.first() {
            first.path.to_str().ok_or("Invalid Mac folder path.")?
        } else {
            let Some(folder) = machine.shared_folder.as_deref().filter(|path| !path.is_empty()) else {
                return Ok(None);
            };
            if let Some(problem) = crate::share::share_problem(support, &all, folder) {
                return Err(problem);
            }
            folder
        };

        match launch.kind.as_str() {
            launch::WINDOWS => {
                if machine.shared_folder_virtiofs {
                    return Err("VirtIO-FS requires a Linux guest.".into());
                }
                if launch.network.mode != crate::network::NetworkMode::Nat {
                    return Err("Windows shared folders require NAT networking.".into());
                }
                let program = match share_program.filter(|path| !path.is_empty()) {
                    Some(path) => PathBuf::from(path),
                    None => match &self.shared.config.share {
                        Some(path) => path.clone(),
                        None => {
                            let sibling = vmm_bin.with_file_name("guesthouse-share");
                            if sibling.is_file() {
                                sibling
                            } else {
                                tools::locate(
                                    Tool::Share,
                                    &Places::on_this_mac(Tool::Share, None, None, self.shared.config.signed),
                                )?
                                .path
                            }
                        }
                    },
                };
                let key = crate::share::share_key(Path::new(&machine.folder))
                    .map_err(|e| format!("cannot prepare shared folder key: {e}"))?;
                let status = launch.run_dir.join(guesthouse_share_core::drive::STATUS);
                if let Err(e) = std::fs::remove_file(status)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    return Err(format!("Cannot clear the previous drive letter: {e}"));
                }
                launch.shared_folder = Some(SharedFolder {
                    path: PathBuf::from(folder),
                    read_only: machine.shared_folder_read_only,
                    quarantine: machine.share_quarantine,
                    way: ShareWay::WebDav { program, key: key.clone(), socket: true, folders },
                });
                if launch.stick.is_none() {
                    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
                    match crate::share::prepare_windows_share_stick(
                        &launch.run_dir,
                        &key,
                        machine.share_drive,
                        now,
                    ) {
                        Ok(stick) => launch.stick = Some(stick),
                        Err(err) => {
                            eprintln!("guesthouse-agent: {}: share stick not created: {err}", machine.id);
                        }
                    }
                }
                Ok(None)
            }
            launch::LINUX => {
                // Auto-promote legacy VirtIO-9p configurations to native VirtIO-FS.
                let path = machine.virtiofs_path_or_resolve(folder)?;
                let fsd = crate::vmm::find_fsd_binary(vmm_bin, qemu).ok_or_else(|| {
                    "VirtIO-FS needs guesthouse-fsd beside guesthouse-vmm to share a Linux folder natively."
                        .to_owned()
                })?;
                launch.shared_folder = Some(SharedFolder {
                    path,
                    read_only: machine.shared_folder_read_only,
                    quarantine: machine.share_quarantine,
                    way: ShareWay::VirtioFs {
                        project_files: machine.shared_folder_project_files,
                        cache_ms: machine.shared_folder_virtiofs_cache_ms,
                        iothread: true,
                    },
                });
                Ok(Some(fsd))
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
    fn resolves_windows_shared_folder_and_mac_folders_for_native_vmm() {
        let scratch = Scratch::new("native-win");
        let shared = scratch.0.join("Shared");
        let home = scratch.0.join("Home");
        fs::create_dir_all(&shared).unwrap();
        fs::create_dir_all(home.join("Desktop")).unwrap();
        fs::create_dir_all(home.join("Documents")).unwrap();
        fs::create_dir_all(home.join("Downloads")).unwrap();

        let helpers = scratch.0.join("Helpers");
        fs::create_dir_all(&helpers).unwrap();
        let fake_vmm = fake_script(&helpers, "guesthouse-vmm", "exit 0");
        let fake_share = fake_script(&helpers, "guesthouse-share", "echo 'guesthouse-share --socket PATH'");
        let fake_fsd = fake_script(&helpers, "guesthouse-fsd", "exit 0");

        let (machines, win) = setup_machine(&scratch.0, "win", "windows", &shared);
        let agent = Agent::new(Config {
            machines: machines.clone(),
            qemu: None,
            native_vmm: None,
            rmhost: None,
            pvg_host: None,
            share: None, // must discover sibling guesthouse-share beside guesthouse-vmm
            vdec: None,
            install: InstallConfig::default(),
            signed: false,
            shutdown_timeout: Duration::from_secs(5),
            second_press_after: Duration::from_secs(1),
            start_timeout: Duration::from_secs(5),
        });

        // 1. Single Windows shared folder resolves to WebDAV socket=true for native guesthouse-vmm.
        let mut win_launch = win.launch.clone().unwrap();
        fs::create_dir_all(&win_launch.run_dir).unwrap();
        let fsd = agent
            .resolve_shared_folder_native_with_home(&win, &fake_vmm, None, None, Some(&home), &mut win_launch)
            .unwrap();
        assert!(fsd.is_none());
        let sf = win_launch.shared_folder.as_ref().expect("native Windows WebDAV share populated");
        assert_eq!(sf.path, shared);
        assert!(sf.read_only);
        assert!(matches!(
            &sf.way,
            ShareWay::WebDav { program, socket: true, folders, .. }
                if program == &fake_share && folders.is_empty()
        ));
        assert!(win_launch.stick.as_ref().is_some_and(|p| p.is_file()), "Windows share stick prepared");

        // Offline networking rejects Windows WebDAV share cleanly.
        let mut offline_launch = win.launch.clone().unwrap();
        offline_launch.network.mode = crate::network::NetworkMode::None;
        let err = agent
            .resolve_shared_folder_native_with_home(
                &win,
                &fake_vmm,
                None,
                None,
                Some(&home),
                &mut offline_launch,
            )
            .unwrap_err();
        assert!(err.contains("NAT"), "{err}");

        // Bridged networking also rejects Windows WebDAV share cleanly.
        let mut bridged_launch = win.launch.clone().unwrap();
        bridged_launch.network.mode = crate::network::NetworkMode::Bridged;
        bridged_launch.network.bridge_interface = Some("en0".into());
        let err = agent
            .resolve_shared_folder_native_with_home(
                &win,
                &fake_vmm,
                None,
                None,
                Some(&home),
                &mut bridged_launch,
            )
            .unwrap_err();
        assert!(err.contains("NAT"), "{err}");

        // 2. Windows Mac Folders (Desktop RO, Documents RW) resolves natively with WebDAV socket=true.
        store::set_shared_folder(&machines, "win", None, false).unwrap();
        crate::share::folders::save(
            &machines,
            "win",
            crate::share::folders::Folders {
                enabled: true,
                modes: [
                    crate::share::folders::Mode::ReadOnly,
                    crate::share::folders::Mode::Writable,
                    crate::share::folders::Mode::Hidden,
                ],
            },
        )
        .unwrap();
        let win_mf = store::find(&machines, "win").unwrap();
        let mut mf_launch = win_mf.launch.clone().unwrap();
        fs::create_dir_all(&mf_launch.run_dir).unwrap();
        let fsd = agent
            .resolve_shared_folder_native_with_home(
                &win_mf,
                &fake_vmm,
                None,
                None,
                Some(&home),
                &mut mf_launch,
            )
            .unwrap();
        assert!(fsd.is_none());
        let sf = mf_launch.shared_folder.as_ref().expect("native Mac Folders WebDAV share populated");
        match &sf.way {
            ShareWay::WebDav { program, socket, folders, .. } => {
                assert_eq!(program, &fake_share);
                assert!(*socket);
                assert_eq!(folders.len(), 2);
            }
            other => panic!("expected WebDav, got {other:?}"),
        }
        // Native args builder emits --net-guestfwd for the resolved WebDAV socket share.
        let args = crate::vmm::native::command_args(
            &mf_launch,
            &mf_launch.run_dir,
            None,
            launch::KosmBusServices { input: true, stream: true, fs: false, net: true, audio: false },
        );
        let expected_fwd = format!(
            "{}:80:{}",
            guesthouse_share_core::SHARE_ADDRESS,
            mf_launch.run_dir.join(launch::WEBDAV_SOCKET).display()
        );
        assert!(
            args.windows(2).any(|w| w[0] == "--net-guestfwd" && w[1] == expected_fwd),
            "expected --net-guestfwd {expected_fwd} in {args:?}"
        );

        // 3. Legacy Linux 9p setting auto-promotes to VirtIO-FS when guesthouse-fsd is present,
        //    and errors cleanly if guesthouse-fsd is missing.
        let (_, lin) = setup_machine(&scratch.0, "lin", "linux", &shared);
        let mut lin_launch = lin.launch.clone().unwrap();
        let resolved_fsd = agent
            .resolve_shared_folder_native_with_home(&lin, &fake_vmm, None, None, Some(&home), &mut lin_launch)
            .unwrap();
        assert_eq!(resolved_fsd, Some(fake_fsd.clone()));
        assert!(matches!(
            lin_launch.shared_folder,
            Some(SharedFolder { way: ShareWay::VirtioFs { iothread: true, .. }, .. })
        ));

        let no_fsd_dir = scratch.0.join("NoFsd");
        fs::create_dir_all(&no_fsd_dir).unwrap();
        let fake_vmm_no_fsd = fake_script(&no_fsd_dir, "guesthouse-vmm", "exit 0");
        let mut lin_no_fsd = lin.launch.clone().unwrap();
        let err = agent
            .resolve_shared_folder_native_with_home(
                &lin,
                &fake_vmm_no_fsd,
                None,
                None,
                Some(&home),
                &mut lin_no_fsd,
            )
            .unwrap_err();
        assert!(err.contains("guesthouse-fsd"), "{err}");

        store::set_share_virtiofs(&machines, "lin", true).unwrap();
        let lin_fs = store::find(&machines, "lin").unwrap();
        let mut lin_fs_launch = lin_fs.launch.clone().unwrap();
        let resolved_fsd = agent
            .resolve_shared_folder_native_with_home(
                &lin_fs,
                &fake_vmm,
                None,
                None,
                Some(&home),
                &mut lin_fs_launch,
            )
            .unwrap();
        assert_eq!(resolved_fsd, Some(fake_fsd));
        assert!(matches!(
            lin_fs_launch.shared_folder,
            Some(SharedFolder { way: ShareWay::VirtioFs { iothread: true, .. }, .. })
        ));
    }
}
