// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Out-of-process `guesthouse-kosm-helper` lifecycle supervisor for native `guesthouse-vmm`.
//!
//! Spawns zero-entitlement helper processes (`fs-supervisor`, `audio-helper`, `net-helper`)
//! before launching `guesthouse-vmm` so the hypervisor can run inside strict `(deny default)`
//! Seatbelt confinement even on full online Linux desktops with shared folders and audio.

use crate::launch::{self, Launch, ShareWay, SharedFolder};
use crate::process::{self, Pid};
use crate::vmm::native::NativeHelperSockets;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub(super) const FSD_SUP_SOCK: &str = "fsd-sup.sock";
pub(super) const AUDIO_SUP_SOCK: &str = "audio-sup.sock";
pub(super) const NET_SUP_SOCK: &str = "net-sup.sock";
pub(super) const USB_SUP_SOCK: &str = "usb-sup.sock";
pub(super) const MIC_SOCK: &str = "mic.sock";

const FS_SUP_PID: &str = "fs-supervisor.pid";
const AUDIO_SUP_PID: &str = "audio-helper.pid";
const NET_SUP_PID: &str = "net-helper.pid";
const USB_SUP_PID: &str = "usb-helper.pid";

const ALL_PID_FILES: [&str; 4] = [FS_SUP_PID, AUDIO_SUP_PID, NET_SUP_PID, USB_SUP_PID];
const ALL_SOCK_FILES: [&str; 5] = [FSD_SUP_SOCK, AUDIO_SUP_SOCK, NET_SUP_SOCK, USB_SUP_SOCK, MIC_SOCK];

/// Debug opt-out forcing in-process Kosm-Bus helpers inside `guesthouse-vmm` (`1` disables split).
const INPROCESS_HELPERS_ENV: &str = "GUESTHOUSE_VMM_INPROCESS_HELPERS";
const HELPER_READY_TIMEOUT: Duration = Duration::from_secs(3);
const HELPER_STOP_TIMEOUT: Duration = Duration::from_secs(2);
const VIRTIO_NET_DEFAULT_QUEUES: u16 = 1;
const VIRTIO_NET_DEFAULT_MTU: u32 = 1500;
const MISSING_HELPER_ERROR: &str = "guesthouse-kosm-helper was not found beside guesthouse-vmm; refusing to run host services unsandboxed inside the VMM.";

struct HelperPlan<'a> {
    fs_share: Option<&'a SharedFolder>,
    audio_active: bool,
    net_active: bool,
    kosm_net_active: bool,
}

impl<'a> HelperPlan<'a> {
    fn from_launch(launch: &'a Launch) -> Self {
        let linux = launch.kind == launch::LINUX;
        let services = launch.kosm_bus_services;
        let fs_share = if linux && launch.kosm_bus && services.fs {
            match &launch.shared_folder {
                Some(share @ SharedFolder { way: ShareWay::VirtioFs { .. }, .. }) => Some(share),
                _ => None,
            }
        } else {
            None
        };
        let net_active = matches!(
            launch.network.mode,
            crate::network::NetworkMode::Nat | crate::network::NetworkMode::Bridged
        );
        let kosm_net_active =
            launch.kosm_bus && services.net && launch.network.mode == crate::network::NetworkMode::Nat;
        let audio_active = launch.kosm_bus && services.audio && launch.sound;
        Self { fs_share, audio_active, net_active, kosm_net_active }
    }

    fn needs_any(&self) -> bool {
        self.fs_share.is_some() || self.audio_active || self.net_active
    }
}

fn inprocess_helpers_enabled(signed: bool) -> bool {
    !signed
        && crate::environment::development(INPROCESS_HELPERS_ENV)
            .and_then(|v| v.into_string().ok())
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"))
}

fn resolve_helper_bin(vmm_bin: &Path, launch: &Launch, signed: bool) -> Result<Option<PathBuf>, String> {
    let plan = HelperPlan::from_launch(launch);
    if !plan.needs_any() {
        return Ok(None);
    }
    if inprocess_helpers_enabled(signed) {
        return Ok(None);
    }
    crate::tools::find_kosm_helper(Some(vmm_bin), signed)
        .map(Some)
        .ok_or_else(|| MISSING_HELPER_ERROR.to_owned())
}

fn optional_usb_helper_bin(vmm_bin: &Path, signed: bool) -> Option<PathBuf> {
    if inprocess_helpers_enabled(signed) {
        return None;
    }
    crate::tools::find_kosm_helper(Some(vmm_bin), signed)
}

