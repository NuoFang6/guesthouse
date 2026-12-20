// SPDX-License-Identifier: GPL-2.0-or-later
//! VMM process spawning, startup readiness polling, and child exit watching.

use super::{Agent, PID_FILE, POLL, alpine, ending, kali, kosm_helpers, lock, vdec, webdav};
use crate::launch::{self, Launch};
use crate::process::{self, Pid};
use crate::state::{Event, Status};
use crate::store;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Stdio;
use std::thread;
use std::time::Instant;

impl Agent {
    /// Checks what starting needs, and starts it. The graphics process is started first, and a
    /// thread waits for its socket and then starts the selected VMM backend (`QEMU` or native
    /// `guesthouse-vmm`), so the request does not wait for it.
    pub(super) fn spawn(
        &self,
        run: u64,
        machine: &store::Machine,
        launch: &mut Launch,
        qemu: Option<&str>,
        pvg_host: Option<&str>,
        share_program: Option<&str>,
    ) -> Result<(), String> {
        let id = machine.id.as_str();
        if let Some(problem) = launch.problem() {
            return Err(problem);
        }
        let qemu_opt = self.start_qemu(qemu);
        let native_bin =
            crate::vmm::find_native_vmm_binary_for(qemu_opt.as_deref(), self.shared.config.signed);
        let mut routing = crate::vmm::VmmRoutingContext::from_machine_launch(
            machine,
            launch,
            crate::vmm::NativeBackend::is_available(native_bin.as_deref()),
            false,
        );
        if launch.kind == crate::launch::LINUX || launch.kind == crate::launch::WINDOWS {
            routing.kosm_bus_disabled = !crate::vmm::native::kosm_bus_for(&launch.kind);
        }
        let vmm_kind = crate::vmm::resolve_vmm_decision(launch.vmm, &routing).map_err(str::to_owned)?;
        if vmm_kind == crate::vmm::VmmKind::Qemu
            && crate::vmm::VmmPreference::from_env().unwrap_or(launch.vmm) == crate::vmm::VmmPreference::Auto
            && let Some(reason) = routing.auto_fallback_reason()
        {
            eprintln!("guesthouse-agent: {id}: vmm=auto selected QEMU ({reason})");
        }

        let (vmm_bin, mut launch, host) = match vmm_kind {
            crate::vmm::VmmKind::GuesthouseVmm => {
                let vmm_bin = native_bin
                    .ok_or("guesthouse-vmm was requested, but the native VMM backend is not available.")?;
                if launch.network.mode == crate::network::NetworkMode::Bridged {
                    return Err(
                        "Bridged networking requires QEMU; guesthouse-vmm supports NAT networking only."
                            .into(),
                    );
                }
                let tpm_builtin = crate::vmm::native::tpm_builtin_from_env();
                if launch.tpm_socket.is_some() && !tpm_builtin {
                    let exe = std::env::current_exe().and_then(fs::canonicalize).ok();
                    if crate::security::find_swtpm(exe.as_deref(), self.shared.config.signed).is_none() {
                        return Err(
                            "Virtual TPM 2.0 is enabled, but swtpm was not found (install with: brew install swtpm)."
                                .to_owned(),
                        );
                    }
                }
                let resolved_fsd =
                    self.resolve_shared_folder_native(machine, &vmm_bin, qemu_opt.as_deref(), launch)?;
                if let Some(problem) = launch.problem() {
                    return Err(problem);
                }
                let sound = launch.sound_on;
                let tso = launch.tso;
                let host_swap_mb = launch.host_swap_mb;
                let budget =
                    launch::resolve_memory_budget(launch, launch.kind == launch::LINUX, host_swap_mb);
                if let Some(line) = budget.log_line(id) {
                    eprintln!("{line}");
                }
                let hostmem_mb = budget.hostmem_bar2_mb;
                let kosm_bus = crate::vmm::native::kosm_bus_for(&launch.kind);
                let mut kosm_bus_services = if kosm_bus {
                    let mut svc = launch::kosm_bus_services();
                    if launch.kind != launch::LINUX {
                        svc.fs = false;
                    }
                    svc
                } else {
                    launch::KosmBusServices {
                        input: false,
                        stream: false,
                        fs: false,
                        net: false,
                        audio: false,
                    }
                };
                if kosm_bus
                    && launch.kind == launch::LINUX
                    && crate::environment::development(launch::KOSM_BUS_SERVICES_ENV).is_none()
                    && matches!(
                        &launch.shared_folder,
                        Some(launch::SharedFolder { way: launch::ShareWay::VirtioFs { .. }, .. })
                    )
                {
                    kosm_bus_services.fs = true;
                }
                if kosm_bus
                    && launch.kind == launch::LINUX
                    && sound
                    && crate::environment::development(launch::KOSM_BUS_SERVICES_ENV).is_none()
                {
                    kosm_bus_services.audio = true;
                }
                if matches!(
                    &launch.shared_folder,
                    Some(launch::SharedFolder { way: launch::ShareWay::VirtioFs { .. }, .. })
                ) && !(kosm_bus && kosm_bus_services.fs)
                {
                    return Err(
                        "VirtIO-FS on guesthouse-vmm requires Kosm-Bus with the fs service enabled (unset GUESTHOUSE_KOSM_BUS=0) or QEMU."
                            .to_owned(),
                    );
                }
                let kosm_fs_bin = resolved_fsd.or_else(|| {
                    (kosm_bus && kosm_bus_services.fs)
                        .then(|| crate::vmm::find_fsd_binary(&vmm_bin, qemu_opt.as_deref()))
                        .flatten()
                });
                let large_mtu = kosm_bus && kosm_bus_services.net;
                let mut launch = Launch {
                    sound,
                    tso,
                    large_mtu,
                    hostmem_mb,
                    host_swap_mb,
                    kosm_input: false,
                    kosm_bus,
                    kosm_bus_services,
                    kosm_fs_bin,
                    control_socket: launch.run_dir.join(crate::vmm::NATIVE_CONTROL_SOCKET),
                    ..launch.clone()
                };
                if tpm_builtin {
                    launch.tpm_state = None;
                    launch.tpm_socket = None;
                }
                if launch.secure_boot {
                    let mut dirs = Vec::new();
                    for bin in std::iter::once(vmm_bin.as_path()).chain(qemu_opt.as_deref()) {
                        if let Some(dir) = bin.parent() {
                            if let Some(contents) = dir.parent() {
                                dirs.push(contents.join("Resources/firmware"));
                                dirs.push(contents.join("Resources/qemu"));
                            }
                            dirs.push(dir.to_path_buf());
                        }
                    }
                    if let Some(fw) = &self.shared.config.install.firmware_dir {
                        dirs.push(fw.clone());
                    }
                    launch.firmware_code = crate::security::find_secure_boot_firmware(
                        Path::new(&machine.folder),
                        &dirs,
                        self.shared.config.signed,
                    )
                    .ok_or_else(|| {
                        "Secure Boot is enabled, but edk2-aarch64-secure-code.fd was not found.".to_owned()
                    })?;
                }
                let host = self.find_graphics_host(pvg_host)?;
                let mut search_bins: Vec<&Path> = vec![vmm_bin.as_path()];
                if let Some(q) = qemu_opt.as_deref() {
                    search_bins.push(q);
                }
                self.settle_kosm_for(&mut launch, true, &search_bins, &host)?;
                kosm_helpers::preflight(&vmm_bin, &launch, self.shared.config.signed)?;
                (vmm_bin, launch, host)
            }
            crate::vmm::VmmKind::Qemu => {
                let qemu = qemu_opt.ok_or("No QEMU is set. Choose it in Settings, General.")?;
                if !qemu.is_file() {
                    return Err(format!("QEMU is not at {}", qemu.display()));
                }
                if launch.network.mode == crate::network::NetworkMode::Bridged
                    && !crate::probe::qemu_has_vmnet(&qemu)
                {
                    return Err("Bridged networking requires a QEMU built with vmnet support.".into());
                }
                self.resolve_shared_folder(id, machine, &qemu, share_program, launch)?;
                if let Some(problem) = launch.problem() {
                    return Err(problem);
                }
                // A machine's sound card plays on the Mac when this QEMU was built to.
                // The person's switch can turn that off, which gives it the silent backend.
                let sound = launch.sound_on && crate::probe::qemu_has_audio(&qemu, launch::SOUND_BACKEND);
                // A Linux machine's processors in x86's ordering when it asks and this QEMU knows how;
                // otherwise as any other, and the guest is not told.
                let tso = launch.tso && crate::probe::qemu_has_tso(&qemu);
                if launch.tso && !tso {
                    eprintln!(
                        "guesthouse-agent: {id}: machine.json asks for tso, but {} does not know -accel hvf,tso=on: started without it",
                        qemu.display()
                    );
                }
                let large_mtu = launch.large_mtu && crate::probe::qemu_has_user_mtu(&qemu);
                if launch.large_mtu && !large_mtu {
                    eprintln!(
                        "guesthouse-agent: {id}: {} does not advertise an MTU for user networking, using the default",
                        qemu.display()
                    );
                }
                let host_swap_mb = if launch.host_swap_mb > 0 && crate::probe::qemu_has_ram_swap(&qemu) {
                    launch.host_swap_mb
                } else {
                    if launch.host_swap_mb > 0 {
                        eprintln!(
                            "guesthouse-agent: {id}: host_swap_mb={} requested, but {} does not support blockdev ram-swap: started without it",
                            launch.host_swap_mb,
                            qemu.display()
                        );
                    }
                    0
                };
                let hostmem_supported = launch.kind == launch::LINUX && crate::probe::qemu_has_hostmem(&qemu);
                let budget = launch::resolve_memory_budget(launch, hostmem_supported, host_swap_mb);
                if let Some(line) = budget.log_line(id) {
                    eprintln!("{line}");
                }
                let hostmem_mb = budget.hostmem_bar2_mb;
                let kosm_bus = launch::kosm_bus_for(
                    &launch.kind,
                    launch.kind == launch::LINUX && crate::probe::qemu_has_kosm_bus(&qemu),
                );
                let kosm_bus_services = if kosm_bus {
                    let requested = launch::kosm_bus_services();
                    launch::KosmBusServices {
                        input: requested.input,
                        stream: requested.stream,
                        fs: requested.fs && crate::probe::qemu_has_kosm_bus_property(&qemu, "fs-path"),
                        net: requested.net && crate::probe::qemu_has_kosm_bus_property(&qemu, "net-mac"),
                        audio: requested.audio
                            && crate::probe::qemu_has_kosm_bus_property(&qemu, "audio-rate"),
                    }
                } else {
                    launch::KosmBusServices::default()
                };
                let kosm_fs_bin = (kosm_bus && kosm_bus_services.fs)
                    .then(|| qemu.with_file_name("guesthouse-fsd"))
                    .filter(|path| path.is_file());
                let kosm_input = !(kosm_bus && kosm_bus_services.input)
                    && launch::kosm_input_for(
                        &launch.kind,
                        launch.kind == launch::LINUX && crate::probe::qemu_has_kosm_input(&qemu),
                    );
                let mut launch = Launch {
                    sound,
                    tso,
                    large_mtu,
                    hostmem_mb,
                    host_swap_mb,
                    kosm_input,
                    kosm_bus,
                    kosm_bus_services,
                    kosm_fs_bin,
                    ..launch.clone()
                };
                if launch.secure_boot {
                    let mut dirs = Vec::new();
                    if let Some(qdir) = qemu.parent() {
                        if let Some(contents) = qdir.parent() {
                            dirs.push(contents.join("Resources/qemu"));
                        }
                        dirs.push(qdir.to_path_buf());
                    }
                    if let Some(fw) = &self.shared.config.install.firmware_dir {
                        dirs.push(fw.clone());
                    }
                    launch.firmware_code = crate::security::find_secure_boot_firmware(
                        Path::new(&machine.folder),
                        &dirs,
                        self.shared.config.signed,
                    )
                    .ok_or_else(|| {
                        "Secure Boot is enabled, but edk2-aarch64-secure-code.fd was not found.".to_owned()
                    })?;
                }
                if launch.tpm_socket.is_some() {
                    let exe = std::env::current_exe().and_then(fs::canonicalize).ok();
                    if crate::security::find_swtpm(exe.as_deref(), self.shared.config.signed).is_none() {
                        return Err(
                            "Virtual TPM 2.0 is enabled, but swtpm was not found (install with: brew install swtpm)."
                                .to_owned(),
                        );
                    }
                }
                let host = self.check_graphics(&qemu, pvg_host)?;
                self.settle_kosm(&mut launch, &qemu, &host)?;
                (qemu, launch, host)
            }
        };

        let starting = crate::snapshots::lock_stopped(&self.shared.config.machines, machine)?;
        let run_dir = launch.run_dir.clone();
        store::make_run_folder_private(&run_dir)
            .map_err(|error| format!("cannot make {}: {error}", run_dir.display()))?;
        webdav::stop_leftover(&run_dir);
        for stale in [
            &launch.control_socket,
            &run_dir.join(crate::vmm::QEMU_CONTROL_SOCKET),
            &run_dir.join(crate::vmm::NATIVE_CONTROL_SOCKET),
            &run_dir.join(crate::vmm::NATIVE_PID_FILE),
            &run_dir.join(crate::vmm::BACKEND_MARKER_FILE),
            &launch.input_socket,
            &run_dir.join(launch::INPUT_RING_FILE),
            &run_dir.join(launch::INPUT_WAKE_FILE),
            &run_dir.join(crate::input_ring::KOSM_BUS_INPUT_SHM_FILE),
            &run_dir.join(crate::input_ring::KOSM_BUS_INPUT_WAKE_FILE),
            &run_dir.join(crate::guest_files::KOSM_STREAM_SHM_FILE),
            &run_dir.join(crate::guest_files::KOSM_STREAM_WAKE_FILE),
            &run_dir.join(crate::guest_files::KOSM_DROP_SPACE_WAKE_FILE),
            &launch.remote_socket,
            &launch.clipboard_socket,
            &launch.guest_agent_socket,
            &run_dir.join("serial.sock"),
            &run_dir.join(PID_FILE),
            &run_dir.join(launch::QEMU_PID_FILE),
            &run_dir.join(crate::security::TPM_PID_FILE),
            &run_dir.join(crate::security::TPM_SOCKET),
            &run_dir.join("apps.sock"),
            &run_dir.join(vdec::VDEC_SOCKET_FILE),
            &run_dir.join(vdec::VDEC_PID_FILE),
            &run_dir.join(vdec::VDEC_LOG_FILE),
            &run_dir.join(kosm_helpers::FSD_SUP_SOCK),
            &run_dir.join(kosm_helpers::AUDIO_SUP_SOCK),
            &run_dir.join(kosm_helpers::NET_SUP_SOCK),
            &run_dir.join(kosm_helpers::MIC_SOCK),
        ] {
            let _ = fs::remove_file(stale);
        }
        crate::throwaway::prepare_run(machine, &mut launch)?;
        let agent = self.clone();
        let id = id.to_string();
        thread::spawn(move || {
            // The PID is published by spawn_vmm. Do not lose the lock when
            // the request returns to the client before this worker starts.
            let _starting = starting;
            let started = agent.start_host(&id, run, &launch, &host).and_then(|()| {
                agent
                    .start_tpm(&launch)
                    .and_then(|()| {
                        agent
                            .spawn_vmm(&id, run, &mut launch, vmm_kind, &vmm_bin)
                            .inspect(|()| agent.start_vdec(&id, &launch))
                            .inspect_err(|_| {
                                agent.stop_tpm(&launch.run_dir);
                            })
                    })
                    .inspect_err(|_| agent.stop_host(&id))
            });
            if let Err(reason) = started {
                crate::throwaway::cleanup_after_stop(
                    &agent.shared.config.machines,
                    &id,
                    &launch.run_dir,
                    false,
                );
                agent.apply(&id, Some(run), Event::StartRefused { reason });
            }
        });
        Ok(())
    }

