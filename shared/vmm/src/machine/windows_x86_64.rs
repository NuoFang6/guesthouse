// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The machine of a Windows host: the board every host has, on the Windows Hypervisor Platform.
//!
//! What a Linux host's has besides is refused by its name, so nobody gets a machine that lacks something they
//! asked for.

use std::arch::x86_64::__cpuid;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use self::control::{Doors, Names, WindowsControlTarget};
use super::disks::saves::last_saves;
use super::q35::boot::{DirectLinuxBoot, X86Boot};
use super::q35::reset::{RESET_PHASE_TIMEOUT, log_exit, log_reset};
use super::q35::{
    Q35Board, Q35Builder, Q35Host, Q35Plan, build_x86_acpi_config, load_ovmf_flash, ovmf_gpa_limit,
};
use super::{MachineConfig, SmmMode, validate_or_create_run_dir};
use crate::arch::x86_64::layout::{X86_HIGH_RAM_BASE, X86_LOW_RAM_BASE, X86_LOW_RAM_MAX};
use crate::arch::x86_64::{CpuidEntry, X86PFlash, igvm_parameter_areas};
use crate::devices::gpupv_windows::GpuCard;
use crate::devices::uefi_vars::UefiVars;
use crate::error::VmmError;
use crate::hypervisor::whp::{
    WhpClock, WhpIrqChip, WhpPartition, WhpPit, WhpResetCause, WhpStage2Mapper, WhpVcpuManager,
    WhpVcpuRemote, enter_firmware, enter_linux,
};
use crate::mem::GuestMemory;
use crate::os::{call_handles, on_console_end, share_handles};
use crate::pci::{CameraLink, HdaPci};
use crate::psci::ExitReason;
use crate::sandbox::{SandboxReport, jail_wanted};
use crate::storage::last_saves::LastSaves;
use crate::traits::IrqChip;
use crate::virtio::VirtioPciDevice;
use crate::virtio::serial::{self, VirtioSerialDevice};

mod control;
mod gpu_card;
mod net_card;
#[cfg(test)]
mod net_tests;
mod sound;
#[cfg(test)]
mod tests;
mod video;
mod vmbus;

use net_card::NetCard;
use vmbus::Vmbus;

/// Assembled and runnable native Windows `x86_64` virtual machine.
pub struct Machine;

impl Machine {
    /// Run until the guest's end. It restarts inside of this.
    pub fn run(cfg: MachineConfig) -> Result<ExitReason, String> {
        let machine = Self::open(&cfg)?;
        let reason = machine.run();
        log_exit(&reason);
        // Saves what is left to save.
        drop(machine);
        Ok(reason)
    }

    /// The whole machine, in a process that has confined itself. No processor has run yet.
    fn open(cfg: &MachineConfig) -> Result<WindowsMachine, String> {
        refuse_frames_without_memory(cfg, jail_wanted())?;
        let machine = WindowsMachine::new(cfg)?;
        let vcpus = machine.vcpus.remote();
        on_console_end(move || vcpus.request_shutdown(ExitReason::Quit))
            .map_err(|e| format!("watch the console: {e}"))?;
        // All it works with is open.
        let own_net_helper = machine.net_card.is_some() && cfg.net_helper_handles.is_none();
        let status = crate::sandbox::windows::enter(cfg.require_sandbox, own_net_helper)?;
        let _ = machine.sandbox.set(SandboxReport::from_status(&status));
        Ok(machine)
    }
}

/// A release build is always jailed, so there it's refused with and without `--gpu-card`.
fn refuse_frames_without_memory(cfg: &MachineConfig, is_jailed: bool) -> Result<(), String> {
    if cfg.frame_sock.is_none() || cfg.frame_memory.is_some() || !is_jailed {
        return Ok(());
    }
    Err("--frame-sock needs --frame-memory too: in its sandbox the VMM can't give a viewer a graphics card's textures"
        .to_string())
}

