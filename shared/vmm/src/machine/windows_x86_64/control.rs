// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! How other programs of the user reach a running machine: the control pipe, the serial console's pipe and
//! the PID file.

use std::fs::OpenOptions;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;

use self::pid_file::PidFile;
use super::net_card::NetCard;
use super::{Q35Board, WhpResetCause, WhpVcpuManager};
use crate::arch::x86_64::serial::{Com1SerialPipe, SERIAL_PIPE_ENDS};
use crate::arch::x86_64::{Ich9PmDevice, X86PFlash};
use crate::control::held::InputOrder;
use crate::control::qmp_pipe::{BoundInputPipe, InputPipe};
use crate::control::{BoundControlServer, ControlServer};
use crate::devices::AcpiGed;
use crate::devices::ramfb::{FramePipeSeats, RamFb, RamFbFrameSink, RamFbPublisher};
use crate::devices::vmbus::{HvShutdown, ShutdownAnswer};
use crate::machine::disks::pause::flush_disks;
use crate::machine::input::MachineInputRouter;
use crate::machine::{DiskController, GuestOs, MachineConfig};
use crate::os::{OwnedObject, PipeEnd, frame_memory, leave_thread_behind, open_nofollow, serve_pipe};
use crate::pci::{AhciPci, CameraLink, HdaPci, NvmePci, XhciPci};
use crate::psci::ExitReason;
use crate::sandbox::SandboxReport;
use crate::storage::patience::PAUSE_PATIENCE;
use crate::traits::{AccelStats, BlockStats, VmControlTarget, VmStatus, VmmInputEvent};
use crate::virtio::VirtioBlkDevice;

mod pid_file;

/// As on Linux. A viewer gets fewer when fewer differ.
const PICTURES_PER_SECOND: u32 = 30;
/// How long the end of the machine waits for the thread that has the pictures copied. It gives a slow card two
/// seconds itself, and only a graphics driver that never returns takes it longer.
const PUBLISHER_PATIENCE: Duration = Duration::from_secs(4);

/// The names that the machine is known by, taken before it is made. A second one that is given the same
/// names fails here, and leaves the first one's PID file alone.
pub(super) struct Names {
    // Before the pipes. Who waits for their names to be free then finds this one free too.
    pid_file: Option<PidFile>,
    control: Option<BoundControlServer>,
    serial: Option<Vec<PipeEnd>>,
    input: Option<BoundInputPipe>,
    frames: Option<Arc<dyn RamFbFrameSink>>,
}

impl Names {
    pub(super) fn take(cfg: &MachineConfig) -> Result<Self, String> {
        // A folder can't hold a pipe, so there is none unless it is given a name.
        let control = cfg.vmm_sock.as_deref().map(|name| ControlServer::bind(name.as_os_str()));
        let control = control.transpose().map_err(|e| format!("--vmm-sock: {e}"))?;
        let serial = cfg.serial_sock.as_deref().map(|name| serve_pipe(name.as_os_str(), SERIAL_PIPE_ENDS));
        let serial = serial.transpose().map_err(|e| format!("--serial-sock: {e}"))?;
        let input = cfg.input_sock.as_deref().map(|name| BoundInputPipe::bind(name.as_os_str()));
        let input = input.transpose().map_err(|e| format!("--input-sock: {e}"))?;
        let frames = cfg.frame_sock.as_deref().map(|name| frame_sink(name, cfg.frame_memory)).transpose()?;
        let pid_file = cfg.resolved_pid_file().map(PidFile::take).transpose()?;
        Ok(Self { pid_file, control, serial, input, frames })
    }

    /// Whom the guest's picture goes to, if anybody.
    pub(super) fn frames(&self) -> Option<Arc<dyn RamFbFrameSink>> {
        self.frames.clone()
    }

