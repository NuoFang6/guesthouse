// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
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
        if !machine.mac_folders.enabled && machine.shared_folder.is_none() {
            return Ok(());
        }
        let all = crate::store::list(&self.shared.config.machines)
            .map(|listing| listing.machines)
            .map_err(|e| format!("Cannot check machine disks before sharing: {e}"))?;
        let support = self.shared.config.machines.parent();
        let folders = if machine.mac_folders.enabled {
            if launch.kind != launch::WINDOWS || machine.shared_folder.is_some() {
                return Err("Mac Folders require Windows and a free shared drive.".into());
            }
            let home = std::env::var_os("HOME").ok_or("Cannot find the Mac home folder.")?;
            crate::share::folders::resolve(Path::new(&home), support, &all, machine.mac_folders)?
        } else {
            Vec::new()
        };
        let folder = if let Some(first) = folders.first() {
            first.path.to_str().ok_or("Invalid Mac folder path.")?
        } else {
            let Some(folder) = machine.shared_folder.as_deref().filter(|path| !path.is_empty()) else {
                return Ok(());
            };
            if let Some(problem) = crate::share::share_problem(support, &all, folder) {
                return Err(problem);
            }
            folder
        };
        if machine.shared_folder_virtiofs {
            if launch.kind != launch::LINUX {
                return Err("VirtIO-FS requires a Linux guest.".into());
            }
            let path = machine.virtiofs_path(folder)?;
            if !tools::has_virtiofs_helper(qemu) || !crate::probe::qemu_has_device(qemu, "guesthouse-fs-pci")
            {
                return Err("VirtIO-FS needs a compatible QEMU and guesthouse-fsd beside it. Turn off VirtIO-FS to use 9p.".into());
            }
            if !machine.shared_folder_read_only && !crate::probe::qemu_has_virtiofs_property(qemu, "writable")
            {
                return Err("This QEMU cannot write through VirtIO-FS. Turn on Read Only or update QEMU and guesthouse-fsd.".into());
            }
            if machine.share_quarantine
                && !machine.shared_folder_read_only
                && !crate::probe::qemu_has_virtiofs_property(qemu, "quarantine")
            {
                return Err("Quarantine Guest Files requires an updated QEMU and guesthouse-fsd.".into());
            }
            if machine.shared_folder_project_files
                && !crate::probe::qemu_has_virtiofs_property(qemu, "project")
            {
                return Err("This QEMU lacks the VirtIO-FS project property. Turn off Project Files or update QEMU and guesthouse-fsd.".into());
            }
            let has_cache_ms = crate::probe::qemu_has_virtiofs_property(qemu, "cache-ms");
            let cache_ms = if has_cache_ms {
                machine.shared_folder_virtiofs_cache_ms
            } else if machine.shared_folder_virtiofs_cache_ms_explicit
                && machine.shared_folder_virtiofs_cache_ms != 0
            {
                return Err("This QEMU lacks the VirtIO-FS cache-ms property. Set share-cache-ms to 0 or update QEMU and guesthouse-fsd.".into());
            } else {
                0
            };
            let iothread = crate::probe::qemu_has_virtiofs_property(qemu, "iothread");
            launch.shared_folder = Some(SharedFolder {
                path,
                read_only: machine.shared_folder_read_only,
                quarantine: machine.share_quarantine,
                way: ShareWay::VirtioFs {
                    project_files: machine.shared_folder_project_files,
                    cache_ms,
                    iothread,
                },
            });
            return Ok(());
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
                let status = launch.run_dir.join(guesthouse_share_core::drive::STATUS);
                if let Err(e) = std::fs::remove_file(status)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    return Err(format!("Cannot clear the previous drive letter: {e}"));
                }
                let socket = crate::probe::webdav_socket(qemu, &program);
                if !folders.is_empty() && !socket {
                    return Err(
                        "Mac Folders require a QEMU and share server with Unix socket support.".into()
                    );
                }
                launch.shared_folder = Some(SharedFolder {
                    path: PathBuf::from(folder),
                    read_only: machine.shared_folder_read_only,
                    quarantine: machine.share_quarantine,
                    way: ShareWay::WebDav { program, key: key.clone(), socket, folders },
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
                    quarantine: machine.share_quarantine,
                    way: ShareWay::Virtio9p { mount_tag: launch::SHARE_MOUNT_TAG.to_string() },
                });
                Ok(())
            }
            _ => Err("Shared folders are supported for Windows and Linux machines only.".to_string()),
        }
    }

    /// Populates `launch.shared_folder` for a native `guesthouse-vmm` run (VirtIO-FS via Kosm-Bus
    /// for Linux, or WebDAV via `share.sock` + `--net-guestfwd` for Windows).
    pub(super) fn resolve_shared_folder_native(
        &self,
        machine: &Machine,
        vmm_bin: &Path,
        qemu: Option<&Path>,
        launch: &mut Launch,
    ) -> Result<Option<PathBuf>, String> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        self.resolve_shared_folder_native_with_home(machine, vmm_bin, qemu, home.as_deref(), launch)
    }

    fn resolve_shared_folder_native_with_home(
        &self,
        machine: &Machine,
        vmm_bin: &Path,
        qemu: Option<&Path>,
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
                let program = match &self.shared.config.share {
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
    fn resolves_windows_webdav_and_linux_9p_or_virtiofs_shares() {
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
        assert_eq!(launch::qemu_env(&win_launch).len(), 4);
        assert!(launch::qemu_env(&win_launch).contains(&("SHARE_ACCESS", "read-only".into())));
        crate::share::set_quarantine(&machines, "win", true).unwrap();
        let win = store::find(&machines, "win").unwrap();
        let mut next = win.launch.clone().unwrap();
        agent.resolve_shared_folder("win", &win, &no_9p_qemu, None, &mut next).unwrap();
        assert!(launch::qemu_env(&next).contains(&("SHARE_ACCESS", "read-only-quarantine".into())));

        let (_, lin) = setup_machine(&scratch.0, "lin", "linux", &shared);
        let mut lin_launch = lin.launch.clone().unwrap();
        assert!(agent.resolve_shared_folder("lin", &lin, &no_9p_qemu, None, &mut lin_launch).is_err());
        agent.resolve_shared_folder("lin", &lin, &yes_9p_qemu, None, &mut lin_launch).unwrap();
        let args = launch::qemu_args(&lin_launch);
        assert!(
            args.iter()
                .any(|arg| arg.ends_with(",security_model=mapped-xattr,fmode=0600,dmode=0700,readonly=on"))
        );
        assert!(args.iter().any(|arg| arg.ends_with("mount_tag=guesthouse-share")));
        assert!(matches!(
            lin_launch.shared_folder,
            Some(SharedFolder { read_only: true, way: ShareWay::Virtio9p { .. }, .. })
        ));

        let fs_qemu = fake_script(&scratch.0, "qemu-fs", r#"echo 'name "guesthouse-fs-pci"'"#);
        assert!(store::set_share_virtiofs(&machines, "win", true).is_err());
        store::set_share_virtiofs(&machines, "lin", true).unwrap();
        let lin = store::find(&machines, "lin").unwrap();
        assert!(lin.shared_folder_virtiofs);
        assert!(lin.shared_folder_read_only);
        let mut launch = lin.launch.clone().unwrap();
        assert!(agent.resolve_shared_folder("lin", &lin, &fs_qemu, None, &mut launch).is_err());
        fake_script(&scratch.0, "guesthouse-fsd", "exit 0");
        assert!(agent.resolve_shared_folder("lin", &lin, &yes_9p_qemu, None, &mut launch).is_err());
        agent.resolve_shared_folder("lin", &lin, &fs_qemu, None, &mut launch).unwrap();
        assert!(matches!(
            launch.shared_folder,
            Some(SharedFolder {
                read_only: true,
                way: ShareWay::VirtioFs { project_files: false, cache_ms: 0, iothread: false },
                ..
            })
        ));
        store::set_share_read_only(&machines, &lin, false).unwrap();
        let lin = store::find(&machines, "lin").unwrap();
        let mut launch = lin.launch.clone().unwrap();
        assert!(agent.resolve_shared_folder("lin", &lin, &fs_qemu, None, &mut launch).is_err());
        assert!(launch.shared_folder.is_none());
        let rw_qemu = fake_script(
            &scratch.0,
            "qemu-rw",
            r#"
            case "$2" in
                help) echo 'name "guesthouse-fs-pci"' ;;
                guesthouse-fs-pci,help) echo '  writable=<bool> -  (default: false)' ;;
            esac"#,
        );
        agent.resolve_shared_folder("lin", &lin, &rw_qemu, None, &mut launch).unwrap();
        assert!(matches!(
            launch.shared_folder,
            Some(SharedFolder {
                read_only: false,
                way: ShareWay::VirtioFs { project_files: false, cache_ms: 0, iothread: false },
                ..
            })
        ));
        let project_qemu = fake_script(
            &scratch.0,
            "qemu-project",
            r#"
            case "$2" in
                help) echo 'name "guesthouse-fs-pci"' ;;
                guesthouse-fs-pci,help) echo '  writable=<bool>
  project=<bool> -  (default: false)
  cache-ms=<uint32> -  (default: 0)
  iothread=<link<iothread>>' ;;
            esac"#,
        );
        store::set_share_project_files(&machines, &lin, true).unwrap();
        for read_only in [false, true] {
            store::set_share_read_only(&machines, &lin, read_only).unwrap();
            let lin = store::find(&machines, "lin").unwrap();
            let mut launch = lin.launch.clone().unwrap();
            let err = agent.resolve_shared_folder("lin", &lin, &rw_qemu, None, &mut launch).unwrap_err();
            assert!(err.contains("Project Files"));
            assert!(launch.shared_folder.is_none());
            agent.resolve_shared_folder("lin", &lin, &project_qemu, None, &mut launch).unwrap();
            let share = launch.shared_folder.unwrap();
            assert_eq!(share.read_only, read_only);
            assert_eq!(share.way, ShareWay::VirtioFs { project_files: true, cache_ms: 1000, iothread: true });
        }
        let lin = store::find(&machines, "lin").unwrap();
        store::set_share_cache_ms(&machines, &lin, 0).unwrap();
        let uncached = store::find(&machines, "lin").unwrap();
        let mut launch = uncached.launch.clone().unwrap();
        agent.resolve_shared_folder("lin", &uncached, &project_qemu, None, &mut launch).unwrap();
        assert_eq!(
            launch.shared_folder.unwrap().way,
            ShareWay::VirtioFs { project_files: true, cache_ms: 0, iothread: true }
        );
        store::set_share_cache_ms(&machines, &uncached, 2500).unwrap();
        let custom = store::find(&machines, "lin").unwrap();
        let mut launch = custom.launch.clone().unwrap();
        agent.resolve_shared_folder("lin", &custom, &project_qemu, None, &mut launch).unwrap();
        assert_eq!(
            launch.shared_folder.unwrap().way,
            ShareWay::VirtioFs { project_files: true, cache_ms: 2500, iothread: true }
        );
        let no_cache_project_qemu = fake_script(
            &scratch.0,
            "qemu-project-nocache",
            r#"
            case "$2" in
                help) echo 'name "guesthouse-fs-pci"' ;;
                guesthouse-fs-pci,help) echo '  writable=<bool>
  project=<bool> -  (default: false)' ;;
            esac"#,
        );
        let mut launch = custom.launch.clone().unwrap();
        let err = agent
            .resolve_shared_folder("lin", &custom, &no_cache_project_qemu, None, &mut launch)
            .unwrap_err();
        assert!(err.contains("cache-ms"));
        store::set_shared_folder(&machines, "lin", None, false).unwrap();
        let cleared = store::find(&machines, "lin").unwrap();
        assert!(!cleared.shared_folder_virtiofs && cleared.shared_folder_read_only);
        assert!(!cleared.shared_folder_project_files);
        assert!(store::set_share_virtiofs(&machines, "lin", true).is_err());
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
            .resolve_shared_folder_native_with_home(&win, &fake_vmm, None, Some(&home), &mut win_launch)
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
            .resolve_shared_folder_native_with_home(&win, &fake_vmm, None, Some(&home), &mut offline_launch)
            .unwrap_err();
        assert!(err.contains("NAT"), "{err}");

        // Bridged networking also rejects Windows WebDAV share cleanly.
        let mut bridged_launch = win.launch.clone().unwrap();
        bridged_launch.network.mode = crate::network::NetworkMode::Bridged;
        bridged_launch.network.bridge_interface = Some("en0".into());
        let err = agent
            .resolve_shared_folder_native_with_home(&win, &fake_vmm, None, Some(&home), &mut bridged_launch)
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
            .resolve_shared_folder_native_with_home(&win_mf, &fake_vmm, None, Some(&home), &mut mf_launch)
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
            .resolve_shared_folder_native_with_home(&lin, &fake_vmm, None, Some(&home), &mut lin_launch)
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
                Some(&home),
                &mut lin_no_fsd,
            )
            .unwrap_err();
        assert!(err.contains("guesthouse-fsd"), "{err}");

        store::set_share_virtiofs(&machines, "lin", true).unwrap();
        let lin_fs = store::find(&machines, "lin").unwrap();
        let mut lin_fs_launch = lin_fs.launch.clone().unwrap();
        let resolved_fsd = agent
            .resolve_shared_folder_native_with_home(&lin_fs, &fake_vmm, None, Some(&home), &mut lin_fs_launch)
            .unwrap();
        assert_eq!(resolved_fsd, Some(fake_fsd));
        assert!(matches!(
            lin_fs_launch.shared_folder,
            Some(SharedFolder { way: ShareWay::VirtioFs { iothread: true, .. }, .. })
        ));
    }
}
