// SPDX-License-Identifier: GPL-2.0-or-later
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
pub(super) const MIC_SOCK: &str = "mic.sock";

/// Debug opt-out forcing in-process Kosm-Bus helpers inside `guesthouse-vmm` (`1` disables split).
const INPROCESS_HELPERS_ENV: &str = "GUESTHOUSE_VMM_INPROCESS_HELPERS";
const HELPER_READY_TIMEOUT: Duration = Duration::from_secs(3);
const HELPER_STOP_TIMEOUT: Duration = Duration::from_secs(2);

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
    mic_sock: Option<PathBuf>,
}

impl KosmHelperGuard {
    pub(super) fn empty() -> Self {
        Self { children: Vec::new(), fs_sock: None, audio_sock: None, net_sock: None, mic_sock: None }
    }

    pub(super) fn sockets(&self) -> NativeHelperSockets<'_> {
        NativeHelperSockets {
            fs: self.fs_sock.as_deref(),
            audio: self.audio_sock.as_deref(),
            net: self.net_sock.as_deref(),
        }
    }

    /// Discovers `guesthouse-kosm-helper` beside `vmm_bin` and starts the needed helpers
    /// (`fs-supervisor`, `audio-helper`, `net-helper`) for `launch`.
    ///
    /// Returns an empty guard cleanly if `guesthouse-kosm-helper` is not installed beside
    /// `vmm_bin` (e.g. minimal dev setups or fake-VMM tests) or if `GUESTHOUSE_VMM_INPROCESS_HELPERS=1`.
    pub(super) fn start(
        vmm_bin: &Path,
        launch: &Launch,
        run_dir: &Path,
        signed: bool,
    ) -> Result<Self, String> {
        if !signed
            && matches!(
                std::env::var(INPROCESS_HELPERS_ENV).ok().as_deref().map(str::trim),
                Some("1" | "true" | "on" | "yes")
            )
        {
            return Ok(Self::empty());
        }
        let Some(helper_bin) = crate::tools::find_kosm_helper(Some(vmm_bin), signed) else {
            return Ok(Self::empty());
        };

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
        let net_active =
            launch.kosm_bus && services.net && launch.network.mode == crate::network::NetworkMode::Nat;
        let audio_active = launch.kosm_bus && services.audio && launch.sound;

        let mut guard = Self::empty();
        if let Some(SharedFolder {
            path,
            read_only,
            quarantine,
            way: ShareWay::VirtioFs { project_files, cache_ms, .. },
        }) = fs_share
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

        if audio_active {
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

        if net_active {
            let sock = run_dir.join(NET_SUP_SOCK);
            let mac = launch
                .network
                .mac
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(crate::network::DEFAULT_MAC);
            let mut args = vec![
                "net-helper".to_owned(),
                "--sock".to_owned(),
                sock.display().to_string(),
                "--mac".to_owned(),
                mac.to_owned(),
                "--queues".to_owned(),
                launch::KOSM_BUS_DEFAULT_NET_QUEUES.to_string(),
                "--mtu".to_owned(),
                launch::KOSM_BUS_DEFAULT_NET_MTU.to_string(),
                "--host-loopback".to_owned(),
                "0".to_owned(),
            ];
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
                args.push(format!("{}:80:{}", guesthouse_share_core::SHARE_ADDRESS, webdav_sock.display()));
            }
            let child = spawn_one(&helper_bin, "net-helper", &args, run_dir, &sock, "net-helper.log")?;
            guard.children.push(ManagedHelper { name: "net-helper", child, socket: sock.clone() });
            guard.net_sock = Some(sock);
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