    /// Let clients in.
    pub(super) fn serve(self, target: WindowsControlTarget) -> Result<Doors, String> {
        let target = Arc::new(target);
        let com1 = Arc::clone(&target.com1);
        let serial = self.serial.map(|ends| com1.attach_pipe(ends));
        let serial = serial.transpose().map_err(|e| format!("serve --serial-sock: {e}"))?;
        let control = self.control.map(|control| control.start(Arc::clone(&target) as _));
        let control = control.transpose().map_err(|e| format!("serve --vmm-sock: {e}"))?;
        let publisher = target.ramfb.as_ref().map(|ramfb| ramfb.start_publisher(PICTURES_PER_SECOND));
        let input = self.input.map(|input| input.start(target));
        let input = input.transpose().map_err(|e| format!("serve --input-sock: {e}"))?;
        Ok(Doors { _pid_file: self.pid_file, _control: control, _serial: serial, input, publisher })
    }
}

/// The pipe that viewers come to, with the pictures in memory if there is some for them.
fn frame_sink(name: &Path, memory: Option<usize>) -> Result<Arc<dyn RamFbFrameSink>, String> {
    let name = name.as_os_str();
    let failed = |e| format!("--frame-sock: {e}");
    let Some(memory) = memory else { return Ok(Arc::new(FramePipeSeats::bind(name).map_err(failed)?)) };
    let memory = frame_memory(memory).map_err(|e| format!("--frame-memory: {e}"))?;
    let sink = FramePipeSeats::bind_in_memory(name, memory).map_err(failed)?;
    eprintln!(
        "guesthouse-vmm: --frame-sock: the pictures go to --frame-memory by the processor, and no Direct3D gets \
         the guest's memory"
    );
    Ok(Arc::new(sink))
}

/// Dropping it takes the PID file away and closes the pipes, in the order of [`Names`], and waits for the graphics
/// driver for as long as that takes. [`Self::close`] doesn't.
#[derive(Default)]
pub(super) struct Doors {
    _pid_file: Option<PidFile>,
    _control: Option<ControlServer>,
    _serial: Option<Com1SerialPipe>,
    input: Option<InputPipe>,
    pub(super) publisher: Option<RamFbPublisher>,
}

impl Doors {
    /// The guest restarted.
    pub(super) fn guest_reset(&self) {
        if let Some(input) = &self.input {
            input.guest_reset();
        }
    }

    /// The end of the machine. Nothing that comes after this uses a graphics card.
    pub(super) fn close(&mut self) {
        let Self { _pid_file: pid_file, _control: control, _serial: serial, input, publisher } =
            std::mem::take(self);
        drop((pid_file, control, serial, input));
        if let Some(mut publisher) = publisher
            && !publisher.stop_within(Some(PUBLISHER_PATIENCE))
        {
            eprintln!("guesthouse-vmm: the graphics driver doesn't answer, so the machine ends without it");
            leave_thread_behind();
        }
    }
}

/// When a key was last pressed, for whoever waits for the guest while a person may be at its firmware's menu.
#[derive(Default)]
struct LastKey(Mutex<Option<Instant>>);

impl LastKey {
    fn pressed(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }

    /// The keys that are let go don't count, as those of a viewer that closes are too.
    fn note(&self, events: &[VmmInputEvent]) {
        if events.iter().any(|event| matches!(event, VmmInputEvent::Key { down: true, .. })) {
            self.pressed();
        }
    }

    fn ago(&self) -> Option<Duration> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).map(|at| at.elapsed())
    }
}

#[derive(Clone)]
struct PowerButton {
    acpi_ged: Arc<AcpiGed>,
    ich9_pm: Arc<Ich9PmDevice>,
}

impl PowerButton {
    fn press(&self) {
        // Linux guests listen to the first, and Windows ones to the second.
        self.acpi_ged.trigger_powerdown();
        self.ich9_pm.power_button();
    }

    /// What is done about the guest's answer to Hyper-V's shutdown service. It's said for the machine's log.
    fn hear(&self, answer: ShutdownAnswer) {
        let why = match answer {
            ShutdownAnswer::Agrees => return eprintln!("guesthouse-vmm: the guest says that it shuts down"),
            ShutdownAnswer::Refuses(status) => format!("refuses to shut down (0x{status:08x})"),
            ShutdownAnswer::Silent => "doesn't answer that it shuts down".to_string(),
        };
        eprintln!("guesthouse-vmm: the guest {why}, so its power button is pressed");
        self.press();
    }
}

