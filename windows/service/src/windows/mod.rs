//! The service on Windows: the service manager's way in ([`scm`]), the pipe the app asks on
//! ([`pipe`]), the folder the machines are kept in ([`folder`]), and the work, which is
//! `guesthouse-host-windows`'s.

mod collect;
mod console_certificate;
mod curl;
mod folder;
mod mcp_screen;
mod pipe;
mod scm;
mod security;
mod session;
mod shown;
mod to_helper;
pub(crate) mod viewer;

use crate::report_parts::{tail_file, without_refusals};
use crate::requests::{GRACE, Opened, Service, Stops, ViewSettings, Work, open_relay};
use crate::store::Store;
use guesthouse_control::{CardInfo, NativeVmm, PIPE, VmmBackend};
use guesthouse_hcs::gpu;
use guesthouse_hcs::host;
use guesthouse_hcs::system::ComputeSystem;
use guesthouse_host_windows::events::Sink;
use guesthouse_host_windows::guest_ctl::GuestCtl;
use guesthouse_host_windows::hyper_v::{Enabled, WindowsFeature};
use guesthouse_host_windows::native_vmm::HeldShares;
use guesthouse_host_windows::settings::{BootSettings, PrepareSettings};
use guesthouse_host_windows::windows::hyper_v::KeptFeature;
use guesthouse_host_windows::windows::network as host_network;
use guesthouse_host_windows::windows::{self as host_work, boot, drive_setup, native_vmm, prepare};
use guesthouse_relay::Through;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use viewer::{Machine, Native};

/// How much of the service's log and the installer's a report takes: their ends.
const LOG_TAIL: u64 = 512 * 1024;

/// How long a window that opens waits for a machine that has no VMM now, as its guest restarts.
const NEXT_VMM: Duration = Duration::from_secs(5);

/// The work itself, as `guesthouse-hcs-boot` does it.
pub struct HostWork {
    network: host_network::RealNetwork,
    /// The machines on Guesthouse's own VMM.
    native: Arc<native_vmm::Running>,
    /// Windows' feature that it runs on.
    platform: KeptFeature,
}

impl Default for HostWork {
    fn default() -> Self {
        Self {
            network: Default::default(),
            native: Default::default(),
            platform: KeptFeature::new(WindowsFeature::HypervisorPlatform),
        }
    }
}

impl HostWork {
    /// The machine if it's on Guesthouse's own VMM. One that will have a VMM soon is waited for, up to `patience`.
    fn native(&self, id: &str, patience: Duration) -> Option<Native> {
        let run = self.native.run(id)?;
        let until = Instant::now() + patience;
        loop {
            match self.native.now(&run) {
                native_vmm::Now::Runs(reach) => {
                    return Some(Native { reach: *reach, run, running: Arc::clone(&self.native) });
                }
                native_vmm::Now::Waits if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                _ => return None,
            }
        }
    }
}

impl Work for HostWork {
    fn prepare(&self, settings: &PrepareSettings, sink: &dyn Sink) -> Result<(), String> {
        prepare::prepare(settings, sink)
    }

    fn drives(&self) -> Vec<guesthouse_control::HostDrive> {
        guesthouse_host_windows::windows::partition_disk::host_drives()
    }

    fn net(&self) -> Option<&dyn crate::fetch::Net> {
        Some(&curl::Curl)
    }

    fn drive_check(
        &self,
        source: &guesthouse_control::DriveSource,
    ) -> Result<guesthouse_host_windows::drive_setup::check::Found, String> {
        drive_setup::check(source)
    }

    fn drive_setup(
        &self,
        source: &guesthouse_control::DriveSource,
        disk: &Path,
        remove: bool,
        card: &guesthouse_host_windows::settings::GpuChoice,
        sink: &dyn Sink,
    ) -> Result<(), String> {
        let card = guesthouse_host_windows::windows::chosen_card(card)?;
        drive_setup::arm(source, disk, remove, card.as_ref(), sink)
    }

    fn kept_drive_manifest(&self, disk: &Path) -> Option<String> {
        std::fs::read_to_string(drive_setup::kept_manifest(disk)).ok()
    }

