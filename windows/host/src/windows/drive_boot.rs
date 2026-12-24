//! Boots a machine from some of a host drive's partitions (`partition_disk`), with no card and no
//! network, and prints what the guest writes on COM1 until it stops, its time is up or `stop` is
//! set: once to be told to shut it down from inside, again to stop it at once. For trying a drive's system as a
//! guest; the machine's record and firmware settings are kept beside `disk`, which isn't there: a
//! drive's machine has no disk of its own. The app's machines boot here through the service, with a
//! console the viewer shows and a network card.

use super::need_elevation;
use super::partition_disk::{self, Choice};
use crate::events::{Event, Sink, State};
use crate::machine::{Guest, Machine};
use crate::record::Record;
use crate::settings::GpuChoice;
use guesthouse_hcs::gpu::Card;
use guesthouse_hcs::host;
use guesthouse_hcs::hvsock::parse_guid;
use guesthouse_hcs::network;
use guesthouse_hcs::schema::{Attachment, AttachmentType, Gpu, ModifySettingRequest};
use guesthouse_hcs::serial::{self, SerialPort, Server};
use guesthouse_hcs::services;
use guesthouse_hcs::system::{self, ComputeSystem};
use guesthouse_hcs::worker;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_secs(1);
/// How long the serial port may take to appear once the machine starts.
const SERIAL_WAIT: Duration = Duration::from_secs(30);
/// How long after the warning a guest is stopped once its time is up.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(120);
/// The longest line kept from the guest before it's printed anyway.
const LONGEST_LINE: usize = 4096;

#[derive(Debug, Clone)]
pub struct DriveBootSettings {
    pub name: String,
    pub choice: Choice,
    /// Where a disk of its own would be: its record and firmware settings are kept beside it.
    pub disk: PathBuf,
    pub memory_mb: u64,
    pub processors: u32,
    pub for_minutes: Option<u64>,
    /// Who may open its console, which the viewer shows. With nobody, it has none.
    pub console_access: Vec<String>,
    pub network: bool,
    /// The adapter its network is bridged onto, or none for Guesthouse's shared network.
    pub bridge: Option<String>,
    /// The card it's given by GPU-PV once it runs. The system on the partitions uses it only if it
    /// has the guest's half (dxgkrnl and Guesthouse's display driver); without them it's unused.
    pub gpu: GpuChoice,
}