    /// Starts the selected VMM process (`QEMU` or native `guesthouse-vmm`) and the threads that
    /// watch it.
    fn spawn_vmm(
        &self,
        id: &str,
        run: u64,
        launch: &mut Launch,
        vmm_kind: crate::vmm::VmmKind,
        binary: &Path,
    ) -> Result<(), String> {
        let overlay = alpine::prepare(launch).or_else(|| kali::prepare(launch));
        let run_dir = &launch.run_dir;
        let _ =
            fs::write(run_dir.join(crate::vmm::BACKEND_MARKER_FILE), format!("{}\n", vmm_kind.marker_name()));
        let log_file = vmm_kind.log_file_name();
        let log = crate::agent_log::output(&run_dir.join(log_file), false)
            .map_err(|error| format!("cannot write {}: {error}", run_dir.join(log_file).display()))?;
        let webdav = webdav::start(launch)?;
        let kosm_helpers = if vmm_kind == crate::vmm::VmmKind::GuesthouseVmm {
            kosm_helpers::KosmHelperGuard::start(binary, launch, run_dir, self.shared.config.signed)?
        } else {
            kosm_helpers::KosmHelperGuard::empty()
        };
        let mut command = crate::environment::Child::Tool.command(binary);
        match vmm_kind {
            crate::vmm::VmmKind::Qemu => {
                command.args(launch::qemu_args(launch)).envs(launch::qemu_env(launch));
            }
            crate::vmm::VmmKind::GuesthouseVmm => {
                command.args(crate::vmm::native::command_args_with_helpers(
                    launch,
                    run_dir,
                    launch.kosm_fs_bin.as_deref(),
                    launch.kosm_bus_services,
                    kosm_helpers.sockets(),
                ));
            }
        }
        command
            .current_dir(run_dir)
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|error| error.to_string())?)
            .stderr(log)
            // Its own process group, so a signal meant for the agent does not reach it.
            .process_group(0);
        let mut child =
            command.spawn().map_err(|error| format!("cannot run {}: {error}", binary.display()))?;
        let pid = process::identify(child.id() as i32).unwrap_or(Pid {
            pid: child.id() as i32,
            // It was gone before it could be looked at; the watcher is about to say so.
            started: "0.000000".into(),
        });
        if let Err(error) = process::write_file(&run_dir.join(PID_FILE), &pid) {
            // Another client must never find writable disks with an untracked VMM.
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Cannot record the machine process: {error}"));
        }
        if let Some(slot) = lock(&self.shared.slots).get_mut(id) {
            slot.pid = Some(pid);
        }
        let agent = self.clone();
        let (watch_id, watch_dir) = (id.to_string(), run_dir.clone());
        thread::spawn(move || {
            agent.watch_child(&watch_id, run, child, &watch_dir, webdav, kosm_helpers);
            drop(overlay);
        });
        let agent = self.clone();
        let (ready_id, socket) = (id.to_string(), run_dir.join(vmm_kind.control_socket_name()));
        thread::spawn(move || agent.wait_until_ready(&ready_id, run, &socket));
        Ok(())
    }

    /// Waits for QEMU, our own child, and tells how it ended.
    fn watch_child(
        &self,
        id: &str,
        run: u64,
        mut child: std::process::Child,
        run_dir: &Path,
        webdav: Option<webdav::Server>,
        kosm_helpers: kosm_helpers::KosmHelperGuard,
    ) {
        let status = child.wait();
        drop(kosm_helpers);
        drop(webdav);
        let _ = fs::remove_file(run_dir.join(PID_FILE));
        let _ = fs::remove_file(run_dir.join(launch::INPUT_RING_FILE));
        let _ = fs::remove_file(run_dir.join(launch::INPUT_WAKE_FILE));
        let _ = fs::remove_file(run_dir.join(crate::input_ring::KOSM_BUS_INPUT_SHM_FILE));
        let _ = fs::remove_file(run_dir.join(crate::input_ring::KOSM_BUS_INPUT_WAKE_FILE));
        let _ = fs::remove_file(run_dir.join(crate::guest_files::KOSM_STREAM_SHM_FILE));
        let _ = fs::remove_file(run_dir.join(crate::guest_files::KOSM_STREAM_WAKE_FILE));
        let _ = fs::remove_file(run_dir.join(crate::guest_files::KOSM_DROP_SPACE_WAKE_FILE));
        let event = Event::Exited(ending::of_child(run_dir, status));
        self.share_stop(id);
        self.stop_vdec(id, run_dir);
        self.stop_host(id);
        self.stop_tpm(run_dir);
        crate::throwaway::cleanup_after_stop(&self.shared.config.machines, id, run_dir, true);
        self.apply(id, Some(run), event);
    }

    /// Calls the machine running once QEMU answers on its control socket.
    fn wait_until_ready(&self, id: &str, run: u64, socket: &Path) {
        let deadline = Instant::now() + self.shared.config.start_timeout;
        let mut directory = crate::watch::Watch::parent(socket);
        while Instant::now() < deadline {
            if !self.is_starting(id, run) {
                return;
            }
            if crate::vmm::control_for_socket(socket).ping().is_ok() {
                self.apply(id, Some(run), Event::Ready);
                self.share_when_ready(id);
                return;
            }
            // Creation can precede listen(). Only a QMP handshake counts,
            // and the usual retry stays in place if nothing else is written.
            let left = POLL.min(deadline.saturating_duration_since(Instant::now()));
            if let Some((_, watch)) = &directory {
                if watch.wait(left).is_err() {
                    directory = None;
                }
            } else {
                thread::sleep(left);
            }
        }
        if matches!(self.apply(id, Some(run), Event::StartTimedOut), Status::Failed { .. }) {
            let pid = lock(&self.shared.slots).get(id).and_then(|slot| slot.pid.clone());
            if let Some(pid) = pid {
                process::terminate(&pid);
            }
        }
    }

    fn is_starting(&self, id: &str, run: u64) -> bool {
        lock(&self.shared.slots)
            .get(id)
            .is_some_and(|slot| slot.run == run && slot.status() == Status::Starting)
    }
}