/// Validates before launching auxiliary processes that `guesthouse-kosm-helper` is available
/// whenever NAT networking, Kosm-Audio, or VirtIO-FS requires an out-of-process helper.
pub(super) fn preflight(vmm_bin: &Path, launch: &Launch, signed: bool) -> Result<(), String> {
    resolve_helper_bin(vmm_bin, launch, signed).map(|_| ())
}

struct ManagedHelper {
    name: &'static str,
    child: Child,
    sockets: Vec<PathBuf>,
    pid_file: PathBuf,
}

/// The `guesthouse-kosm-helper` processes recorded in `run_dir`.
pub(super) fn named(run_dir: &Path) -> Vec<Pid> {
    ALL_PID_FILES.iter().filter_map(|name| process::read_file(&run_dir.join(name))).collect()
}

/// Terminates any surviving `guesthouse-kosm-helper` processes recorded in `run_dir`
/// and removes their PID and socket files. Safe to call when no helpers are left.
pub(super) fn stop_leftovers(run_dir: &Path) {
    let mut left = named(run_dir);
    left.retain(process::terminate);
    // Each removes its socket as it goes: not the one of a start that follows at once.
    let deadline = Instant::now() + HELPER_STOP_TIMEOUT;
    while left.iter().any(process::is_running) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(15));
    }
    for name in ALL_PID_FILES.iter().chain(&ALL_SOCK_FILES) {
        let _ = fs::remove_file(run_dir.join(name));
    }
}

/// Owns all out-of-process `guesthouse-kosm-helper` child processes for a running native VM
/// and tears them down cleanly when dropped after `guesthouse-vmm` exits.
pub(super) struct KosmHelperGuard {
    children: Vec<ManagedHelper>,
    fs_sock: Option<PathBuf>,
    audio_sock: Option<PathBuf>,
    net_sock: Option<PathBuf>,
    usb_sock: Option<PathBuf>,
}

impl KosmHelperGuard {
    pub(super) fn empty() -> Self {
        Self { children: Vec::new(), fs_sock: None, audio_sock: None, net_sock: None, usb_sock: None }
    }

