// SPDX-License-Identifier: GPL-2.0-or-later
//! Native `guesthouse-vmm` backend and newline-delimited JSON RPC control client.
//!
//! Wire protocol on `<run_dir>/vmm.sock`:
//! - Each request is one JSON object terminated by `\n`:
//!   `{"op": "status" | "stop" | "cont" | "powerdown" | "reset" | "quit" | "send_key"
//!           | "blockstats" | "audio_mixer" | "disc_change" | "disc_eject", ...}`
//! - Each response is one JSON object terminated by `\n`:
//!   `{"ok": true, ...}` or `{"ok": false, "error": "..."}`.

use super::{FoundProcess, VmmBackend, VmmControl, VmmKind};
use crate::control::{DISC_LOCKED, Stop};
use crate::launch::{self, DiskFlush, KosmBusServices, Launch, ShareWay, SharedFolder};
use crate::link::{HANDSHAKE_TIMEOUT, WRITE_TIMEOUT, connect_long};
use crate::playback::Output;
use crate::state::Ending;
use guesthouse_basics::capped_line::read_capped_line;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::io::{self, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Duration;

/// Stop drains outstanding disk I/O; allow longer than a normal RPC round trip.
const STOP_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum length of a single JSON reply line from `vmm.sock`.
const MAX_REPLY_BYTES: usize = 1 << 20;

/// Runtime control backed by the native `guesthouse-vmm` Unix socket (`<run_dir>/vmm.sock`).
#[derive(Debug, Clone)]
pub struct NativeControl {
    socket: PathBuf,
}

impl NativeControl {
    pub fn new(socket: PathBuf) -> Self {
        Self { socket }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Sends one JSON RPC request and reads the single-line JSON reply with `read_timeout`.
    fn exchange(&self, request: &Value, read_timeout: Duration) -> io::Result<Value> {
        let mut stream = self.connect(read_timeout)?;
        let line = format!("{request}\n");
        stream.write_all(line.as_bytes())?;
        read_reply(&stream)
    }

    fn connect(&self, read_timeout: Duration) -> io::Result<UnixStream> {
        let stream = connect_long(&self.socket)?;
        stream.set_read_timeout(Some(read_timeout))?;
        stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
        Ok(stream)
    }

    /// Single-shot stop without follow-up `status` query, used on tight power-management budgets.
    pub(crate) fn stop_once(&self) -> io::Result<Stop> {
        let mut stream = self.connect(HANDSHAKE_TIMEOUT)?;
        let request = json!({"op": "stop"});
        stream.write_all(format!("{request}\n").as_bytes())?;
        match read_reply(&stream) {
            Ok(reply) => parse_ok(reply).map(|_| Stop::Held),
            Err(error) => Ok(Stop::Unconfirmed(error)),
        }
    }
}

fn read_reply(stream: &UnixStream) -> io::Result<Value> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let line = read_capped_line(&mut reader, MAX_REPLY_BYTES)?.ok_or_else(|| {
        io::Error::new(io::ErrorKind::ConnectionRefused, "guesthouse-vmm closed the socket")
    })?;
    serde_json::from_str(&line)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, format!("invalid vmm reply: {error}")))
}

fn parse_ok(reply: Value) -> io::Result<Value> {
    if reply["ok"].as_bool() == Some(true) {
        return Ok(reply);
    }
    let reason = reply["error"].as_str().unwrap_or("guesthouse-vmm refused the request");
    Err(io::Error::other(reason))
}

fn map_disc_reply(reply: Value) -> Result<(), String> {
    if reply["ok"].as_bool() == Some(true) {
        return Ok(());
    }
    if reply["locked"].as_bool() == Some(true) {
        return Err(DISC_LOCKED.into());
    }
    let why = reply["error"].as_str().unwrap_or("unknown error");
    if why == DISC_LOCKED || why.contains("is locked") {
        Err(DISC_LOCKED.into())
    } else if why.starts_with("Cannot change the disc:") {
        Err(why.into())
    } else {
        Err(format!("Cannot change the disc: {why}"))
    }
}

impl VmmControl for NativeControl {
    fn ping(&self) -> io::Result<()> {
        let reply = self.exchange(&json!({"op": "status"}), HANDSHAKE_TIMEOUT)?;
        parse_ok(reply).map(|_| ())
    }

    fn is_running(&self) -> io::Result<Option<bool>> {
        let reply = parse_ok(self.exchange(&json!({"op": "status"}), HANDSHAKE_TIMEOUT)?)?;
        Ok(reply["running"].as_bool())
    }

    fn stop(&self) -> io::Result<Stop> {
        let mut stream = self.connect(STOP_TIMEOUT)?;
        let request = json!({"op": "stop"});
        stream.write_all(format!("{request}\n").as_bytes())?;
        match read_reply(&stream) {
            Ok(reply) => parse_ok(reply).map(|_| Stop::Held),
            Err(error) => match self.is_running().ok().flatten() {
                Some(false) => Ok(Stop::Held),
                Some(true) => Err(error),
                None => Ok(Stop::Unconfirmed(error)),
            },
        }
    }

    fn cont(&self) -> io::Result<()> {
        let reply = self.exchange(&json!({"op": "cont"}), HANDSHAKE_TIMEOUT)?;
        parse_ok(reply).map(|_| ())
    }

    fn powerdown(&self) -> io::Result<()> {
        let reply = self.exchange(&json!({"op": "powerdown"}), HANDSHAKE_TIMEOUT)?;
        parse_ok(reply).map(|_| ())
    }

    fn reset(&self) -> io::Result<()> {
        let reply = self.exchange(&json!({"op": "reset"}), HANDSHAKE_TIMEOUT)?;
        parse_ok(reply).map(|_| ())
    }