fn refuse_what_is_missing(cfg: &MachineConfig) -> Result<(), String> {
    let missing = [
        ("--gpupv-* options", cfg.has_any_gpupv_option()),
        ("--smm on", cfg.smm == SmmMode::On),
        // A graphics card uses guest RAM without a word to the VMM.
        ("--balloon 1 together with --gpupv-* options", cfg.balloon && cfg.has_any_gpupv_option()),
        ("--disk-nocache 1", cfg.disk_nocache),
        ("--ipa-bits", cfg.ipa_bits.is_some()),
        ("--cpu-pin", cfg.cpu_pin.is_some()),
        ("--halt-poll-ns", cfg.halt_poll_ns.is_some()),
        ("--usb-helper-sock", cfg.usb_helper_sock.is_some()),
        ("--tpm-socket", cfg.tpm_socket.is_some()),
        ("--net-helper-sock", cfg.net_helper_sock.is_some()),
        ("--link-net-helper-sock", cfg.link_net_helper_sock.is_some()),
        ("--net-guestfwd", !cfg.net_guestfwds.is_empty()),
        ("--fs-path", cfg.fs_path.is_some()),
        ("--fs-supervisor-sock", cfg.fs_supervisor_sock.is_some()),
        ("--audio-helper-sock", cfg.audio_helper_sock.is_some()),
        ("--pvg-rom", cfg.pvg_rom.is_some()),
        ("--kosm-bus", cfg.kosm_bus.is_some()),
        ("--pvg-socket", cfg.pvg_socket.is_some()),
        ("--nvfwd-sock", cfg.nvfwd_sock.is_some()),
        ("--virgl-sock", cfg.virgl_sock.is_some()),
        ("--kvm-fd", cfg.kvm_fd.is_some()),
        ("--ram-fd", cfg.ram_fd.is_some()),
        ("scratch_fd of --disk-spec", cfg.disks.iter().any(|disk| disk.scratch_fd.is_some())),
    ];
    let asked: Vec<&str> = missing.iter().filter(|(_, asked)| *asked).map(|(name, _)| *name).collect();
    if asked.is_empty() { Ok(()) } else { Err(format!("not there on Windows yet: {}", asked.join(", "))) }
}

/// The two leaves the firmware takes its address limit from. A guest gets the PC's own, see
/// `hypervisor::whp`.
fn address_leaves() -> [CpuidEntry; 2] {
    [0x8000_0001, 0x8000_0008].map(|function| {
        let leaf = __cpuid(function);
        let (eax, ebx, ecx, edx) = (leaf.eax, leaf.ebx, leaf.ecx, leaf.edx);
        CpuidEntry { function, eax, ebx, ecx, edx, ..Default::default() }
    })
}

type Flash = (u64, u64, Arc<X86PFlash>);

/// OVMF has fixed places in RAM and believes what is in some of them: its own unpacked code after a sleep, and what
/// other hypervisors leave there for it. All end below this, see `OvmfPkg/Include/Fdf/MemFd.fdf.inc` in EDK2.
const FIRMWARE_RAM_MIB: u64 = 32;

/// Load the kernel, or map the firmware. The second is the firmware's variables, if it has any.
fn payload(
    cfg: &MachineConfig,
    mem: &GuestMemory,
    mapper: &WhpStage2Mapper,
) -> Result<(X86Boot, Option<Flash>), String> {
    if let Some(kernel) = &cfg.kernel {
        let cmdline = cfg.append.as_deref().unwrap_or("");
        let acpi = build_x86_acpi_config(cfg, mem, false)?;
        let linux = DirectLinuxBoot::open(kernel, cfg.initrd.as_deref(), cmdline, acpi)?;
        return Ok((X86Boot::direct(linux, mem)?, None));
    }
    // Empty with `uefi_vars`: then the guest has no flash it could write.
    let flash = load_ovmf_flash(&cfg.code_path, &cfg.vars_path, false)?;
    let code = flash.code_flash.backing_arc();
    let parameter_areas = igvm_parameter_areas((*code).as_ref());
    mapper
        .map_rom(code, flash.code_base)
        .map_err(|e| format!("map OVMF code ROM at 0x{:x}: {e}", flash.code_base))?;
    Ok((X86Boot::Ovmf { parameter_areas }, flash.vars))
}