/// What the control pipe's requests work on.
pub(super) struct WindowsControlTarget {
    vcpus: Arc<WhpVcpuManager>,
    power_button: PowerButton,
    /// Whether that comes before Hyper-V's service, as for Linux. By the service Linux runs `poweroff`, which asks
    /// nobody. At its power button a desktop may ask whether to save something.
    button_first: bool,
    /// Hyper-V's, on a machine with a VMBus.
    shutdown: Option<Arc<HvShutdown>>,
    nvram: Option<Arc<X86PFlash>>,
    /// The controller the machine's own disk is on. That disk is the first of its kind in the lists below.
    primary_disk: Option<DiskController>,
    nvme_primary: Option<Arc<NvmePci>>,
    nvme_extras: Vec<Arc<NvmePci>>,
    blk_devices: Vec<Arc<VirtioBlkDevice>>,
    sata_disks: Vec<Arc<AhciPci>>,
    ahci: Option<Arc<AhciPci>>,
    xhci: Option<Arc<XhciPci>>,
    sound: Option<Arc<HdaPci>>,
    camera: Option<Arc<CameraLink>>,
    ramfb: Option<Arc<RamFb>>,
    com1: Arc<crate::arch::x86_64::Com1Serial>,
    pub(super) net_card: Option<NetCard>,
    /// Whether the firmware says when a system takes over from it.
    knows_system: bool,
    input: MachineInputRouter,
    last_key: LastKey,
    pub(super) sandbox: Arc<OnceLock<SandboxReport>>,
}

impl WindowsControlTarget {
    pub(super) fn new(
        cfg: &MachineConfig,
        vcpus: &Arc<WhpVcpuManager>,
        board: &Q35Board,
        nvram: Option<Arc<X86PFlash>>,
        sound: Option<Arc<HdaPci>>,
        camera: Option<Arc<CameraLink>>,
        shutdown: Option<Arc<HvShutdown>>,
    ) -> Self {
        let power_button =
            PowerButton { acpi_ged: Arc::clone(&board.acpi_ged), ich9_pm: Arc::clone(&board.ich9_pm) };
        if let Some(shutdown) = &shutdown {
            let button = power_button.clone();
            shutdown.when_answered(Box::new(move |answer| button.hear(answer)));
        }
        Self {
            vcpus: Arc::clone(vcpus),
            power_button,
            button_first: cfg.guest == GuestOs::Linux,
            shutdown,
            nvram,
            primary_disk: cfg.disks.first().map(|disk| disk.effective_controller(cfg.disk_controller)),
            nvme_primary: board.nvme_primary.clone(),
            nvme_extras: board.nvme_extras.clone(),
            blk_devices: board.blk_devices.clone(),
            sata_disks: board.sata_disks.clone(),
            ahci: board.ahci.clone(),
            xhci: board.xhci.clone(),
            sound,
            camera,
            ramfb: board.ramfb.clone(),
            com1: Arc::clone(&board.com1),
            net_card: None,
            knows_system: cfg.uefi_vars.is_some(),
            input: MachineInputRouter::with_com1(None, board.xhci.clone(), Arc::clone(&board.com1)),
            last_key: LastKey::default(),
            sandbox: Arc::default(),
        }
    }

    /// By Hyper-V's service if the guest has it, and else by the power button, which is also the other way for a
    /// guest that was asked by the first and is still there. One that hears its button first gets the service only
    /// by force.
    fn ask_to_shut_down(&self, force: bool) {
        let by_service = force || !self.button_first;
        if !(by_service && self.shutdown.as_ref().is_some_and(|shutdown| shutdown.ask(force))) {
            self.power_button.press();
        }
    }

    /// A paused guest draws nothing, so nobody needs to look.
    fn pause_picture(&self, paused: bool) {
        if let Some(ramfb) = &self.ramfb {
            ramfb.set_paused(paused);
        }
    }