    pub(super) fn sockets(&self) -> NativeHelperSockets<'_> {
        NativeHelperSockets {
            fs: self.fs_sock.as_deref(),
            audio: self.audio_sock.as_deref(),
            net: self.net_sock.as_deref(),
            usb: self.usb_sock.as_deref(),
        }
    }

    /// Discovers `guesthouse-kosm-helper` beside `vmm_bin` and starts the needed helpers
    /// (`fs-supervisor`, `audio-helper`, `net-helper`) plus optional `usb-helper` for `launch`.
    ///
    /// Fails closed whenever at least one required helper is needed (NAT/bridged networking,
    /// Kosm-Audio, or VirtIO-FS) and `guesthouse-kosm-helper` is missing. When no required helper
    /// is needed (offline VM without VirtIO-FS or Kosm-Audio), still starts optional `usb-helper`
    /// if `guesthouse-kosm-helper` is present, or returns an empty guard cleanly if absent or when
    /// debug-only `GUESTHOUSE_VMM_INPROCESS_HELPERS=1` opts out.
    pub(super) fn start(
        vmm_bin: &Path,
        launch: &Launch,
        run_dir: &Path,
        signed: bool,
    ) -> Result<Self, String> {
        let plan = HelperPlan::from_launch(launch);
        let required_helper_bin = resolve_helper_bin(vmm_bin, launch, signed)?;

        let mut guard = Self::empty();
        if let Some(helper_bin) = required_helper_bin.as_deref() {
            if let Some(SharedFolder {
                path,
                read_only,
                quarantine,
                way: ShareWay::VirtioFs { project_files, cache_ms, .. },
            }) = plan.fs_share
            {
                let sock = run_dir.join(FSD_SUP_SOCK);
                let mut args = vec![
                    "fs-supervisor".to_owned(),
                    "--sock".to_owned(),
                    sock.display().to_string(),
                    "--share-path".to_owned(),
                    path.display().to_string(),
                    "--tag".to_owned(),
                    launch::VIRTIOFS_TAG.to_owned(),
                    "--writable".to_owned(),
                    bool01(!*read_only),
                    "--project".to_owned(),
                    bool01(*project_files),
                    "--noflush".to_owned(),
                    "0".to_owned(),
                    "--quarantine".to_owned(),
                    bool01(*quarantine && !*read_only),
                    "--cache-ms".to_owned(),
                    cache_ms.to_string(),
                ];
                if let Some(fsd) = launch.kosm_fs_bin.as_deref() {
                    args.push("--fsd-bin".to_owned());
                    args.push(fsd.display().to_string());
                }
                let pid_file = run_dir.join(FS_SUP_PID);
                let child =
                    spawn_one(helper_bin, "fs-supervisor", &args, run_dir, &sock, &pid_file, "fsd-sup.log")?;
                guard.children.push(ManagedHelper {
                    name: "fs-supervisor",
                    child,
                    sockets: vec![sock.clone()],
                    pid_file,
                });
                guard.fs_sock = Some(sock);
            }

            if plan.audio_active {
                let sock = run_dir.join(AUDIO_SUP_SOCK);
                let mic_sock = run_dir.join(MIC_SOCK);
                let args = vec![
                    "audio-helper".to_owned(),
                    "--sock".to_owned(),
                    sock.display().to_string(),
                    "--mic-sock".to_owned(),
                    mic_sock.display().to_string(),
                    "--rate".to_owned(),
                    launch::KOSM_BUS_DEFAULT_AUDIO_RATE.to_string(),
                    "--channels".to_owned(),
                    launch::KOSM_BUS_DEFAULT_AUDIO_CHANNELS.to_string(),
                    "--volume".to_owned(),
                    launch::KOSM_BUS_DEFAULT_AUDIO_VOLUME.to_string(),
                    "--muted".to_owned(),
                    "0".to_owned(),
                    "--capture".to_owned(),
                    "1".to_owned(),
                ];
                let pid_file = run_dir.join(AUDIO_SUP_PID);
                let child = spawn_one(
                    helper_bin,
                    "audio-helper",
                    &args,
                    run_dir,
                    &sock,
                    &pid_file,
                    "audio-helper.log",
                )?;
                guard.children.push(ManagedHelper {
                    name: "audio-helper",
                    child,
                    sockets: vec![sock.clone(), mic_sock],
                    pid_file,
                });
                guard.audio_sock = Some(sock);
            }

            if plan.net_active {
                let sock = run_dir.join(NET_SUP_SOCK);
                let mac = launch
                    .network
                    .mac
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(crate::network::DEFAULT_MAC);
                let (queues, mtu) = if plan.kosm_net_active {
                    (launch::KOSM_BUS_DEFAULT_NET_QUEUES, launch::KOSM_BUS_DEFAULT_NET_MTU)
                } else {
                    (VIRTIO_NET_DEFAULT_QUEUES, VIRTIO_NET_DEFAULT_MTU)
                };
                let mut args = vec![
                    "net-helper".to_owned(),
                    "--sock".to_owned(),
                    sock.display().to_string(),
                    "--mac".to_owned(),
                    mac.to_owned(),
                    "--queues".to_owned(),
                    queues.to_string(),
                    "--mtu".to_owned(),
                    mtu.to_string(),
                    "--host-loopback".to_owned(),
                    "0".to_owned(),
                ];
                if launch.network.mode == crate::network::NetworkMode::Bridged {
                    let iface = launch
                        .network
                        .bridge_interface
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| "Bridged networking needs a host interface.".to_owned())?;
                    args.push("--bridge-interface".to_owned());
                    args.push(iface.to_owned());
                } else {
                    for fwd in &launch.network.forwards {
                        args.push("--hostfwd".to_owned());
                        args.push(format!("{}:{}:{}", fwd.protocol.name(), fwd.host, fwd.guest));
                    }
                    if matches!(
                        &launch.shared_folder,
                        Some(SharedFolder { way: ShareWay::WebDav { socket: true, .. }, .. })
                    ) {
                        let webdav_sock = run_dir.join(launch::WEBDAV_SOCKET);
                        args.push("--guestfwd".to_owned());
                        args.push(format!(
                            "{}:80:{}",
                            guesthouse_share_core::SHARE_ADDRESS,
                            webdav_sock.display()
                        ));
                    }
                }
                let pid_file = run_dir.join(NET_SUP_PID);
                let child =
                    spawn_one(helper_bin, "net-helper", &args, run_dir, &sock, &pid_file, "net-helper.log")?;
                guard.children.push(ManagedHelper {
                    name: "net-helper",
                    child,
                    sockets: vec![sock.clone()],
                    pid_file,
                });
                guard.net_sock = Some(sock);
            }
        }

        if let Some(helper_bin) = required_helper_bin.or_else(|| optional_usb_helper_bin(vmm_bin, signed)) {
            let sock = run_dir.join(USB_SUP_SOCK);
            let pid_file = run_dir.join(USB_SUP_PID);
            let vmm_pid_file = run_dir.join(crate::vmm::NATIVE_PID_FILE);
            let args = vec![
                "usb-helper".to_owned(),
                "--sock".to_owned(),
                sock.display().to_string(),
                "--vmm-pid-file".to_owned(),
                vmm_pid_file.display().to_string(),
            ];
            match spawn_one(&helper_bin, "usb-helper", &args, run_dir, &sock, &pid_file, "usb-helper.log") {
                Ok(child) => {
                    guard.children.push(ManagedHelper {
                        name: "usb-helper",
                        child,
                        sockets: vec![sock.clone()],
                        pid_file,
                    });
                    guard.usb_sock = Some(sock);
                }
                Err(err) => {
                    eprintln!("guesthouse-agent: optional usb-helper did not start: {err}");
                }
            }
        }

        Ok(guard)
    }
}