    fn quit(&self) -> io::Result<()> {
        let mut stream = self.connect(HANDSHAKE_TIMEOUT)?;
        let request = json!({"op": "quit"});
        stream.write_all(format!("{request}\n").as_bytes())?;
        // `quit` may close the control socket before sending a reply, which counts as success.
        match read_reply(&stream) {
            Ok(reply) => parse_ok(reply).map(|_| ()),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::BrokenPipe
                        | io::ErrorKind::UnexpectedEof
                ) =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    fn send_key(&self, qcode: &str) -> io::Result<()> {
        let reply = self.exchange(&json!({"op": "send_key", "qcode": qcode}), HANDSHAKE_TIMEOUT)?;
        parse_ok(reply).map(|_| ())
    }

    fn bytes_written(&self) -> io::Result<Option<u64>> {
        let reply = parse_ok(self.exchange(&json!({"op": "blockstats"}), HANDSHAKE_TIMEOUT)?)?;
        Ok(reply["hd_wr_bytes"].as_u64().or_else(|| reply["hd"]["wr_bytes"].as_u64()))
    }

    fn disc_bytes_read(&self) -> io::Result<Option<u64>> {
        let reply = parse_ok(self.exchange(&json!({"op": "blockstats"}), HANDSHAKE_TIMEOUT)?)?;
        Ok(reply["cd_rd_bytes"].as_u64().or_else(|| reply["cd"]["rd_bytes"].as_u64()))
    }

    fn audio_mixer(&self, desired: Option<(u8, bool)>) -> Result<Output, String> {
        let req = match desired {
            Some((level, muted)) => json!({"op": "audio_mixer", "level": level, "muted": muted}),
            None => json!({"op": "audio_mixer"}),
        };
        let reply = self
            .exchange(&req, HANDSHAKE_TIMEOUT)
            .map_err(|_| "The VM sound output is unavailable.".to_string())?;
        let reply = parse_ok(reply).map_err(|e| e.to_string())?;
        let level = reply["level"]
            .as_u64()
            .and_then(|n| u8::try_from(n).ok())
            .ok_or("The VM reported an invalid volume.")?;
        let muted = reply["muted"].as_bool().ok_or("The VM reported an invalid mute state.")?;
        Ok(Output::Mixer { level, muted })
    }

    fn change_disc(&self, path: Option<&str>, force: bool) -> Result<(), String> {
        let req = json!({"op": "disc_change", "path": path, "force": force});
        let reply = self
            .exchange(&req, HANDSHAKE_TIMEOUT)
            .map_err(|error| format!("The disc drive is not ready: {error}"))?;
        map_disc_reply(reply)
    }

    fn ask_guest_to_eject(&self) -> Result<(), String> {
        let reply = self
            .exchange(&json!({"op": "disc_eject"}), HANDSHAKE_TIMEOUT)
            .map_err(|error| format!("The disc drive is not ready: {error}"))?;
        map_disc_reply(reply)
    }
}

/// Environment variable forcing ACPI tables on native `guesthouse-vmm` for Linux testing (`1` enables).
pub const VMM_ACPI_ENV: &str = "GUESTHOUSE_VMM_ACPI";
/// Environment variable selecting `guesthouse-vmm`'s built-in TPM 2.0 backend instead of `swtpm` (`1` enables).
pub const VMM_TPM_BUILTIN_ENV: &str = "GUESTHOUSE_VMM_TPM_BUILTIN";
/// Profil B PCI slot (`00:06.0`/`00:06.1`) used by Windows (`ruxnwddm`) on native `guesthouse-vmm`.
pub const WINDOWS_PVG_SLOT: &str = "0x06";
/// Profil B PCI slot (`00:10.0`/`00:10.1`) used by Linux on native `guesthouse-vmm`.
pub const LINUX_PVG_SLOT: &str = "0x10";
/// SMBIOS Type 11 OEM string telling Linux cloud-init to read the NoCloud seed disc.
const NOCLOUD_SMBIOS_OEM: &str = "ds=nocloud";

fn env_flag_enabled(raw: Option<&str>) -> bool {
    matches!(raw.map(|s| s.trim().to_ascii_lowercase()).as_deref(), Some("1" | "true" | "on" | "yes"))
}

/// Returns whether `GUESTHOUSE_VMM_TPM_BUILTIN` explicitly requests built-in TPM 2.0 emulation.
pub fn tpm_builtin_from_env() -> bool {
    env_flag_enabled(std::env::var(VMM_TPM_BUILTIN_ENV).ok().as_deref())
}

/// Returns whether native `guesthouse-vmm` should attach the Kosm-Bus Profil B PCIe hub
/// (`00:10.1` on Linux, `00:06.1` on Windows). Enabled by default for Linux and Windows;
/// opt-out via `GUESTHOUSE_KOSM_BUS=0`.
pub fn kosm_bus_for(kind: &str) -> bool {
    kosm_bus_for_with_override(kind, std::env::var(launch::KOSM_BUS_ENV).ok().as_deref())
}

pub(crate) fn kosm_bus_for_with_override(kind: &str, env_override: Option<&str>) -> bool {
    if kind != launch::LINUX && kind != launch::WINDOWS {
        return false;
    }
    !matches!(
        env_override.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "false" | "off" | "no")
    )
}

/// Native `guesthouse-vmm` CLI launch builder.
#[derive(Debug, Clone)]
pub struct NativeLaunch<'a> {
    pub launch: &'a Launch,
    pub run_dir: &'a Path,
    pub fsd_bin: Option<&'a Path>,
    pub kosm_services: KosmBusServices,
}

impl<'a> NativeLaunch<'a> {
    pub fn new(
        launch: &'a Launch,
        run_dir: &'a Path,
        fsd_bin: Option<&'a Path>,
        kosm_services: KosmBusServices,
    ) -> Self {
        Self { launch, run_dir, fsd_bin, kosm_services }
    }

    /// Produces the CLI arguments for `guesthouse-vmm`.
    pub fn build_args(&self) -> Vec<String> {
        command_args(self.launch, self.run_dir, self.fsd_bin, self.kosm_services)
    }

    /// Alias for [`Self::build_args`].
    pub fn command_args(&self) -> Vec<String> {
        self.build_args()
    }
}

/// Pure host/env inputs for [`command_args_with_env`], avoiding process env reads in unit tests.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct NativeArgsEnv<'a> {
    pub host_ram_mb: u64,
    pub hostmem_env: Option<&'a str>,
    pub acpi_env: Option<&'a str>,
    pub tpm_builtin_env: Option<&'a str>,
}

/// Builds the frozen CLI arguments for launching native `guesthouse-vmm` for `launch` in `run_dir`.
pub fn command_args(
    launch: &Launch,
    run_dir: &Path,
    fsd_bin: Option<&Path>,
    kosm_services: KosmBusServices,
) -> Vec<String> {
    let host_ram_mb = crate::telemetry::host_total_memory_bytes() / (1024 * 1024);
    let hostmem_env = std::env::var(launch::HOSTMEM_ENV).ok();
    let acpi_env = std::env::var(VMM_ACPI_ENV).ok();
    let tpm_builtin_env = std::env::var(VMM_TPM_BUILTIN_ENV).ok();
    command_args_with_env(
        launch,
        run_dir,
        fsd_bin,
        kosm_services,
        NativeArgsEnv {
            host_ram_mb,
            hostmem_env: hostmem_env.as_deref(),
            acpi_env: acpi_env.as_deref(),
            tpm_builtin_env: tpm_builtin_env.as_deref(),
        },
    )
}