    fn boot(
        &self,
        settings: &BootSettings,
        held: &HeldShares,
        sink: Arc<dyn Sink>,
        stop: Arc<AtomicBool>,
        ctl: GuestCtl,
    ) -> Result<(), String> {
        if settings.vmm_backend == VmmBackend::Native {
            return native_vmm::boot(settings, held, sink, stop, ctl, &self.native);
        }
        console_certificate_before(&settings.name, sink.as_ref());
        boot::boot_with(settings, sink, stop, ctl)
    }

    fn random(&self, bytes: &mut [u8]) {
        host::random_bytes(bytes);
    }

    fn native_vmm(&self) -> NativeVmm {
        native_vmm::available(&self.platform)
    }

    fn enable_platform(&self, progress: &mut dyn FnMut(u8)) -> Enabled {
        self.platform.enable(progress)
    }

    fn has_hyper_vs_devices(&self) -> bool {
        guesthouse_hcs::whp::has_hyper_vs_devices()
    }

    fn ports_of_its_vmm(&self, id: &str) -> Vec<u16> {
        self.native.ports_for_others(id)
    }

    fn can_bridge(&self) -> bool {
        native_vmm::can_bridge()
    }

    fn no_nesting(&self) -> Option<String> {
        guesthouse_hcs::whp::can_nest().err()
    }

    fn cards(&self) -> Vec<CardInfo> {
        match gpu::cards() {
            Ok(cards) => {
                let default = gpu::default_card(&cards).map(|card| card.interface_path.clone());
                cards
                    .iter()
                    .map(|card| CardInfo {
                        name: card.name.clone(),
                        memory_mb: card.memory.map(|bytes| bytes >> 20),
                        default: default.as_ref() == Some(&card.interface_path),
                    })
                    .collect()
            }
            Err(error) => {
                log(&format!("The cards couldn't be listed: {error}"));
                Vec::new()
            }
        }
    }

    fn files_owner(&self, path: &Path) -> Option<String> {
        security::owner_of(path)
    }

    fn profiles(&self) -> Vec<String> {
        security::profiles()
    }

    fn console_access(&self, owner: Option<&str>) -> Vec<String> {
        owner.map(str::to_owned).into_iter().chain([security::ADMINISTRATORS.to_owned()]).collect()
    }

    fn grow(&self, disk: &Path, size_gb: u64) -> Result<(), String> {
        host_work::grow_disk(disk, size_gb)
    }

    fn disk_size_gb(&self, disk: &Path) -> Option<u64> {
        host_work::disk_size_gb(disk)
            .inspect_err(|error| log(&format!("The size of {} couldn't be read: {error}", disk.display())))
            .ok()
    }

    fn disks(&self) -> &dyn guesthouse_host_windows::snapshots::Disks {
        &host_work::RealDisks
    }

    fn report_parts(&self) -> Vec<(String, Result<String, String>)> {
        let mut parts = Vec::new();
        let service_log = LOG
            .get()
            .ok_or_else(|| "The service keeps no log.".to_owned())
            .and_then(|path| tail_file(path, LOG_TAIL).map(|text| without_refusals(&text)));
        parts.push(("service.log".to_owned(), service_log));
        let setup_log = std::env::current_exe()
            .map_err(|error| format!("The install folder isn't known: {error}"))
            .and_then(|exe| {
                let folder = exe.parent().ok_or_else(|| "The install folder isn't known.".to_owned())?;
                tail_file(&folder.join("setup.log"), LOG_TAIL)
            });
        parts.push(("setup.log".to_owned(), setup_log));
        parts.extend(collect::host_parts().into_iter().map(|part| (part.name, part.text)));
        parts
    }

    fn network(&self) -> &dyn guesthouse_host_windows::network::Network {
        &self.network
    }

    fn port_free(&self, port: u16) -> bool {
        guesthouse_host_windows::ssh::port_free(port)
    }

    fn udp_port_free(&self, port: u16) -> bool {
        guesthouse_relay::udp_port_free(port)
    }

    /// Announced through Windows' own mDNS responder, by the machine's name.
    fn open_view(&self, view: &ViewSettings) -> Result<Opened, String> {
        open_relay(view, Box::new(guesthouse_host_windows::announce::DnsSd::new()))
    }