pub fn boot(settings: &DriveBootSettings, sink: Arc<dyn Sink>, stop: Arc<AtomicBool>) -> Result<(), String> {
    need_elevation()?;
    if let Some(folder) = settings.disk.parent() {
        #[allow(clippy::disallowed_methods)] // the host's own folder for the machine's record and firmware
        std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    }
    let mut record = Record::load(&settings.disk)?;
    if record.guest != Guest::Linux || !record.installed {
        record = Record { guest: Guest::Linux, installed: true, ..record };
        record.save(&settings.disk)?;
    }
    if let Some(earlier) = ComputeSystem::open(&settings.name) {
        sink.note(format!(
            "A machine called {} is still there from an earlier run. Stopping it.",
            settings.name
        ));
        if let Err(error) = earlier.terminate() {
            sink.problem(error.to_string());
        }
    }
    #[allow(clippy::disallowed_methods)] // the host's own file beside the machine's record
    let setup_disk = Some(super::drive_setup::setup_disk(&settings.disk)).filter(|path| path.is_file());
    let card = card_of_start(super::chosen_card(&settings.gpu), setup_disk.is_some())?;
    let note_sink = Arc::clone(&sink);
    if let Some(path) = &setup_disk {
        super::when_released(|| super::drive_setup::is_on_nothing(path))?;
    }
    // The setup's start boots from the setup's disk and doesn't see the EFI partition at all.
    let served = match &setup_disk {
        Some(_) => super::drive_setup::setup_choice(&settings.choice)?,
        None => settings.choice.clone(),
    };
    let mut disk = partition_disk::serve(&served, &settings.name, &move |text| note_sink.note(text))?;
    let (_endpoint, adapter) = if settings.network {
        if record.mac.is_none() {
            record.mac = Some(network::mac_from(&host::new_guid().map_err(|error| error.to_string())?));
            record.save(&settings.disk)?;
        }
        let mac = record.mac.clone().expect("given just now");
        super::boot::plug_in(&mac, settings.bridge.as_deref(), sink.as_ref())?
    } else {
        (None, None)
    };
    if setup_disk.is_some() {
        sink.note(
            "This start boots from Guesthouse's setup disk, sets up the system on its partitions for Guesthouse, then turns the machine off. Its EFI partition is left out of it.",
        );
    }
    let pipe_tag = serial::pipe_tag().map_err(|error| error.to_string())?;
    let machine = Machine {
        name: settings.name.clone(),
        pipe_tag,
        // Not a disk of its own: only where its record and firmware settings go, beside it.
        disk: settings.disk.clone(),
        memory_mb: settings.memory_mb,
        processors: settings.processors,
        tpm: false,
        nested_virtualization: false,
        network: adapter,
        guest: Guest::Linux,
        more_disks: Vec::new(),
        console_access: settings.console_access.clone(),
        shares: Vec::new(),
    };
    let mut document = machine.document();
    let path = disk.path()?;
    for controller in document.virtual_machine.devices.scsi.values_mut() {
        controller.attachments.insert(
            "0".to_owned(),
            Attachment { r#type: AttachmentType::PassThru, path: path.clone(), read_only: None },
        );
    }
    // The setup's disk, for the one start `drive_setup::arm` readied, booted first.
    if let Some(path) = &setup_disk {
        crate::drive_setup::setup_disk::boot_setup_disk(&mut document, &path.to_string_lossy());
    }
    let state = [machine.guest_state_path(), machine.runtime_state_path()];
    system::ensure_guest_state_file(&state[0]).map_err(|error| error.to_string())?;
    system::ensure_runtime_state_file(&state[1]).map_err(|error| error.to_string())?;
    for path in state.iter().chain(setup_disk.iter()) {
        system::grant_vm_access(&machine.name, path).map_err(|error| error.to_string())?;
    }
    // The machine's worker opens the disk itself, as its own account.
    system::grant_vm_access(&machine.name, std::path::Path::new(&disk.path()?))
        .map_err(|error| format!("The machine couldn't be let open {path}: {error}"))?;
    disk.path()?;
    let running = ComputeSystem::create(&machine.name, &document).map_err(|error| {
        let sent = serde_json::to_string_pretty(&document).unwrap_or_default();
        format!("{error}\n\nThe document sent:\n{sent}")
    })?;
    // Making it took a while, and the guest writes to the disk from here on.
    if let Err(reason) = disk.check() {
        if let Err(error) = running.terminate() {
            sink.problem(error.to_string());
        }
        drop(running);
        return Err(disk.refuse(&reason));
    }
    running.start().map_err(|error| error.to_string())?;
    sink.note(format!("{} started from {path}.", machine.name));
    // HCS gives a GPU only to a running machine.
    if let Some(card) = &card {
        match running.modify(&ModifySettingRequest::gpu(&Gpu::list([card.interface_path.as_str()]))) {
            Ok(()) => sink.note(format!("It has {} by GPU-PV.", card.name)),
            Err(error) => sink.problem(format!("It runs without its card, as HCS refused it: {error}")),
        }
    }
    if !machine.console_access.is_empty() {
        sink.note(format!("Its console is {}.", machine.console_pipe()));
        sink.console(&machine.console_pipe());
    }
    sink.state(State::Running);

    let ended = Arc::new(AtomicBool::new(false));
    match running.properties().map_err(|error| error.to_string()).and_then(|properties| {
        parse_guid(&properties.runtime_id).ok_or_else(|| format!("runtime ID {:?}", properties.runtime_id))
    }) {
        Ok(id) => {
            let (pipe, sink, ended) = (machine.serial_pipe(), Arc::clone(&sink), Arc::clone(&ended));
            let account = worker::account(id);
            thread::spawn(move || print_serial(&pipe, account, sink.as_ref(), &ended));
        }
        Err(error) => sink.problem(format!("The guest's serial port is left unread: {error}")),
    }
    let waited = wait(&running, &stop, settings.for_minutes, sink.as_ref());
    ended.store(true, Ordering::SeqCst);
    drop(running);
    drop(disk);
    sink.note("The guest's disk is given back: logged out, and its partitions unlocked.");
    if setup_disk.is_some()
        && let Err(error) = super::drive_setup::finish(&settings.disk, sink.as_ref())
    {
        sink.problem(format!("After the setup's start: {error}"));
    }
    waited
}

/// The card a start gives the machine. The start that sets the system up, or takes the setup out, does it without a
/// card too, so it goes on if the machine's one is no longer in the PC.
fn card_of_start(found: Result<Option<Card>, String>, from_setup_disk: bool) -> Result<Option<Card>, String> {
    if from_setup_disk { Ok(found.unwrap_or_default()) } else { found }
}

fn print_serial(pipe: &str, account: String, sink: &dyn Sink, ended: &AtomicBool) {
    let service = services::process(services::HOST_COMPUTE)
        .map(|process| Server::Service { name: services::HOST_COMPUTE.to_owned(), process });
    let servers: Vec<Server> = service.into_iter().chain([Server::Account(account)]).collect();
    let since = Instant::now();
    let port = loop {
        match SerialPort::open(pipe, &servers) {
            Ok(port) => break port,
            Err(error) if since.elapsed() > SERIAL_WAIT || ended.load(Ordering::SeqCst) => {
                sink.problem(format!("The guest's serial port couldn't be opened: {error}"));
                return;
            }
            Err(_) => thread::sleep(Duration::from_millis(200)),
        }
    };
    let mut line = Vec::new();
    let mut buffer = [0u8; 4096];
    while let Ok(count) = port.read(&mut buffer) {
        if count == 0 {
            break;
        }
        for &byte in &buffer[..count] {
            if byte == b'\n' || line.len() >= LONGEST_LINE {
                let text: String = String::from_utf8_lossy(&line)
                    .chars()
                    .filter(|character| !character.is_control() || *character == '\t')
                    .collect();
                sink.event(Event::Guest(text));
                line.clear();
            } else if byte != b'\r' {
                line.push(byte);
            }
        }
    }
}

/// Whether a machine that has run for `ran` is to be stopped by its `limit`: warned as it's reached, or
/// stopped a grace later if someone was `asked` already. Without one, only a person stops it.
fn time_is_up(ran: Duration, limit: Option<Duration>, asked: bool) -> bool {
    limit.is_some_and(|limit| ran >= if asked { limit + SHUTDOWN_GRACE } else { limit })
}

fn wait(
    running: &ComputeSystem,
    stop: &AtomicBool,
    minutes: Option<u64>,
    sink: &dyn Sink,
) -> Result<(), String> {
    let started = Instant::now();
    let limit = minutes.map(|minutes| Duration::from_secs(minutes * 60));
    let mut asked = false;
    loop {
        thread::sleep(POLL);
        if stop.swap(false, Ordering::SeqCst) || time_is_up(started.elapsed(), limit, asked) {
            if asked {
                sink.note("Stopping it now.");
                return running.terminate().map_err(|error| error.to_string());
            }
            asked = true;
            sink.state(State::Stopping);
            // A system of the user's own has no agent of Guesthouse's to ask, and the machine offers
            // no shutdown integration service (HCS answers ERROR_NOT_FOUND), so only the guest can
            // shut itself down cleanly.
            sink.note(
                "Shut the guest down from inside it (its menu, or poweroff): from here it can only be stopped \
                 at once, as pulling its plug would. Asking again does that.",
            );
        }
        match running.properties() {
            Ok(properties) if properties.stopped() => {
                sink.note(format!("The machine stopped: {} {}", properties.state, properties.exit_type));
                return Ok(());
            }
            Ok(_) => {}
            Err(error) => sink.problem(format!("The machine's state can't be read: {error}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_setups_start_goes_on_without_a_card_that_is_gone() {
        let gone = || Err("No card matches the one asked for.".to_owned());
        assert!(card_of_start(gone(), false).is_err());
        assert!(card_of_start(gone(), true).unwrap().is_none());
        let here = Card {
            name: "A card".into(),
            instance_id: String::new(),
            interface_path: String::new(),
            service: String::new(),
            driver_folder: None,
            memory: None,
        };
        for from_setup_disk in [false, true] {
            let given = card_of_start(Ok(Some(here.clone())), from_setup_disk).unwrap();
            assert_eq!(given.unwrap().name, "A card");
        }
    }

    #[test]
    fn only_a_machine_with_a_limit_is_stopped_by_the_clock() {
        let minutes = |minutes: u64| Duration::from_secs(minutes * 60);
        // Someone pressed Shut Down and the guest isn't shut down yet, however long that takes.
        assert!(!time_is_up(minutes(600), None, true));
        let limit = Some(minutes(10));
        assert!(!time_is_up(minutes(9), limit, false));
        assert!(time_is_up(minutes(10), limit, false));
        assert!(!time_is_up(minutes(11), limit, true), "it has its grace");
        assert!(time_is_up(minutes(12), limit, true));
    }
}
