// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Out-of-process `guesthouse-kosm-helper` lifecycle supervisor for native `guesthouse-vmm`.
//!
//! Spawns zero-entitlement helper processes (`fs-supervisor`, `audio-helper`, `net-helper`)
//! before launching `guesthouse-vmm` so the hypervisor can run inside strict `(deny default)`
//! Seatbelt confinement even on full online Linux desktops with shared folders and audio.

use crate::launch::{self, Launch, ShareWay, SharedFolder};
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

/// Validates before launching auxiliary processes that `guesthouse-kosm-helper` is available
/// whenever NAT networking, Kosm-Audio, or VirtIO-FS requires an out-of-process helper.
pub(super) fn preflight(vmm_bin: &Path, launch: &Launch, signed: bool) -> Result<(), String> {
    resolve_helper_bin(vmm_bin, launch, signed).map(|_| ())
}

struct ManagedHelper {
    name: &'static str,
    child: Child,
    socket: PathBuf,
}

/// Owns all out-of-process `guesthouse-kosm-helper` child processes for a running native VM
/// and tears them down cleanly when dropped after `guesthouse-vmm` exits.
pub(super) struct KosmHelperGuard {
    children: Vec<ManagedHelper>,
    fs_sock: Option<PathBuf>,
    audio_sock: Option<PathBuf>,
    net_sock: Option<PathBuf>,
    usb_sock: Option<PathBuf>,
    mic_sock: Option<PathBuf>,
}

impl KosmHelperGuard {
    pub(super) fn empty() -> Self {
        Self {
            children: Vec::new(),
            fs_sock: None,
            audio_sock: None,
            net_sock: None,
            usb_sock: None,
            mic_sock: None,
        }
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
    /// (`fs-supervisor`, `audio-helper`, `net-helper`) for `launch`.
    ///
    /// Fails closed whenever at least one helper is needed (NAT networking for either Kosm-Net or
    /// `virtio-net-pci`, Kosm-Audio, or VirtIO-FS) and `guesthouse-kosm-helper` is missing.
    /// Returns an empty guard cleanly when no helper is needed (offline VM without VirtIO-FS or
    /// Kosm-Audio) or when debug-only `GUESTHOUSE_VMM_INPROCESS_HELPERS=1` opts out.
    pub(super) fn start(
        vmm_bin: &Path,
        launch: &Launch,
        run_dir: &Path,
        signed: bool,
    ) -> Result<Self, String> {
        let plan = HelperPlan::from_launch(launch);
        let Some(helper_bin) = resolve_helper_bin(vmm_bin, launch, signed)? else {
            return Ok(Self::empty());
        };

        let mut guard = Self::empty();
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
            let child = spawn_one(&helper_bin, "fs-supervisor", &args, run_dir, &sock, "fsd-sup.log")?;
            guard.children.push(ManagedHelper { name: "fs-supervisor", child, socket: sock.clone() });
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
            let child = spawn_one(&helper_bin, "audio-helper", &args, run_dir, &sock, "audio-helper.log")?;
            guard.children.push(ManagedHelper { name: "audio-helper", child, socket: sock.clone() });
            guard.audio_sock = Some(sock);
            guard.mic_sock = Some(mic_sock);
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
            let child = spawn_one(&helper_bin, "net-helper", &args, run_dir, &sock, "net-helper.log")?;
            guard.children.push(ManagedHelper { name: "net-helper", child, socket: sock.clone() });
            guard.net_sock = Some(sock);
        }

        if let Some(helper_bin) = crate::tools::find_kosm_helper(Some(vmm_bin), signed)
            && !inprocess_helpers_enabled(signed)
        {
            let sock = run_dir.join(USB_SUP_SOCK);
            let args = vec!["usb-helper".to_owned(), "--sock".to_owned(), sock.display().to_string()];
            if let Ok(child) = spawn_one(&helper_bin, "usb-helper", &args, run_dir, &sock, "usb-helper.log") {
                guard.children.push(ManagedHelper { name: "usb-helper", child, socket: sock.clone() });
                guard.usb_sock = Some(sock);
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
            let _ = fs::remove_file(&helper.socket);
            let _ = helper.name;
        }
        if let Some(ref mic) = self.mic_sock {
            let _ = fs::remove_file(mic);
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
    log_name: &str,
) -> Result<Child, String> {
    let _ = fs::remove_file(socket);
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
    let deadline = Instant::now() + HELPER_READY_TIMEOUT;
    while Instant::now() < deadline {
        if socket.exists() {
            return Ok(child);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                return Err(format!("guesthouse-kosm-helper {name} exited early ({status})"));
            }
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("wait guesthouse-kosm-helper {name}: {e}"));
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(format!("guesthouse-kosm-helper {name} did not create {}", socket.display()))
}