    fn way_to_view(&self, id: &str) -> Option<Through> {
        self.native.reach(id)?.view
    }

    fn private_folder(&self, folder: &Path) -> Result<(), String> {
        folder::private_folder(folder)
    }

    fn free_space(&self, folder: &Path) -> Result<u64, String> {
        folder::free_space(folder)
    }

    fn log(&self, text: &str) {
        log(text);
    }

    fn open_viewer(&self, id: &str, name: &str, linux: bool, card: Option<&str>) -> Result<(), String> {
        let native = self.native(id, NEXT_VMM);
        let opened = viewer::open(Machine { id, name, linux, own_vmm: native.as_ref() }, card);
        log(&format!(
            "{name}'s viewer: {}",
            opened.as_ref().map_or_else(|error| error.as_str(), |()| "started")
        ));
        opened
    }

    fn open_mcp_screen(
        &self,
        id: &str,
        name: &str,
        linux: bool,
        card: Option<&str>,
    ) -> Result<String, String> {
        let native = self.native(id, NEXT_VMM);
        let opened = mcp_screen::open(Machine { id, name, linux, own_vmm: native.as_ref() }, card);
        log(&format!(
            "{name}'s mcp screen: {}",
            opened.as_ref().map_or_else(|error| error.as_str(), String::as_str)
        ));
        opened
    }

    fn capture_preview(&self, id: &str, name: &str, linux: bool, card: Option<&str>) -> Result<(), String> {
        let native = self.native(id, Duration::ZERO);
        viewer::capture_preview(Machine { id, name, linux, own_vmm: native.as_ref() }, card)
    }

    fn hurry(&self, id: &str) {
        self.native.hurry(id);
    }

    fn pause(&self, id: &str, on: bool, sink: &dyn Sink) -> Result<(), String> {
        self.native.pause(id, on, sink)
    }

    fn end(&self, id: &str) {
        if let Some(ended) = self.native.end(id) {
            if let Err(error) = ended {
                log(&format!("{id} couldn't be stopped: {error}"));
            }
            return;
        }
        if let Some(machine) = ComputeSystem::open(id) {
            log(&format!("{id} was still running, with nothing watching it, so it's stopped."));
            if let Err(error) = machine.terminate() {
                log(&format!("{id} couldn't be stopped: {error}"));
            }
        }
    }
}

/// Makes sure the certificate a machine's console is served with is there before the machine starts,
/// as its worker process looks for it when a console first connects. A machine starts without it
/// too: only its console doesn't open.
fn console_certificate_before(id: &str, sink: &dyn Sink) {
    match console_certificate::ensure() {
        Ok(None) => {}
        Ok(Some(made)) => {
            log(&made);
            sink.note(made);
        }
        Err(error) => {
            log(&format!("{id}: the console's certificate couldn't be made: {error}"));
            sink.problem(format!(
                "Its console won't open this time, as the certificate Windows wants before it serves it couldn't be made: {error}"
            ));
        }
    }
}

/// Where the service writes what nobody is watching for: its start and stop, and refusals.
static LOG: OnceLock<PathBuf> = OnceLock::new();
/// Whether it runs at a prompt, where the log is printed too.
static AT_PROMPT: AtomicBool = AtomicBool::new(false);

pub(crate) fn log(text: &str) {
    if AT_PROMPT.load(Ordering::Relaxed) {
        eprintln!("{text}");
    }
    let Some(path) = LOG.get() else { return };
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{seconds} {text}");
    }
}

const USAGE: &str = "\
guesthouse-service run [--machines FOLDER]
    Serves the app from this prompt, which must be elevated, until Ctrl+C.
guesthouse-service service [--machines FOLDER]
    How the service manager starts it.
guesthouse-service forget-certificate
    Removes the certificate the service made for the machines' consoles, and its key, as
    uninstalling does, from a prompt that must be elevated. It says what it did on its output.

The machines are kept in %ProgramData%\\Guesthouse\\machines unless --machines names another
folder. The service makes that folder its own, for the system and administrators only, so it
must be a new folder, or one of the service's, in a place ordinary users can't change.";