#[cfg(test)]
pub(crate) fn command_args_with_host_ram(
    launch: &Launch,
    run_dir: &Path,
    fsd_bin: Option<&Path>,
    kosm_services: KosmBusServices,
    host_ram_mb: u64,
    hostmem_env: Option<&str>,
) -> Vec<String> {
    command_args_with_env(
        launch,
        run_dir,
        fsd_bin,
        kosm_services,
        NativeArgsEnv { host_ram_mb, hostmem_env, acpi_env: None, tpm_builtin_env: None },
    )
}

pub(crate) fn command_args_with_env(
    launch: &Launch,
    run_dir: &Path,
    fsd_bin: Option<&Path>,
    kosm_services: KosmBusServices,
    env: NativeArgsEnv<'_>,
) -> Vec<String> {
    let mut args = Vec::new();
    let mut push = |flag: &str, value: String| {
        args.push(flag.to_owned());
        args.push(value);
    };
    let bool01 = |v: bool| if v { "1".to_owned() } else { "0".to_owned() };

    let linux = launch.kind == launch::LINUX;
    let windows = launch.kind == launch::WINDOWS;
    let graphics_enabled = !launch.host_socket.as_os_str().is_empty();

    let fs_share = if linux && kosm_services.fs {
        match &launch.shared_folder {
            Some(share @ SharedFolder { way: ShareWay::VirtioFs { .. }, .. }) => Some(share),
            _ => None,
        }
    } else {
        None
    };
    let kosm_fs_active = fs_share.is_some();
    let kosm_net_active =
        kosm_services.net && launch.network.mode == crate::network::NetworkMode::Nat;
    let kosm_audio_active = kosm_services.audio && launch.sound;

    push("--guest", if windows { "windows" } else { "linux" }.to_owned());
    let acpi = windows || env_flag_enabled(env.acpi_env);
    push("--acpi", bool01(acpi));
    push("--smbios", "1".to_owned());
    if linux && !launch.manual_linux && launch.answer_disc.is_some() {
        push("--smbios-oem", NOCLOUD_SMBIOS_OEM.to_owned());
    }

    push("--run-dir", run_dir.display().to_string());
    push("--cpus", launch.cores.to_string());
    push("--memory-mb", launch.memory_mb.to_string());
    push("--code", launch.firmware_code.display().to_string());
    push("--vars", launch.firmware_vars.display().to_string());

    push("--disk", launch.disk.display().to_string());
    for extra in &launch.extra_disks {
        push("--disk", extra.path.display().to_string());
    }
    let disk_controller = if linux && launch.system_disk_virtio { "virtio" } else { "nvme" };
    push("--disk-controller", disk_controller.to_owned());
    push("--disk-serial", "win0".to_owned());
    push("--disk-queues", launch.cores.clamp(1, 4).to_string());
    let flush = match launch.disk_flush {
        DiskFlush::Fsync => "barrier",
        DiskFlush::Full => "full",
        DiskFlush::None => "none",
    };
    push("--disk-flush", flush.to_owned());
    push("--disk-nocache", "0".to_owned());

    if linux && launch.host_swap_mb > 0 {
        push("--ram-swap-mb", launch.host_swap_mb.to_string());
    }

    if launch.network.mode == crate::network::NetworkMode::None {
        push("--no-net", "1".to_owned());
    } else {
        let mac = launch
            .network
            .mac
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(crate::network::DEFAULT_MAC);
        push("--mac", mac.to_owned());
        for fwd in &launch.network.forwards {
            push("--hostfwd", format!("{}:{}:{}", fwd.protocol.name(), fwd.host, fwd.guest));
        }
        let mtu = if kosm_net_active { launch::KOSM_BUS_DEFAULT_NET_MTU } else { 1500 };
        push("--mtu", mtu.to_string());
    }

    if linux {
        push("--fw-cfg", format!("{}={}", launch::SCALE_FILE, launch.scale));
        if let Some(keyboard) = launch.keyboard.as_deref().filter(|k| !k.is_empty()) {
            push("--fw-cfg", format!("{}={keyboard}", launch::KEYBOARD_FILE));
        }
        if launch.tso {
            push("--fw-cfg", format!("{}=1", launch::TSO_FILE));
        }
        if graphics_enabled {
            push("--fw-cfg", format!("{}={}", launch::GRAPHICS_FILE, launch::GRAPHICS_KOSM));
        }
        if let Some(SharedFolder { read_only, .. }) = fs_share {
            let mode = if *read_only { "" } else { "-rw" };
            push("--fw-cfg", format!("{}={}{mode}", launch::SHARE_FILE, launch::VIRTIOFS_TAG));
        }
    }

    push("--tso", bool01(linux && launch.tso));
    push("--balloon", bool01(linux && launch.memory_give_back));
    push("--console-log", run_dir.join("serial.log").display().to_string());
    push("--vmm-sock", run_dir.join(super::NATIVE_CONTROL_SOCKET).display().to_string());
    push("--pid-file", run_dir.join(super::NATIVE_PID_FILE).display().to_string());

    if env_flag_enabled(env.tpm_builtin_env) {
        push("--tpm-builtin", "1".to_owned());
    } else if let Some(tpm_socket) = &launch.tpm_socket {
        let sock = if tpm_socket.parent() == Some(launch.run_dir.as_path()) {
            run_dir
                .join(tpm_socket.file_name().unwrap_or_else(|| OsStr::new(crate::security::TPM_SOCKET)))
        } else {
            tpm_socket.clone()
        };
        push("--tpm-socket", sock.display().to_string());
    }

    push("--pvg-slot", if windows { WINDOWS_PVG_SLOT } else { LINUX_PVG_SLOT }.to_owned());

    if graphics_enabled {
        let pvg_socket = if launch.host_socket.parent() == Some(launch.run_dir.as_path()) {
            run_dir.join(launch.host_socket.file_name().unwrap_or_else(|| OsStr::new("host.sock")))
        } else {
            launch.host_socket.clone()
        };
        push("--pvg-socket", pvg_socket.display().to_string());
        if let Some(rom) = &launch.kosm_rom {
            push("--pvg-rom", rom.display().to_string());
        }
        let explicit = (launch.hostmem_mb > 0).then_some(launch.hostmem_mb);
        let budget = launch::budget_for_launch_with_override(
            &launch.kind,
            true,
            launch.memory_mb,
            launch.host_swap_mb,
            explicit,
            env.host_ram_mb,
            env.hostmem_env,
        );
        push("--pvg-hostmem-mb", budget.hostmem_bar2_mb.to_string());
        push("--pvg-kosm-only", "1".to_owned());
    }

    let mut active_services: Vec<&'static str> = Vec::with_capacity(5);
    if kosm_services.input {
        active_services.push("input");
    }
    if kosm_services.stream {
        active_services.push("stream");
    }
    if kosm_fs_active {
        active_services.push("fs");
    }
    if kosm_net_active {
        active_services.push("net");
    }
    if kosm_audio_active {
        active_services.push("audio");
    }

    if !active_services.is_empty() {
        push("--kosm-bus", active_services.join("+"));
        if let Some(SharedFolder {
            path,
            read_only,
            quarantine,
            way: ShareWay::VirtioFs { project_files, cache_ms, .. },
        }) = fs_share
        {
            push("--fs-path", path.display().to_string());
            if let Some(bin) = fsd_bin.or(launch.kosm_fs_bin.as_deref()) {
                push("--fs-bin", bin.display().to_string());
            }
            push("--fs-tag", launch::VIRTIOFS_TAG.to_owned());
            push("--fs-writable", bool01(!*read_only));
            push("--fs-project", bool01(*project_files));
            push("--fs-noflush", "0".to_owned());
            push("--fs-quarantine", bool01(*quarantine && !*read_only));
            push("--fs-cache-ms", cache_ms.to_string());
        }
        if kosm_net_active {
            push("--net-queues", launch::KOSM_BUS_DEFAULT_NET_QUEUES.to_string());
            push("--net-host-loopback", "0".to_owned());
            if matches!(
                &launch.shared_folder,
                Some(SharedFolder { way: ShareWay::WebDav { socket: true, .. }, .. })
            ) {
                let sock = run_dir.join(launch::WEBDAV_SOCKET);
                push(
                    "--net-guestfwd",
                    format!("{}:80:{}", guesthouse_share_core::SHARE_ADDRESS, sock.display()),
                );
            }
        }
        if kosm_audio_active {
            push("--audio-rate", launch::KOSM_BUS_DEFAULT_AUDIO_RATE.to_string());
            push("--audio-channels", launch::KOSM_BUS_DEFAULT_AUDIO_CHANNELS.to_string());
            push("--audio-volume", launch::KOSM_BUS_DEFAULT_AUDIO_VOLUME.to_string());
            push("--audio-muted", "0".to_owned());
            push("--audio-capture", "0".to_owned());
        }
    }

    args
}