/// Dropping it ends the guest and saves what is left to save.
struct WindowsMachine {
    // Before all they run on.
    vcpus: Arc<WhpVcpuManager>,
    doors: Doors,
    /// What the process took from itself, for who asks on the control pipe. Nothing until it has.
    sandbox: Arc<OnceLock<SandboxReport>>,
    _pit: WhpPit,
    vmbus: Option<Vmbus>,
    // After the bus, whose end closes its channels. The guest's memory has to stay until its programs are gone.
    gpu_card: Option<GpuCard>,
    board: Q35Board,
    #[cfg_attr(not(test), allow(dead_code))]
    sound: Option<Arc<HdaPci>>,
    /// The way to the PC's camera, if the machine was given one (`--camera-sock`).
    camera: Option<Arc<CameraLink>>,
    boot: Arc<X86Boot>,
    last_saves: Arc<LastSaves>,
    #[cfg_attr(not(test), allow(dead_code))]
    net_card: Option<NetCard>,
    serial_ports: Option<Arc<VirtioSerialDevice>>,
    _mapper: Arc<WhpStage2Mapper>,
    mem: Arc<GuestMemory>,
}

impl WindowsMachine {
    fn new(cfg: &MachineConfig) -> Result<Self, String> {
        // First, so that nobody is asked to put right what they can't have.
        refuse_what_is_missing(cfg)?;
        cfg.validate()?;
        validate_or_create_run_dir(&cfg.run_dir)?;
        let names = Names::take(cfg)?;

        let make = if cfg.nested { WhpPartition::new_nested } else { WhpPartition::new };
        let partition = make(cfg.cpus).map_err(|e| format!("make a VM: {e}"))?;
        let partition = Arc::new(partition);
        let size =
            usize::try_from(cfg.memory_mb << 20).map_err(|_| "RAM size overflows usize".to_string())?;
        let mem = GuestMemory::new_split(X86_LOW_RAM_BASE, X86_LOW_RAM_MAX as usize, X86_HIGH_RAM_BASE, size);
        let mem = Arc::new(mem.map_err(|e| format!("guest RAM ({} MiB): {e}", cfg.memory_mb))?);
        let mapper = Arc::new(WhpStage2Mapper::new(Arc::clone(&partition)));
        mapper.map_guest_memory(&mem).map_err(|e| format!("map guest memory: {e}"))?;
        let (boot, ovmf_vars) = payload(cfg, &mem, &mapper)?;
        let boot = Arc::new(boot);
        let nvram = ovmf_vars.as_ref().map(|(_, _, flash)| Arc::clone(flash));

        let irq = Arc::new(WhpIrqChip::new(Arc::clone(&partition)));
        let pit = WhpPit::new(&partition, &irq).map_err(|e| format!("make the timer: {e}"))?;
        // The devices are there before the processors they turn off and reset.
        let remote = Arc::new(OnceLock::<WhpVcpuRemote>::new());
        let (off, again) = (Arc::clone(&remote), Arc::clone(&remote));
        let plan = Q35Plan::new(cfg, &mem, false, ovmf_gpa_limit(&address_leaves()))?;
        let vmbus = Vmbus::new(&plan.acpi, &partition, &mem, &remote)?;
        let mut builder =
            Q35Builder::new(cfg, Arc::clone(&mem), Arc::clone(&irq) as Arc<dyn IrqChip>, plan, None)?;
        if let Some(path) = &cfg.uefi_vars {
            let vars = UefiVars::open(path, Arc::clone(&mem), cfg.secure_boot)
                .map_err(|e| format!("--uefi-vars {e}"))?;
            builder.uefi_vars = Some(Arc::new(vars));
        }
        let gpu_card = gpu_card::add(cfg, &builder, vmbus.as_ref(), &partition, &mem)?;
        let sound = sound::add_card(cfg, &mem, &builder)?;
        let irq_of = |bdf| builder.pci_irqs.for_device(bdf);
        let net_card =
            net_card::add(cfg, &builder.plan.slots, &builder.pci_bus, &mem, irq_of, vmbus.as_ref())?;
        let serial_ports =
            serial::attach(&cfg.virtio_serial, builder.plan.slots.virtio_serial_bdf, |bdf, device| {
                let device = VirtioPciDevice::new(bdf, device, Arc::clone(&mem), irq_of(bdf));
                builder.pci_bus.add_device(Arc::new(device))
            })?;
        if let (Some(port), Some(option)) = (cfg.share_port, &cfg.share_handles) {
            let vmbus = vmbus.as_ref().ok_or("--share-port needs --hyperv on")?;
            let ends = share_handles(option).map_err(|e| format!("--share-handles: {e}"))?;
            vmbus.add_sockets(port, ends).map_err(|e| format!("put the shared folders on the VMBus: {e}"))?;
        }
        if let (Some(port), Some(option)) = (cfg.call_port, &cfg.call_handles) {
            let vmbus = vmbus.as_ref().ok_or("--call-port needs --hyperv on")?;
            let ends = call_handles(option).map_err(|e| format!("--call-handles: {e}"))?;
            vmbus.add_calls(port, ends).map_err(|e| format!("put the calls on the VMBus: {e}"))?;
        }
        let board = builder.finish(Q35Host {
            vm_clock: Arc::new(WhpClock::new(Arc::clone(&partition))),
            on_poweroff: Arc::new(move || {
                if let Some(vcpus) = off.get() {
                    vcpus.request_shutdown(ExitReason::PowerOff);
                }
            }),
            on_reset: Arc::new(move || {
                if let Some(vcpus) = again.get() {
                    vcpus.request_reset(WhpResetCause::GuestPort);
                }
            }),
            ramfb_sink: names.frames(),
            ovmf_vars,
            with_userspace_pit: true,
            pit: Some(pit.ports()),
            io_apic: Some(irq.io_apic()),
        })?;
        video::add(cfg, &mem, &mapper, vmbus.as_ref(), board.ramfb.as_ref())?;
        board.com1.start_threads().map_err(|e| format!("start the threads of COM1: {e}"))?;
        if let Some(card) = &net_card {
            card.start_worker().map_err(|e| format!("start the network card: {e}"))?;
        }
        if let Some(ports) = &serial_ports {
            ports.start_worker().map_err(|e| format!("start the serial ports: {e}"))?;
        }

        let start = Arc::clone(&boot);
        let vcpus = WhpVcpuManager::new(
            partition,
            irq,
            Arc::clone(&mem),
            Arc::clone(&board.pio),
            Arc::clone(&board.mmio),
            vmbus.as_ref().map(Vmbus::handler),
            // The other processors wait until one of the guest's starts them.
            Box::new(move |index, partition| match (&*start, index) {
                (X86Boot::Direct { info, .. }, 0) => {
                    enter_linux(partition, &info.lock().unwrap_or_else(|e| e.into_inner()))
                }
                (X86Boot::Ovmf { .. }, 0) => enter_firmware(partition),
                _ => Ok(()),
            }),
        )
        .map_err(|e| format!("make the processors: {e}"))?;
        let _ = remote.set(vcpus.remote());
        if let Some(vmbus) = &vmbus {
            vmbus.start(&vcpus)?;
        }
        let last_saves = last_saves(
            board.nvme_primary.iter().chain(&board.nvme_extras),
            &board.blk_devices,
            &board.sata_disks,
            board.xhci.as_ref().and_then(|x| x.stick.as_ref()),
            nvram.clone().map(|nvram| move || nvram.flush()),
            board.tpm_crb.as_ref(),
        )?;
        vcpus.limit_the_end(Arc::clone(&last_saves));
        let vcpus = Arc::new(vcpus);
        let camera = match (&cfg.camera_sock, &board.xhci) {
            (Some(path), Some(xhci)) => {
                let link = CameraLink::connect(path, Arc::clone(xhci));
                Some(Arc::new(link.map_err(|e| format!("connect --camera-sock: {e}"))?))
            }
            _ => None,
        };
        let shutdown = vmbus.as_ref().map(Vmbus::shutdown_service);
        let mut target =
            WindowsControlTarget::new(cfg, &vcpus, &board, nvram, sound.clone(), camera.clone(), shutdown);
        target.net_card = net_card.clone();
        let sandbox = Arc::clone(&target.sandbox);
        let doors = names.serve(target)?;
        Ok(Self {
            vcpus,
            doors,
            sandbox,
            _pit: pit,
            vmbus,
            gpu_card,
            board,
            sound,
            camera,
            boot,
            last_saves,
            net_card,
            serial_ports,
            _mapper: mapper,
            mem,
        })
    }