impl Drop for KosmHelperGuard {
    fn drop(&mut self) {
        for helper in &self.children {
            // SAFETY: positive child PID owned by this process; sending SIGTERM triggers clean exit.
            unsafe {
                libc::kill(helper.child.id() as libc::pid_t, libc::SIGTERM);
            }
        }
        let deadline = Instant::now() + HELPER_STOP_TIMEOUT;
        for helper in &mut self.children {
            loop {
                match helper.child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(15)),
                    Ok(None) => {
                        let _ = helper.child.kill();
                        let _ = helper.child.wait();
                        break;
                    }
                    Err(_) => break,
                }
            }
            // The next run may have a helper of its own under these names by now.
            let id = helper.child.id() as i32;
            if process::read_file(&helper.pid_file).is_some_and(|named| named.pid == id) {
                for file in helper.sockets.iter().chain([&helper.pid_file]) {
                    let _ = fs::remove_file(file);
                }
            }
            let _ = helper.name;
        }
    }
}

fn bool01(v: bool) -> String {
    if v { "1".to_owned() } else { "0".to_owned() }
}

fn spawn_one(
    helper_bin: &Path,
    name: &'static str,
    args: &[String],
    run_dir: &Path,
    socket: &Path,
    pid_file: &Path,
    log_name: &str,
) -> Result<Child, String> {
    let _ = fs::remove_file(socket);
    let _ = fs::remove_file(pid_file);
    let log = crate::agent_log::output(&run_dir.join(log_name), false)
        .map_err(|e| format!("cannot write {log_name}: {e}"))?;
    let mut cmd = crate::environment::Child::Tool.command(helper_bin);
    cmd.args(args)
        .current_dir(run_dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .process_group(0);
    let mut child = cmd.spawn().map_err(|e| format!("cannot start guesthouse-kosm-helper {name}: {e}"))?;
    let pid = crate::process::identify(child.id() as i32)
        .unwrap_or(crate::process::Pid { pid: child.id() as i32, started: "0.000000".into() });
    let _ = crate::process::write_file(pid_file, &pid);
    let deadline = Instant::now() + HELPER_READY_TIMEOUT;
    while Instant::now() < deadline {
        if socket.exists() {
            return Ok(child);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let _ = fs::remove_file(pid_file);
                return Err(format!("guesthouse-kosm-helper {name} exited early ({status})"));
            }
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = fs::remove_file(pid_file);
                return Err(format!("wait guesthouse-kosm-helper {name}: {e}"));
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    let _ = fs::remove_file(pid_file);
    Err(format!("guesthouse-kosm-helper {name} did not create {}", socket.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn offline_linux_launch(run_dir: &Path) -> Launch {
        Launch {
            kind: launch::LINUX.to_owned(),
            scale: launch::DEFAULT_SCALE,
            keyboard: None,
            sound: false,
            sound_on: false,
            tso: false,
            nested: false,
            large_mtu: false,
            memory_give_back: false,
            host_swap_mb: 0,
            kosm_input: true,
            kosm_bus: true,
            kosm_bus_services: launch::KosmBusServices {
                input: true,
                stream: true,
                fs: true,
                net: true,
                audio: true,
            },
            kosm_fs_bin: None,
            kosm_rom: None,
            hostmem_mb: 0,
            cores: 2,
            memory_mb: 2048,
            disk: run_dir.join("disk.raw"),
            disk_flush: launch::DiskFlush::Fsync,
            system_disk_virtio: true,
            firmware_code: run_dir.join("code.fd"),
            firmware_vars: run_dir.join("vars.fd"),
            stick: None,
            manual_linux: false,
            installer: None,
            disk_first: true,
            disc: None,
            answer_disc: None,
            installer_boot: None,
            modes: vec!["1280x800@60".to_owned()],
            frame_name: "test.frame".to_owned(),
            run_dir: run_dir.to_path_buf(),
            control_socket: run_dir.join("control.sock"),
            input_socket: run_dir.join("input.sock"),
            remote_socket: run_dir.join("remote.sock"),
            clipboard_socket: run_dir.join("clipboard.sock"),
            guest_agent_socket: run_dir.join("agent.sock"),
            app_windows_socket: None,
            host_socket: run_dir.join("host.sock"),
            host_control: run_dir.join("host-control.sock"),
            shared_folder: None,
            extra_disks: Vec::new(),
            network: crate::network::NetworkSettings {
                mode: crate::network::NetworkMode::None,
                mac: None,
                forwards: Vec::new(),
                bridge_interface: None,
            },
            tpm_state: None,
            tpm_socket: None,
            secure_boot: false,
            vmm: crate::vmm::VmmPreference::Auto,
        }
    }

    #[test]
    fn offline_linux_vm_skips_required_helpers_but_runs_optional_usb_helper() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        let run_dir = dir.path().join("run");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&run_dir).unwrap();
        let vmm_bin = bin_dir.join("guesthouse-vmm");
        fs::write(&vmm_bin, b"").unwrap();

        let launch = offline_linux_launch(&run_dir);
        assert!(!HelperPlan::from_launch(&launch).needs_any());

        // Missing helper binary must not fail closed for an offline/silent/no-share VM.
        preflight(&vmm_bin, &launch, true).unwrap();
        assert_eq!(optional_usb_helper_bin(&vmm_bin, true), None);
        let guard = KosmHelperGuard::start(&vmm_bin, &launch, &run_dir, true).unwrap();
        assert_eq!(guard.sockets().fs, None);
        assert_eq!(guard.sockets().audio, None);
        assert_eq!(guard.sockets().net, None);
        assert_eq!(guard.sockets().usb, None);
        drop(guard);

        // When guesthouse-kosm-helper is present beside guesthouse-vmm, usb-helper still starts.
        let helper_bin = bin_dir.join(crate::tools::KOSM_HELPER_BINARY);
        fs::write(
            &helper_bin,
            "#!/bin/sh\n[ \"$1\" = \"usb-helper\" ] || exit 2\n: > \"$3\"\nexec /bin/sleep 30\n",
        )
        .unwrap();
        fs::set_permissions(&helper_bin, fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(optional_usb_helper_bin(&vmm_bin, true), Some(helper_bin));
        let guard = KosmHelperGuard::start(&vmm_bin, &launch, &run_dir, true).unwrap();
        assert_eq!(guard.sockets().fs, None);
        assert_eq!(guard.sockets().audio, None);
        assert_eq!(guard.sockets().net, None);
        assert_eq!(guard.sockets().usb, Some(run_dir.join(USB_SUP_SOCK).as_path()));
        drop(guard);
    }

    #[test]
    fn stop_leftovers_terminates_recorded_helper_and_cleans_pid_and_socket_files() {
        let dir = std::env::temp_dir().join(format!("gh-kosm-leftover-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mut sleeper = std::process::Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let pid = crate::process::identify(sleeper.id() as i32).unwrap();
        crate::process::write_file(&dir.join(AUDIO_SUP_PID), &pid).unwrap();
        fs::write(dir.join(AUDIO_SUP_SOCK), b"").unwrap();
        fs::write(dir.join(MIC_SOCK), b"").unwrap();
        fs::write(dir.join(NET_SUP_PID), b"999999 0.0\n").unwrap();

        stop_leftovers(&dir);

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut exited = false;
        while Instant::now() < deadline {
            if let Ok(Some(_)) = sleeper.try_wait() {
                exited = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        if !exited {
            let _ = sleeper.kill();
        }
        let _ = sleeper.wait();
        assert!(exited, "stop_leftovers must terminate recorded helper");
        for name in ALL_PID_FILES {
            assert!(!dir.join(name).exists(), "{name} should be removed");
        }
        for name in ALL_SOCK_FILES {
            assert!(!dir.join(name).exists(), "{name} should be removed");
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