/// Native `guesthouse-vmm` hypervisor backend.
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeBackend;

impl NativeBackend {
    /// Returns whether an executable native `guesthouse-vmm` binary is present at `binary`.
    pub fn is_available(binary: Option<&Path>) -> bool {
        binary.is_some_and(super::is_executable_file)
    }
}

impl VmmBackend for NativeBackend {
    fn kind(&self) -> VmmKind {
        VmmKind::GuesthouseVmm
    }

    fn control(&self, run_dir: &Path) -> Box<dyn VmmControl> {
        Box::new(NativeControl::new(self.control_socket_path(run_dir)))
    }

    fn control_for_socket(&self, socket: PathBuf) -> Box<dyn VmmControl> {
        Box::new(NativeControl::new(socket))
    }

    fn diagnose_child_exit(&self, run_dir: &Path, status: io::Result<ExitStatus>) -> Ending {
        crate::agent::ending::diagnose_child_exit(VmmKind::GuesthouseVmm, run_dir, status)
    }

    fn snapshot_found(&self, run_dir: &Path) -> FoundProcess {
        crate::agent::ending::snapshot_found(VmmKind::GuesthouseVmm, run_dir)
    }

    fn diagnose_found_exit(&self, found: &FoundProcess, run_dir: &Path) -> Ending {
        crate::agent::ending::diagnose_found_exit(found, run_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    #[test]
    fn native_control_handles_full_json_rpc_surface_over_unix_socket() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let sock = dir.path().join("vmm.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        #[derive(Default)]
        struct FakeVmmState {
            running: bool,
            level: u8,
            muted: bool,
            disc: Option<String>,
            locked: bool,
            ops: Vec<String>,
        }

        let state = Arc::new(Mutex::new(FakeVmmState {
            running: true,
            level: 80,
            muted: false,
            ..Default::default()
        }));
        let server_state = Arc::clone(&state);

        let server = thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let req: Value = serde_json::from_str(&line).unwrap();
                let op = req["op"].as_str().unwrap_or_default().to_string();
                let mut st = server_state.lock().unwrap();
                st.ops.push(op.clone());
                let reply = match op.as_str() {
                    "status" => json!({"ok": true, "running": st.running}),
                    "stop" => {
                        st.running = false;
                        json!({"ok": true})
                    }
                    "cont" => {
                        st.running = true;
                        json!({"ok": true})
                    }
                    "powerdown" | "reset" => json!({"ok": true}),
                    "send_key" => {
                        assert_eq!(req["qcode"], "spc");
                        json!({"ok": true})
                    }
                    "blockstats" => json!({"ok": true, "hd_wr_bytes": 123_456, "cd_rd_bytes": 789_012}),
                    "audio_mixer" => {
                        if let Some(lvl) = req["level"].as_u64() {
                            st.level = lvl as u8;
                        }
                        if let Some(m) = req["muted"].as_bool() {
                            st.muted = m;
                        }
                        json!({"ok": true, "level": st.level, "muted": st.muted})
                    }
                    "disc_change" => {
                        let force = req["force"].as_bool().unwrap_or(false);
                        if st.locked && !force {
                            json!({"ok": false, "locked": true, "error": "tray is locked"})
                        } else {
                            st.disc = req["path"].as_str().map(str::to_owned);
                            json!({"ok": true})
                        }
                    }
                    "disc_eject" => {
                        st.locked = false;
                        st.disc = None;
                        json!({"ok": true})
                    }
                    "quit" => {
                        // Simulate a VMM exiting cleanly before flushing a reply.
                        drop(st);
                        return;
                    }
                    other => json!({"ok": false, "error": format!("unknown op: {other}")}),
                };
                drop(st);
                let _ = writeln!(stream, "{reply}");
            }
        });

        let ctrl = NativeControl::new(sock);
        ctrl.ping().unwrap();
        assert_eq!(ctrl.is_running().unwrap(), Some(true));
        assert!(matches!(ctrl.stop().unwrap(), Stop::Held));
        assert_eq!(ctrl.is_running().unwrap(), Some(false));
        ctrl.cont().unwrap();
        assert_eq!(ctrl.is_running().unwrap(), Some(true));
        ctrl.powerdown().unwrap();
        ctrl.reset().unwrap();
        ctrl.send_key("spc").unwrap();
        assert_eq!(ctrl.bytes_written().unwrap(), Some(123_456));
        assert_eq!(ctrl.disc_bytes_read().unwrap(), Some(789_012));
        assert_eq!(ctrl.audio_mixer(None).unwrap(), Output::Mixer { level: 80, muted: false });
        assert_eq!(ctrl.audio_mixer(Some((45, true))).unwrap(), Output::Mixer { level: 45, muted: true });