    fn usb_disc(&self) -> Option<&XhciPci> {
        self.xhci.as_deref().filter(|xhci| xhci.has_cdrom())
    }

    fn sata_disc(&self) -> Result<&AhciPci, String> {
        self.ahci.as_deref().ok_or_else(|| "disc drive is not attached".to_string())
    }

    /// Whether the process has confined itself in a container, where it finds its way to no file any more.
    fn is_contained(&self) -> bool {
        self.sandbox.get().is_some() && guesthouse_jail::windows::applied().contained()
    }
}

impl VmControlTarget for WindowsControlTarget {
    fn status(&self) -> VmStatus {
        self.vcpus.status()
    }

    fn refuses(&self, req: &Value) -> Option<&'static str> {
        match req["op"].as_str()? {
            "accel_stats" => Some("accel_stats is not there on Windows yet"),
            "audio_mixer" => Some("audio_mixer is not there on Windows yet"),
            "usb_attach" | "usb_detach" => {
                Some("the PC's USB devices can't be given to a guest on Windows yet")
            }
            "disc_change" if req["use_fd"] == true => {
                Some("use_fd is not there on Windows, name the disc's path")
            }
            // It can still be taken out.
            "disc_change" if req["path"].is_string() && self.is_contained() => {
                Some("the VMM opens no more files in its sandbox, so another disc needs a new start")
            }
            _ => None,
        }
    }

    fn stop(&self) -> Result<(), String> {
        self.vcpus.stop().map_err(|e| e.to_string())?;
        if let Some(card) = &self.net_card {
            card.set_paused(true);
        }
        if let Some(sound) = &self.sound {
            sound.set_paused(true);
        }
        if let Some(camera) = &self.camera {
            camera.set_paused(true);
        }
        self.pause_picture(true);
        let nvme = self.nvme_primary.iter().chain(&self.nvme_extras);
        let stick = self.xhci.as_ref().and_then(|x| x.stick.as_ref());
        let mut errors = flush_disks(PAUSE_PATIENCE, nvme, &self.blk_devices, &self.sata_disks, stick);
        if let Some(Err(err)) = self.nvram.as_ref().map(|nvram| nvram.flush()) {
            errors.push(format!("flush OVMF NVRAM failed: {err}"));
        }
        if errors.is_empty() { Ok(()) } else { Err(format!("VM remains paused: {}", errors.join(", "))) }
    }

    fn cont(&self) -> Result<(), String> {
        self.vcpus.cont().map_err(|e| e.to_string())?;
        if let Some(card) = &self.net_card {
            card.set_paused(false);
        }
        if let Some(sound) = &self.sound {
            sound.set_paused(false);
        }
        if let Some(camera) = &self.camera {
            camera.set_paused(false);
        }
        self.pause_picture(false);
        Ok(())
    }

    fn powerdown(&self) -> Result<(), String> {
        self.ask_to_shut_down(false);
        Ok(())
    }

    fn powerdown_by_force(&self) -> Result<(), String> {
        self.ask_to_shut_down(true);
        Ok(())
    }

    fn reset(&self) -> Result<(), String> {
        if self.vcpus.status().exit_reason.is_some() {
            return Err("the VM is shutting down".to_string());
        }
        // The next system isn't the one that was to shut down.
        if let Some(shutdown) = &self.shutdown {
            shutdown.forget();
        }
        self.vcpus.request_reset(WhpResetCause::Host);
        Ok(())
    }

    fn quit(&self) {
        self.vcpus.request_shutdown(ExitReason::Quit);
    }

    fn send_key(&self, qcode: &str) -> Result<(), String> {
        self.last_key.pressed();
        self.input.send_key(qcode)
    }

    fn send_input(&self, events: &[VmmInputEvent]) -> Result<(), String> {
        self.last_key.note(events);
        self.input.send_input(events)
    }

    fn last_key(&self) -> Option<Duration> {
        self.last_key.ago()
    }

    fn system_said(&self) -> Option<bool> {
        self.knows_system.then(|| self.com1.system_said())
    }

    fn input_order(&self) -> Option<Arc<InputOrder>> {
        Some(Arc::clone(&self.input.order))
    }

    fn has_relative_mouse(&self) -> bool {
        self.input.has_relative_mouse()
    }

    fn select_pointer(&self, relative: bool) -> Result<(), String> {
        self.input.select_pointer(relative)
    }

    fn block_stats(&self) -> BlockStats {
        let moved = self.primary_disk.and_then(|controller| match controller {
            DiskController::Nvme => self.nvme_primary.as_ref().map(|disk| (disk.rd_bytes(), disk.wr_bytes())),
            DiskController::Virtio => self.blk_devices.first().map(|disk| (disk.rd_bytes(), disk.wr_bytes())),
            DiskController::Sata => self.sata_disks.first()?.disk_bytes(),
        });
        let (hd_rd_bytes, hd_wr_bytes) = moved.unwrap_or_default();
        let cd_rd_bytes = match (self.usb_disc(), &self.ahci) {
            (Some(xhci), _) => xhci.cd_rd_bytes(),
            (None, Some(ahci)) => ahci.cd_rd_bytes(),
            (None, None) => 0,
        };
        BlockStats { hd_wr_bytes, hd_rd_bytes, cd_rd_bytes }
    }

    /// Never asked for, see [`Self::refuses`].
    fn audio_mixer(&self, _desired: Option<(u8, bool)>) -> Result<(u8, bool), String> {
        Err("not there on Windows yet".to_string())
    }

    /// Never asked for, see [`Self::refuses`].
    fn accel_stats(&self) -> AccelStats {
        AccelStats::default()
    }

    fn tso_enabled(&self) -> bool {
        true
    }

    fn sandbox_status(&self) -> (&'static str, Vec<String>) {
        match self.sandbox.get() {
            Some(report) => (report.state, report.reasons.iter().map(|reason| reason.to_string()).collect()),
            None => ("unknown", Vec::new()),
        }
    }

    fn change_disc(&self, path: Option<&str>, force: bool) -> Result<(), String> {
        let Some(xhci) = self.usb_disc() else {
            return self.sata_disc()?.change_disc(0, path.map(Path::new), force);
        };
        let Some(path) = path else { return xhci.change_disc(None, force).map_err(|e| e.to_string()) };
        // As the other one does, not under the controller's lock. On a network share that is gone this takes for
        // good, and the guest and the machine's end would wait for that lock.
        let disc = open_nofollow(OpenOptions::new().read(true), Path::new(path));
        let disc = OwnedObject::from(disc.map_err(|e| format!("open '{path}': {e}"))?);
        xhci.change_disc_fd(disc, force).map_err(|e| e.to_string())
    }

    fn eject_disc(&self) -> Result<(), String> {
        match self.usb_disc() {
            Some(xhci) => xhci.eject_disc(false).map_err(|e| e.to_string()),
            None => self.sata_disc()?.eject_disc(0, false),
        }
    }

    fn screendump(&self, path: &str) -> Result<(u32, u32), String> {
        let ramfb = self.ramfb.as_ref().ok_or("the machine has no screen, which --frame-sock gives it")?;
        let picture = ramfb.picture().ok_or("the guest shows nothing")?;
        // Never over a file that is there.
        let file = OpenOptions::new().write(true).create_new(true).open(path);
        let mut file = BufWriter::new(file.map_err(|e| format!("make '{path}': {e}"))?);
        let written = picture.write_bmp(&mut file).and_then(|()| file.flush());
        written.map_err(|e| format!("write '{path}': {e}"))?;
        Ok((picture.width, picture.height))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_key_that_goes_down_counts_as_typed() {
        let last = LastKey::default();
        let up = VmmInputEvent::Key { code: 30, down: false };
        last.note(&[up, VmmInputEvent::Abs { axis: 0, value: 1 }, VmmInputEvent::Sync]);
        last.note(&[VmmInputEvent::Button { code: 0, down: true }]);
        assert_eq!(last.ago(), None);
        last.note(&[VmmInputEvent::Key { code: 30, down: true }, up]);
        assert!(last.ago().is_some_and(|ago| ago < Duration::from_secs(60)));
    }
}