pub fn main(args: Vec<String>) -> ExitCode {
    let (word, options) = args.split_first().map_or(("", &[][..]), |(word, rest)| (word.as_str(), rest));
    let root = match options {
        [] => None,
        [flag, folder] if flag == "--machines" => Some(PathBuf::from(folder)),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    match word {
        "run" => run_here(root),
        "service" => scm::run(root),
        "forget-certificate" if root.is_none() => forget_certificate(),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::FAILURE
        }
    }
}

fn run_here(root: Option<PathBuf>) -> ExitCode {
    AT_PROMPT.store(true, Ordering::Relaxed);
    if !host::is_elevated() {
        eprintln!(
            "The service needs an elevated prompt, as HCS does. Open Terminal with Run as administrator and run it again."
        );
        return ExitCode::FAILURE;
    }
    let ctrl_c = match host::catch_ctrl_c() {
        Ok(flag) => flag,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let service = match start(root) {
        Ok(service) => service,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "Serving the app on {PIPE}, with the machines in {}. Ctrl+C stops.",
        service.machines().store.root().display()
    );
    while !ctrl_c.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(250));
    }
    println!(
        "Stopping. Running guests are asked to shut down, and stopped if they haven't in {} s.",
        GRACE.as_secs()
    );
    service.stop_all(GRACE, Stops::Alone);
    ExitCode::SUCCESS
}

/// Removes the service's own console certificate, for the uninstaller, which reads what this prints.
fn forget_certificate() -> ExitCode {
    match console_certificate::forget() {
        Ok(0) => println!("The service had no certificate of its own for the consoles."),
        Ok(removed) => {
            println!("Removed the service's {removed} certificate(s) for the consoles, and their keys.")
        }
        Err(error) => {
            println!("{error}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

/// The machines' folder: the one asked for, or the service's own under ProgramData.
fn machines_folder(asked: Option<PathBuf>) -> (PathBuf, bool) {
    match asked {
        Some(folder) => (folder, false),
        None => {
            let data = std::env::var_os("ProgramData")
                .map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
            (data.join("Guesthouse").join("machines"), true)
        }
    }
}

/// Makes the machines' folder the service's own, then serves the pipe on threads of its own.
pub(crate) fn start(asked: Option<PathBuf>) -> Result<Arc<Service<HostWork>>, String> {
    let (root, own_parent) = machines_folder(asked);
    let root = std::path::absolute(&root).map_err(|error| format!("{}: {error}", root.display()))?;
    folder::secure(&root, own_parent)?;
    let _ = LOG.set(log_path(&root, own_parent));
    log(&format!("The service starts, version {}.", guesthouse_control::WINDOWS_VERSION));
    let store = Store::new(root).with_hold(Arc::new(folder::hold));
    let service = Service::new(store, HostWork::default());
    pipe::listen(PIPE, Arc::clone(&service))?;
    Ok(service)
}

/// The log goes beside the machines' folder when that's the service's own too, or in it.
fn log_path(root: &Path, own_parent: bool) -> PathBuf {
    match root.parent().filter(|_| own_parent) {
        Some(parent) => parent.join("service.log"),
        None => root.join("service.log"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use guesthouse_host_windows::events::Kept;

    /// It's refused in the native VMM's own words, so that was asked and Hyper-V wasn't.
    #[test]
    fn a_machine_on_the_native_backend_is_not_hyper_vs_to_run() {
        let folder = std::env::temp_dir().join(format!("gh-service-native-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let disk = folder.join("win.vhdx");
        std::fs::write(&disk, b"vhdxfile").unwrap();
        let settings =
            BootSettings { vmm_backend: VmmBackend::Native, ..BootSettings::new("guesthouse-test", disk) };
        let (sink, stop) = (Arc::new(Kept::default()), Arc::new(AtomicBool::new(false)));
        let refused = HostWork::default()
            .boot(&settings, &HeldShares::default(), sink, stop, GuestCtl::new())
            .unwrap_err();
        assert!(refused.contains("Guesthouse's own VMM isn't ready"), "{refused}");
        let _ = std::fs::remove_dir_all(&folder);
    }
}