        ctrl.change_disc(Some("/tmp/demo.iso"), false).unwrap();
        assert_eq!(state.lock().unwrap().disc.as_deref(), Some("/tmp/demo.iso"));
        state.lock().unwrap().locked = true;
        assert_eq!(ctrl.change_disc(None, false).unwrap_err(), DISC_LOCKED);
        ctrl.ask_guest_to_eject().unwrap();
        assert_eq!(state.lock().unwrap().disc, None);

        ctrl.quit().unwrap();
        server.join().unwrap();
        let ops = &state.lock().unwrap().ops;
        assert!(ops.contains(&"status".to_string()));
        assert!(ops.contains(&"stop".to_string()));
        assert!(ops.contains(&"cont".to_string()));
        assert!(ops.contains(&"powerdown".to_string()));
        assert!(ops.contains(&"reset".to_string()));
        assert!(ops.contains(&"send_key".to_string()));
        assert!(ops.contains(&"blockstats".to_string()));
        assert!(ops.contains(&"audio_mixer".to_string()));
        assert!(ops.contains(&"disc_change".to_string()));
        assert!(ops.contains(&"disc_eject".to_string()));
        assert!(ops.contains(&"quit".to_string()));
    }

    #[test]
    fn native_control_rechecks_status_when_stop_reply_is_lost() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let sock = dir.path().join("vmm.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let server = thread::spawn(move || {
            for idx in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let req: Value = serde_json::from_str(&line).unwrap();
                if idx == 0 {
                    assert_eq!(req["op"], "stop");
                    // Drop without replying to simulate lost stop response.
                } else {
                    assert_eq!(req["op"], "status");
                    writeln!(stream, r#"{{"ok":true,"running":false}}"#).unwrap();
                }
            }
        });

        let ctrl = NativeControl::new(sock);
        assert!(matches!(ctrl.stop().unwrap(), Stop::Held));
        server.join().unwrap();
    }

    #[test]
    fn native_control_propagates_explicit_error_responses() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let sock = dir.path().join("vmm.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            writeln!(stream, r#"{{"ok":false,"error":"backend busy"}}"#).unwrap();
        });

        let ctrl = NativeControl::new(sock);
        let err = ctrl.reset().unwrap_err();
        assert_eq!(err.to_string(), "backend busy");
        server.join().unwrap();
    }

    fn linux_desktop_launch() -> Launch {
        use crate::extra_disks::DiskController;
        use crate::launch::ExtraDiskLaunch;
        use crate::network::{NetworkMode, NetworkSettings, PortForward, Protocol};

        Launch {
            kind: launch::LINUX.into(),
            scale: 2,
            keyboard: Some("de".into()),
            sound: true,
            sound_on: true,
            tso: true,
            large_mtu: true,
            memory_give_back: true,
            host_swap_mb: 2048,
            kosm_input: false,
            kosm_bus: true,
            kosm_bus_services: KosmBusServices {
                input: true,
                stream: true,
                fs: true,
                net: true,
                audio: true,
            },
            kosm_fs_bin: Some("/helpers/guesthouse-fsd".into()),
            kosm_rom: Some("/fw/kosmfb.rom".into()),
            hostmem_mb: 0,
            cores: 6,
            memory_mb: 8192,
            disk: "/vm/disk.img".into(),
            disk_flush: DiskFlush::Full,
            system_disk_virtio: true,
            firmware_code: "/fw/edk2-aarch64-code.fd".into(),
            firmware_vars: "/vm/vars.fd".into(),
            stick: None,
            manual_linux: false,
            installer: None,
            disc: None,
            answer_disc: None,
            installer_boot: None,
            modes: vec!["1920x1080@60".into()],
            frame_name: "guesthouse.fed".into(),
            run_dir: "/s/Run/fed".into(),
            control_socket: "/s/Run/fed/vmm.sock".into(),
            input_socket: "/s/Run/fed/input.sock".into(),
            remote_socket: "/s/Run/fed/remote.sock".into(),
            clipboard_socket: "/s/Run/fed/clip.sock".into(),
            guest_agent_socket: "/s/Run/fed/agent.sock".into(),
            app_windows_socket: None,
            host_socket: "/s/Run/fed/host.sock".into(),
            host_control: "/s/Run/fed/control.sock".into(),
            shared_folder: Some(SharedFolder {
                path: PathBuf::from("/Users/alex/Work"),
                read_only: false,
                quarantine: true,
                way: ShareWay::VirtioFs { project_files: true, cache_ms: 1000, iothread: true },
            }),
            extra_disks: vec![
                ExtraDiskLaunch {
                    path: "/vm/data1.img".into(),
                    read_only: false,
                    controller: DiskController::VirtioBlk,
                },
                ExtraDiskLaunch {
                    path: "/vm/data2.img".into(),
                    read_only: true,
                    controller: DiskController::Nvme,
                },
            ],
            network: NetworkSettings {
                mode: NetworkMode::Nat,
                mac: Some("52:54:00:ab:cd:ef".into()),
                forwards: vec![
                    PortForward { protocol: Protocol::Tcp, host: 2222, guest: 22 },
                    PortForward { protocol: Protocol::Udp, host: 5353, guest: 5353 },
                ],
                bridge_interface: None,
            },
            tpm_state: None,
            tpm_socket: None,
            secure_boot: false,
            vmm: super::super::VmmPreference::Auto,
        }
    }

    fn flag_values<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
        let mut out = Vec::new();
        let mut i = 0;
        while i + 1 < args.len() {
            if args[i] == flag {
                out.push(args[i + 1].as_str());
                i += 2;
            } else {
                i += 1;
            }
        }
        out
    }

    #[test]
    fn command_args_emits_full_linux_desktop_kosm_bus_pvg_balloon_and_ram_swap_contract() {
        let launch = linux_desktop_launch();
        let run_dir = Path::new("/s/Run/fed");
        let fsd = Path::new("/helpers/guesthouse-fsd");
        let all = KosmBusServices { input: true, stream: true, fs: true, net: true, audio: true };

        // 16 GiB Mac guardrail caps auto BAR 2 hostmem to 1024 MiB.
        let args = command_args_with_host_ram(&launch, run_dir, Some(fsd), all, launch::COMPACT_HOST_RAM_MB, None);
        assert_eq!(args.len() % 2, 0, "all flags take one value: {args:?}");

        // Verify zero duplicate single-valued flags.
        let repeatable = ["--disk", "--hostfwd", "--fw-cfg", "--net-guestfwd", "--smbios-oem"];
        let mut seen = std::collections::HashSet::new();
        for pair in args.as_chunks::<2>().0 {
            if !repeatable.contains(&pair[0].as_str()) {
                assert!(seen.insert(pair[0].as_str()), "duplicate flag {}: {args:?}", pair[0]);
            }
        }

        assert_eq!(flag_values(&args, "--guest"), ["linux"]);
        assert_eq!(flag_values(&args, "--acpi"), ["0"]);
        assert_eq!(flag_values(&args, "--smbios"), ["1"]);
        assert!(flag_values(&args, "--smbios-oem").is_empty());
        assert_eq!(flag_values(&args, "--run-dir"), ["/s/Run/fed"]);
        assert_eq!(flag_values(&args, "--cpus"), ["6"]);
        assert_eq!(flag_values(&args, "--memory-mb"), ["8192"]);
        assert_eq!(flag_values(&args, "--code"), ["/fw/edk2-aarch64-code.fd"]);
        assert_eq!(flag_values(&args, "--vars"), ["/vm/vars.fd"]);
        assert_eq!(flag_values(&args, "--disk"), ["/vm/disk.img", "/vm/data1.img", "/vm/data2.img"]);
        assert_eq!(flag_values(&args, "--disk-controller"), ["virtio"]);
        assert_eq!(flag_values(&args, "--disk-serial"), ["win0"]);
        assert_eq!(flag_values(&args, "--disk-queues"), ["4"]);
        assert_eq!(flag_values(&args, "--disk-flush"), ["full"]);
        assert_eq!(flag_values(&args, "--disk-nocache"), ["0"]);
        assert_eq!(flag_values(&args, "--ram-swap-mb"), ["2048"]);
        assert_eq!(flag_values(&args, "--mac"), ["52:54:00:ab:cd:ef"]);
        assert_eq!(flag_values(&args, "--hostfwd"), ["tcp:2222:22", "udp:5353:5353"]);
        assert_eq!(flag_values(&args, "--mtu"), ["32768"]);
        assert_eq!(
            flag_values(&args, "--fw-cfg"),
            [
                "opt/com.ruxn.guesthouse/scale=2",
                "opt/com.ruxn.guesthouse/keyboard=de",
                "opt/com.ruxn.guesthouse/tso=1",
                "opt/com.ruxn.guesthouse/graphics=kosm",
                "opt/com.ruxn.guesthouse/share=guesthouse-fs-rw",
            ]
        );
        assert_eq!(flag_values(&args, "--tso"), ["1"]);
        assert_eq!(flag_values(&args, "--balloon"), ["1"]);
        assert_eq!(flag_values(&args, "--console-log"), ["/s/Run/fed/serial.log"]);
        assert_eq!(flag_values(&args, "--vmm-sock"), ["/s/Run/fed/vmm.sock"]);
        assert_eq!(flag_values(&args, "--pid-file"), ["/s/Run/fed/vmm.pid"]);
        assert!(flag_values(&args, "--tpm-socket").is_empty());
        assert!(flag_values(&args, "--tpm-builtin").is_empty());

        // PVG-Fwd / Kosmodrom
        assert_eq!(flag_values(&args, "--pvg-slot"), ["0x10"]);
        assert_eq!(flag_values(&args, "--pvg-socket"), ["/s/Run/fed/host.sock"]);
        assert_eq!(flag_values(&args, "--pvg-rom"), ["/fw/kosmfb.rom"]);
        assert_eq!(flag_values(&args, "--pvg-hostmem-mb"), ["1024"]);
        assert_eq!(flag_values(&args, "--pvg-kosm-only"), ["1"]);

        // Kosm-Bus all services
        assert_eq!(flag_values(&args, "--kosm-bus"), ["input+stream+fs+net+audio"]);
        assert_eq!(flag_values(&args, "--fs-path"), ["/Users/alex/Work"]);
        assert_eq!(flag_values(&args, "--fs-bin"), ["/helpers/guesthouse-fsd"]);
        assert_eq!(flag_values(&args, "--fs-tag"), ["guesthouse-fs"]);
        assert_eq!(flag_values(&args, "--fs-writable"), ["1"]);
        assert_eq!(flag_values(&args, "--fs-project"), ["1"]);
        assert_eq!(flag_values(&args, "--fs-noflush"), ["0"]);
        assert_eq!(flag_values(&args, "--fs-quarantine"), ["1"]);
        assert_eq!(flag_values(&args, "--fs-cache-ms"), ["1000"]);
        assert_eq!(flag_values(&args, "--net-queues"), ["2"]);
        assert_eq!(flag_values(&args, "--net-host-loopback"), ["0"]);
        assert!(flag_values(&args, "--net-guestfwd").is_empty());
        assert_eq!(flag_values(&args, "--audio-rate"), ["48000"]);
        assert_eq!(flag_values(&args, "--audio-channels"), ["2"]);
        assert_eq!(flag_values(&args, "--audio-volume"), ["204"]);
        assert_eq!(flag_values(&args, "--audio-muted"), ["0"]);
        assert_eq!(flag_values(&args, "--audio-capture"), ["0"]);

        // 32 GiB Mac keeps full 2048 MiB BAR 2 hostmem.
        let args_32g = command_args_with_host_ram(&launch, run_dir, Some(fsd), all, 32 * 1024, None);
        assert_eq!(flag_values(&args_32g, "--pvg-hostmem-mb"), ["2048"]);
    }

    #[test]
    fn command_args_handles_optional_fields_virtio_net_fallback_and_webdav_guestfwd() {
        let mut minimal = linux_desktop_launch();
        minimal.cores = 2;
        minimal.keyboard = None;
        minimal.tso = false;
        minimal.memory_give_back = false;
        minimal.host_swap_mb = 0;
        minimal.sound = false;
        minimal.disk_flush = DiskFlush::Fsync;
        minimal.extra_disks.clear();
        minimal.shared_folder = None;
        minimal.kosm_rom = None;
        minimal.network.mac = None;
        minimal.network.forwards.clear();
        minimal.hostmem_mb = 512;

        let default_svc = KosmBusServices::default(); // input+stream only
        let args = NativeLaunch::new(&minimal, Path::new("/tmp/run"), None, default_svc).build_args();

        assert_eq!(flag_values(&args, "--disk"), ["/vm/disk.img"]);
        assert_eq!(flag_values(&args, "--disk-queues"), ["2"]);
        assert_eq!(flag_values(&args, "--disk-flush"), ["barrier"]);
        assert!(flag_values(&args, "--ram-swap-mb").is_empty());
        assert_eq!(flag_values(&args, "--mac"), [crate::network::DEFAULT_MAC]);
        assert!(flag_values(&args, "--hostfwd").is_empty());
        assert_eq!(flag_values(&args, "--mtu"), ["1500"]);
        assert_eq!(flag_values(&args, "--tso"), ["0"]);
        assert_eq!(flag_values(&args, "--balloon"), ["0"]);
        assert_eq!(flag_values(&args, "--pvg-socket"), ["/tmp/run/host.sock"]);
        assert!(flag_values(&args, "--pvg-rom").is_empty());
        assert_eq!(flag_values(&args, "--pvg-hostmem-mb"), ["512"]);
        assert_eq!(flag_values(&args, "--kosm-bus"), ["input+stream"]);
        assert!(flag_values(&args, "--fs-path").is_empty());
        assert!(flag_values(&args, "--net-queues").is_empty());
        assert!(flag_values(&args, "--audio-rate").is_empty());
        assert_eq!(
            flag_values(&args, "--fw-cfg"),
            ["opt/com.ruxn.guesthouse/scale=2", "opt/com.ruxn.guesthouse/graphics=kosm"]
        );

        // Headless launch (empty host_socket) omits all --pvg-* flags and graphics fw_cfg.
        let headless = Launch { host_socket: PathBuf::new(), disk_flush: DiskFlush::None, ..minimal.clone() };
        let h_args = command_args(&headless, Path::new("/tmp/run"), None, default_svc);
        assert_eq!(flag_values(&h_args, "--disk-flush"), ["none"]);
        assert!(flag_values(&h_args, "--pvg-socket").is_empty());
        assert!(flag_values(&h_args, "--pvg-hostmem-mb").is_empty());
        assert!(flag_values(&h_args, "--pvg-kosm-only").is_empty());
        assert_eq!(flag_values(&h_args, "--fw-cfg"), ["opt/com.ruxn.guesthouse/scale=2"]);

        // WebDAV socket share emits --net-guestfwd when Kosm-Net is active.
        let with_webdav = Launch {
            shared_folder: Some(SharedFolder {
                path: PathBuf::from("/Users/alex/Shared"),
                read_only: false,
                quarantine: false,
                way: ShareWay::WebDav {
                    program: "/helpers/guesthouse-share".into(),
                    key: "secretkey123".into(),
                    socket: true,
                    folders: vec![],
                },
            }),
            ..minimal
        };
        let net_svc = KosmBusServices { input: true, stream: true, fs: false, net: true, audio: false };
        let w_args = command_args(&with_webdav, Path::new("/tmp/run"), None, net_svc);
        assert_eq!(flag_values(&w_args, "--kosm-bus"), ["input+stream+net"]);
        assert_eq!(flag_values(&w_args, "--mtu"), ["32768"]);
        assert_eq!(flag_values(&w_args, "--net-guestfwd"), ["10.0.2.4:80:/tmp/run/share.sock"]);
    }

    #[test]
    fn command_args_emits_full_windows_11_arm64_contract() {
        use crate::extra_disks::DiskController;
        use crate::launch::ExtraDiskLaunch;
        use crate::network::{NetworkMode, NetworkSettings, PortForward, Protocol};

        let win = Launch {
            kind: launch::WINDOWS.into(),
            scale: 2,
            keyboard: None,
            sound: true,
            sound_on: true,
            tso: false,
            large_mtu: false,
            memory_give_back: false,
            host_swap_mb: 0,
            kosm_input: false,
            kosm_bus: true,
            kosm_bus_services: KosmBusServices::default(),
            kosm_fs_bin: None,
            kosm_rom: Some("/fw/kosmfb.rom".into()),
            hostmem_mb: 0,
            cores: 4,
            memory_mb: 8192,
            disk: "/vm/win11/disk.img".into(),
            disk_flush: DiskFlush::Fsync,
            system_disk_virtio: false,
            firmware_code: "/fw/edk2-aarch64-secure-code.fd".into(),
            firmware_vars: "/vm/win11/vars.fd".into(),
            stick: None,
            manual_linux: false,
            installer: None,
            disc: None,
            answer_disc: None,
            installer_boot: None,
            modes: vec!["1920x1080@60".into()],
            frame_name: "guesthouse.win11".into(),
            run_dir: "/s/Run/win11".into(),
            control_socket: "/s/Run/win11/vmm.sock".into(),
            input_socket: "/s/Run/win11/input.sock".into(),
            remote_socket: "/s/Run/win11/remote.sock".into(),
            clipboard_socket: "/s/Run/win11/clip.sock".into(),
            guest_agent_socket: "/s/Run/win11/agent.sock".into(),
            app_windows_socket: None,
            host_socket: "/s/Run/win11/host.sock".into(),
            host_control: "/s/Run/win11/control.sock".into(),
            shared_folder: None,
            extra_disks: vec![ExtraDiskLaunch {
                path: "/vm/win11/games.img".into(),
                read_only: false,
                controller: DiskController::Nvme,
            }],
            network: NetworkSettings {
                mode: NetworkMode::Nat,
                mac: Some("52:54:00:11:22:33".into()),
                forwards: vec![PortForward { protocol: Protocol::Tcp, host: 3389, guest: 3389 }],
                bridge_interface: None,
            },
            tpm_state: Some("/vm/win11/tpm".into()),
            tpm_socket: Some("/s/Run/win11/tpm.sock".into()),
            secure_boot: true,
            vmm: super::super::VmmPreference::GuesthouseVmm,
        };

        let run_dir = Path::new("/s/Run/win11");
        let svc = KosmBusServices::default(); // input+stream
        let args = command_args_with_env(
            &win,
            run_dir,
            None,
            svc,
            NativeArgsEnv { host_ram_mb: 32 * 1024, ..Default::default() },
        );
        assert_eq!(args.len() % 2, 0, "all flags take one value: {args:?}");

        let repeatable = ["--disk", "--hostfwd", "--fw-cfg", "--net-guestfwd", "--smbios-oem"];
        let mut seen = std::collections::HashSet::new();
        for pair in args.as_chunks::<2>().0 {
            if !repeatable.contains(&pair[0].as_str()) {
                assert!(seen.insert(pair[0].as_str()), "duplicate flag {}: {args:?}", pair[0]);
            }
        }

        assert_eq!(flag_values(&args, "--guest"), ["windows"]);
        assert_eq!(flag_values(&args, "--acpi"), ["1"]);
        assert_eq!(flag_values(&args, "--smbios"), ["1"]);
        assert!(flag_values(&args, "--smbios-oem").is_empty());
        assert_eq!(flag_values(&args, "--disk"), ["/vm/win11/disk.img", "/vm/win11/games.img"]);
        assert_eq!(flag_values(&args, "--disk-controller"), ["nvme"]);
        assert_eq!(flag_values(&args, "--disk-serial"), ["win0"]);
        assert_eq!(flag_values(&args, "--disk-queues"), ["4"]);
        assert_eq!(flag_values(&args, "--pvg-slot"), ["0x06"]);
        assert_eq!(flag_values(&args, "--pvg-socket"), ["/s/Run/win11/host.sock"]);
        assert_eq!(flag_values(&args, "--pvg-rom"), ["/fw/kosmfb.rom"]);
        assert_eq!(flag_values(&args, "--pvg-hostmem-mb"), ["0"]);
        assert_eq!(flag_values(&args, "--pvg-kosm-only"), ["1"]);
        assert_eq!(flag_values(&args, "--tpm-socket"), ["/s/Run/win11/tpm.sock"]);
        assert!(flag_values(&args, "--tpm-builtin").is_empty());
        assert_eq!(flag_values(&args, "--kosm-bus"), ["input+stream"]);
        assert_eq!(flag_values(&args, "--hostfwd"), ["tcp:3389:3389"]);
        assert_eq!(flag_values(&args, "--tso"), ["0"]);
        assert_eq!(flag_values(&args, "--balloon"), ["0"]);
        assert!(flag_values(&args, "--ram-swap-mb").is_empty());
        assert!(flag_values(&args, "--fw-cfg").is_empty());

        // Builtin TPM override switches from --tpm-socket to --tpm-builtin 1.
        let builtin_args = command_args_with_env(
            &win,
            run_dir,
            None,
            svc,
            NativeArgsEnv {
                host_ram_mb: 32 * 1024,
                tpm_builtin_env: Some("1"),
                ..Default::default()
            },
        );
        assert_eq!(flag_values(&builtin_args, "--tpm-builtin"), ["1"]);
        assert!(flag_values(&builtin_args, "--tpm-socket").is_empty());

        // Offline mode (`NetworkMode::None`) emits `--no-net 1` and omits NIC/forwarding flags.
        let mut offline_win = win.clone();
        offline_win.network.mode = NetworkMode::None;
        let offline_args = command_args_with_env(
            &offline_win,
            run_dir,
            None,
            KosmBusServices { input: true, stream: true, fs: false, net: true, audio: false },
            NativeArgsEnv { host_ram_mb: 32 * 1024, ..Default::default() },
        );
        assert_eq!(offline_args.len() % 2, 0, "all flags take one value: {offline_args:?}");
        assert_eq!(flag_values(&offline_args, "--no-net"), ["1"]);
        assert_eq!(flag_values(&offline_args, "--kosm-bus"), ["input+stream"]);
        assert!(flag_values(&offline_args, "--mac").is_empty());
        assert!(flag_values(&offline_args, "--hostfwd").is_empty());
        assert!(flag_values(&offline_args, "--mtu").is_empty());

        // NativeLaunch::command_args matches command_args().
        assert_eq!(
            NativeLaunch::new(&win, run_dir, None, svc).command_args(),
            command_args(&win, run_dir, None, svc)
        );
    }

    #[test]
    fn command_args_handles_linux_nvme_acpi_override_nocloud_smbios_and_kosm_bus_policy() {
        let mut lin = linux_desktop_launch();
        lin.system_disk_virtio = false;
        lin.answer_disc = Some("/vm/seed.iso".into());
        lin.manual_linux = false;

        let run_dir = Path::new("/s/Run/fed");
        let svc = KosmBusServices::default();

        // Linux with !system_disk_virtio uses NVMe, --pvg-slot 0x10, --acpi 0 by default,
        // and emits NoCloud SMBIOS OEM string when answer_disc is attached.
        let args = command_args_with_env(
            &lin,
            run_dir,
            None,
            svc,
            NativeArgsEnv { host_ram_mb: 32 * 1024, ..Default::default() },
        );
        assert_eq!(flag_values(&args, "--guest"), ["linux"]);
        assert_eq!(flag_values(&args, "--acpi"), ["0"]);
        assert_eq!(flag_values(&args, "--smbios"), ["1"]);
        assert_eq!(flag_values(&args, "--smbios-oem"), ["ds=nocloud"]);
        assert_eq!(flag_values(&args, "--disk-controller"), ["nvme"]);
        assert_eq!(flag_values(&args, "--pvg-slot"), ["0x10"]);

        // GUESTHOUSE_VMM_ACPI=1 enables ACPI for Linux testing.
        let acpi_args = command_args_with_env(
            &lin,
            run_dir,
            None,
            svc,
            NativeArgsEnv { host_ram_mb: 32 * 1024, acpi_env: Some("1"), ..Default::default() },
        );
        assert_eq!(flag_values(&acpi_args, "--guest"), ["linux"]);
        assert_eq!(flag_values(&acpi_args, "--acpi"), ["1"]);

        // Manual Linux install omits NoCloud SMBIOS OEM string.
        let manual = Launch { manual_linux: true, ..lin };
        let manual_args = command_args_with_env(
            &manual,
            run_dir,
            None,
            svc,
            NativeArgsEnv { host_ram_mb: 32 * 1024, ..Default::default() },
        );
        assert!(flag_values(&manual_args, "--smbios-oem").is_empty());

        // Native Kosm-Bus defaults on for Linux and Windows, honors opt-out, off for unknown kinds.
        assert!(kosm_bus_for_with_override(launch::LINUX, None));
        assert!(kosm_bus_for_with_override(launch::WINDOWS, None));
        assert!(kosm_bus_for_with_override(launch::WINDOWS, Some("1")));
        assert!(!kosm_bus_for_with_override(launch::WINDOWS, Some("0")));
        assert!(!kosm_bus_for_with_override(launch::LINUX, Some("false")));
        assert!(!kosm_bus_for_with_override("freebsd", None));
    }

    #[test]
    fn command_args_emits_no_net_for_offline_network_mode_and_omits_all_net_flags() {
        use crate::network::{NetworkMode, NetworkSettings, PortForward, Protocol};

        let all = KosmBusServices { input: true, stream: true, fs: false, net: true, audio: false };
        for kind in [launch::LINUX, launch::WINDOWS] {
            let mut offline = linux_desktop_launch();
            offline.kind = kind.into();
            offline.shared_folder = None;
            offline.network = NetworkSettings {
                mode: NetworkMode::None,
                mac: Some("52:54:00:aa:bb:cc".into()),
                forwards: vec![PortForward { protocol: Protocol::Tcp, host: 2222, guest: 22 }],
                bridge_interface: None,
            };

            let args = command_args_with_env(
                &offline,
                Path::new("/s/Run/offline"),
                None,
                all,
                NativeArgsEnv { host_ram_mb: 32 * 1024, ..Default::default() },
            );

            assert_eq!(args.len() % 2, 0, "{kind}: all flags take one value: {args:?}");
            assert_eq!(flag_values(&args, "--no-net"), ["1"], "{kind}: missing --no-net 1 in {args:?}");
            for forbidden in ["--mac", "--hostfwd", "--mtu", "--net-queues", "--net-host-loopback", "--net-guestfwd"] {
                assert!(
                    !args.iter().any(|a| a == forbidden),
                    "{kind}: unexpected {forbidden} in offline args {args:?}"
                );
            }
            assert_eq!(flag_values(&args, "--kosm-bus"), ["input+stream"]);
        }
    }
}