    fn reset_devices(&self) -> Result<(), VmmError> {
        // First, as its rings are in the guest's RAM.
        if let Some(vmbus) = &self.vmbus {
            vmbus.reset();
        }
        // The driver may still write to the guest's RAM until then.
        if let Some(card) = &self.gpu_card {
            card.wait_at_rest(RESET_PHASE_TIMEOUT).map_err(VmmError::hypervisor)?;
        }
        self.board.reset_devices()?;
        self.board.wait_devices_quiet()?;
        self.board.clear_memory_if_requested(&self.mem);
        if matches!(*self.boot, X86Boot::Ovmf { .. }) {
            // The last system could write there. The rest of the RAM keeps what is in it: the firmware finds
            // nothing there without these places, and Windows would hold all of it for us from then on.
            let zeros = vec![0; 1 << 20];
            if !(0..FIRMWARE_RAM_MIB).all(|mib| self.mem.write_bytes(mib << 20, &zeros).is_some()) {
                return Err(VmmError::hypervisor("the firmware's RAM can't be cleared"));
            }
        }
        self.boot.reload(&self.mem).map_err(|e| VmmError::hypervisor(format!("reload boot payload: {e}")))?;
        self.start_tpm();
        Ok(())
    }

    /// Firmware starts the TPM and is patient. Without one Linux does it, and if that takes more than 750 ms it does
    /// without a TPM until the next restart. It can take longer, as the TPM's state is on the disk before the answer
    /// comes, and other programs may keep the disk busy.
    fn start_tpm(&self) {
        if let (X86Boot::Direct { .. }, Some(tpm)) = (&*self.boot, &self.board.tpm_crb) {
            tpm.start_up();
        }
    }

    /// Run the guest to its end on this thread, restarting it whenever a reset is due.
    fn run(&self) -> ExitReason {
        self.start_tpm();
        self.vcpus.start();
        let mut resets = 0;
        while let Some(cause) = self.vcpus.wait_for_reset() {
            let started = Instant::now();
            match self.vcpus.perform_reset(RESET_PHASE_TIMEOUT, || self.reset_devices()) {
                Ok(()) => {
                    resets += 1;
                    log_reset(resets, &cause, started.elapsed());
                    self.doors.guest_reset();
                }
                // Ended meanwhile. That reason stands.
                Err(_) if self.vcpus.status().exit_reason.is_some() => {}
                // The machine is in no state to run, but its owner can still start it afresh.
                Err(err) => {
                    eprintln!("guesthouse-vmm: restart in place failed ({cause}): {err}");
                    self.vcpus.request_shutdown(ExitReason::Reset);
                }
            }
        }
        self.vcpus.wait()
    }
}

impl Drop for WindowsMachine {
    fn drop(&mut self) {
        self.vcpus.request_shutdown(ExitReason::Quit);
        self.vcpus.wait();
        if let Some(camera) = &self.camera {
            camera.shutdown();
        }
        self.last_saves.vcpus_have_ended();
        self.doors.close();
        if let Some(ports) = &self.serial_ports {
            ports.shutdown();
        }
        // Nothing before this may wait for a disk.
        self.last_saves.wait();
        self.board.pci_bus.reset_all();
        self.board.com1.flush();
    }
}
