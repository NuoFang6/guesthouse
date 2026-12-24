use super::*;
use guesthouse_control::{Machine, SnapshotInfo, System};
use guesthouse_host_windows::guest_ctl::LineWriter;
use guesthouse_remote_view_core::ctl_wire::{answer_lines, read_request};
use std::sync::mpsc::{Sender, channel};

/// Work that makes a disk as a file, and runs a machine until it's asked to stop.
#[derive(Default)]
struct Pretend {
    fail_prepare: bool,
    linux_installer: Option<PathBuf>,
    ended: Mutex<Vec<String>>,
    hurried: Mutex<Vec<String>>,
    /// Whether ending a machine takes until this is unset.
    ends_hang: AtomicBool,
    /// Each viewer asked for: the machine's ID, and whether it's a Linux guest.
    viewers: Mutex<Vec<(String, bool)>>,
    booted: Mutex<Vec<BootSettings>>,
    prepared: Mutex<Vec<PrepareSettings>>,
    grown: Mutex<Vec<u64>>,
    net: FakeNet,
    /// The way to distributions' servers, where a test gives one.
    downloads: Option<Box<dyn crate::fetch::Net>>,
    /// A guest that says nothing of its address.
    silent: AtomicBool,
    /// Ports another program has.
    busy_ports: Mutex<Vec<u16>>,
    /// The bytes free wherever a machine is moved to. Plenty, unless it says.
    free_space: Option<u64>,
    disks: FileDisks,
    /// The disks are Windows' own, and not the files that stand in for them.
    #[cfg(windows)]
    real_disks: bool,
    /// remoteman's host in the guest, at the far end of its serial port.
    remoteman: Arc<Remoteman>,
    /// The service's log.
    logged: Mutex<Vec<String>>,
    /// The address of this PC's that packets to a guest leave from, when a test says.
    source: Mutex<Option<std::net::Ipv4Addr>>,
    /// Who owns which file, where a test says; nobody's else. The profiles this PC keeps.
    owners: Vec<(PathBuf, String)>,
    profiles: Vec<String>,
    /// Each drive machine readied to be set up (or have the setup taken out).
    drive_setups: Mutex<Vec<(guesthouse_control::DriveSource, bool)>>,
    /// The PC's drives, if they aren't `drive::two_drives`.
    drives_now: Mutex<Option<Vec<guesthouse_control::HostDrive>>>,
    /// Run once while a drive's system is looked at, for what comes in between.
    during_check: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Whether this PC has Guesthouse's own VMM. It hasn't, unless a test says.
    native_vmm: NativeVmm,
    /// Runs its machines for real, where a test says how.
    boots: Option<Box<Boots>>,
    /// Each machine paused, or let go on, by its ID, and why the VMM won't, where a test says.
    paused: Mutex<Vec<(String, bool)>>,
    keeps: Mutex<Option<String>>,
    /// Pauses its machines for real, where a test says how.
    pauses: Option<Box<Pauses>>,
}

type Pauses = dyn Fn(&str, bool, &dyn Sink) -> Result<(), String> + Send + Sync;

type Boots =
    dyn Fn(&BootSettings, Arc<dyn Sink>, Arc<AtomicBool>, GuestCtl) -> Result<(), String> + Send + Sync;

/// The user who asks, in these tests, but where one says otherwise.
const USER: &str = "S-1-5-21-1-2-3-1001";

/// This PC's address on its network, in these tests.
const THIS_PC: std::net::Ipv4Addr = std::net::Ipv4Addr::new(192, 168, 1, 20);

/// remoteman's host in a pretend Windows guest: it keeps the words of each `ctl` request that
/// reaches it, answers `status` with `status`, and everything else with `ok`.
#[derive(Default)]
struct Remoteman {
    status: Mutex<String>,
    asked: Mutex<Vec<String>>,
    model: Mutex<Model>,
}

/// What remoteman's host holds, as far as pairing goes. It answers `status` from this when no
/// answer is set, and the commands change it as remoteman's would.
#[derive(Default)]
struct Model {
    pairing: bool,
    /// A device waiting: its name, fingerprint and code.
    pending: Option<(String, String, String)>,
    /// The devices trusted: fingerprint, name, and their own clipboard and files.
    devices: Vec<(String, String, bool, bool)>,
    /// The host-wide clipboard and files.
    clipboard: bool,
    files: bool,
    /// The name of the device that leads.
    client: Option<String>,
}

impl Model {
    fn status(&self) -> String {
        let device = |(fingerprint, name, clipboard, files): &(String, String, bool, bool)| {
            serde_json::json!({"fingerprint": fingerprint, "name": name, "connected": self.client.as_ref() == Some(name),
                "permissions": {"clipboard": clipboard, "files": files}})
        };
        serde_json::json!({
            "pairing": self.pairing,
            "pending": self.pending.as_ref().map(|(name, fingerprint, code)| serde_json::json!({"name": name, "fingerprint": fingerprint, "code": code, "seconds": 55})),
            "client": self.client.as_ref().map(|name| serde_json::json!({"name": name})),
            "devices": self.devices.iter().map(device).collect::<Vec<_>>(),
            "clipboard": self.clipboard,
            "files": self.files,
        })
        .to_string()
    }

    fn run(&mut self, words: &[String]) {
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        match words.as_slice() {
            ["pair", "on"] => self.pairing = true,
            ["pair", "off"] => (self.pairing, self.pending) = (false, None),
            ["pair", answer, named] if self.pending.as_ref().is_some_and(|waiting| waiting.1 == *named) => {
                let (name, fingerprint, _) = self.pending.take().unwrap();
                (*answer == "accept").then(|| self.devices.push((fingerprint, name, true, true)));
            }
            ["allow", "clipboard", on] => self.clipboard = *on == "on",
            ["allow", "files", on] => self.files = *on == "on",
            ["device", fingerprint, "allow", what, on] => {
                for device in self.devices.iter_mut().filter(|device| device.0 == *fingerprint) {
                    match *what {
                        "clipboard" => device.2 = *on == "on",
                        "files" => device.3 = *on == "on",
                        _ => {}
                    }
                }
            }
            ["revoke", fingerprint] => self.devices.retain(|device| device.0 != *fingerprint),
            _ => {}
        }
    }
}

impl Remoteman {
    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

/// The guest's serial port, as `ctl` writes to it: each request is answered at once, through the
/// handle, as the reader of the port would.
struct Port {
    remoteman: Arc<Remoteman>,
    ctl: GuestCtl,
}

impl LineWriter for Port {
    fn write_line(&self, line: &[u8]) -> io::Result<()> {
        let line = String::from_utf8_lossy(line).trim_end().to_owned();
        let Some(Ok((id, words))) = read_request(&line) else { return Ok(()) };
        self.remoteman.asked.lock().unwrap().push(words.join(" "));
        let said = if words == ["status"] {
            let set = self.remoteman.status.lock().unwrap().clone();
            if set.is_empty() { self.remoteman.model.lock().unwrap().status() } else { set }
        } else {
            self.remoteman.model.lock().unwrap().run(&words);
            "ok".into()
        };
        for part in answer_lines(id, 0, said.as_bytes()).unwrap() {
            self.ctl.take_line(&part);
        }
        Ok(())
    }
}

impl Work for Pretend {
    fn native_vmm(&self) -> NativeVmm {
        self.native_vmm.clone()
    }

    fn drives(&self) -> Vec<guesthouse_control::HostDrive> {
        self.drives_now.lock().unwrap().clone().unwrap_or_else(drive::two_drives)
    }

    fn drive_check(
        &self,
        source: &guesthouse_control::DriveSource,
    ) -> Result<guesthouse_host_windows::drive_setup::check::Found, String> {
        let between = self.during_check.lock().unwrap().take();
        if let Some(between) = between {
            between();
        }
        Ok(drive_setup::owners_arch(source))
    }

    fn drive_setup(
        &self,
        source: &guesthouse_control::DriveSource,
        _: &Path,
        remove: bool,
        _: &GpuChoice,
        _: &dyn Sink,
    ) -> Result<(), String> {
        self.drive_setups.lock().unwrap().push((source.clone(), remove));
        Ok(())
    }

    fn prepare(&self, settings: &PrepareSettings, sink: &dyn Sink) -> Result<(), String> {
        sink.note("making the disk");
        self.prepared.lock().unwrap().push(settings.clone());
        if self.fail_prepare {
            return Err("the image is broken".into());
        }
        fs::write(&settings.disk, b"disk").unwrap();
        fs::write(settings.disk.with_extension("account.txt"), "user: guesthouse\npassword: secret\n")
            .unwrap();
        // Its card is chosen as a first boot chooses it, and kept in its record.
        let mut record = Record { mac: Some(network::GUEST_CARD.into()), ..Record::default() };
        if let Some(installer) = &self.linux_installer {
            record = Record { guest: Guest::Linux, installer: Some(installer.clone()), ..record };
        }
        record.save(&settings.disk).unwrap();
        Ok(())
    }

    fn boot(
        &self,
        settings: &BootSettings,
        sink: Arc<dyn Sink>,
        stop: Arc<AtomicBool>,
        ctl: GuestCtl,
    ) -> Result<(), String> {
        self.booted.lock().unwrap().push(settings.clone());
        if let Some(boots) = &self.boots {
            return boots(settings, sink, stop, ctl);
        }
        sink.console(&format!(r"\\.\pipe\{}-{}-console", settings.name, self.booted.lock().unwrap().len()));
        sink.state(State::Running);
        ctl.attach(Arc::new(Port { remoteman: Arc::clone(&self.remoteman), ctl: ctl.clone() }), true);
        if !self.silent.load(Ordering::SeqCst) {
            sink.event(Event::Guest("guesthouse: address: 172.29.1.2".into()));
        }
        while !stop.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(5));
        }
        sink.state(State::Off);
        Ok(())
    }

    fn cards(&self) -> Vec<CardInfo> {
        vec![
            CardInfo { name: "Radeon Graphics".into(), memory_mb: Some(512), default: false },
            CardInfo { name: "NVIDIA GeForce RTX 5090".into(), memory_mb: Some(32 * 1024), default: true },
        ]
    }

    fn hurry(&self, id: &str) {
        self.hurried.lock().unwrap().push(id.to_owned());
    }

    fn end(&self, id: &str) {
        self.ended.lock().unwrap().push(id.to_owned());
        while self.ends_hang.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn pause(&self, id: &str, on: bool, sink: &dyn Sink) -> Result<(), String> {
        self.paused.lock().unwrap().push((id.to_owned(), on));
        if let Some(pauses) = &self.pauses {
            return pauses(id, on, sink);
        }
        self.keeps.lock().unwrap().clone().map_or(Ok(()), Err)?;
        sink.state(if on { State::Paused } else { State::Running });
        Ok(())
    }

    fn open_viewer(&self, id: &str, _name: &str, linux: bool, _card: Option<&str>) -> Result<(), String> {
        self.viewers.lock().unwrap().push((id.to_owned(), linux));
        Ok(())
    }

    fn files_owner(&self, path: &Path) -> Option<String> {
        self.owners.iter().find(|(file, _)| file == path).map(|(_, owner)| owner.clone())
    }

    fn profiles(&self) -> Vec<String> {
        self.profiles.clone()
    }

    fn console_access(&self, owner: Option<&str>) -> Vec<String> {
        owner.map(str::to_owned).into_iter().collect()
    }

    #[cfg_attr(not(windows), allow(unused_variables))]
    fn grow(&self, disk: &Path, size_gb: u64) -> Result<(), String> {
        #[cfg(windows)]
        if self.real_disks {
            return guesthouse_host_windows::windows::grow_own_disk(disk, size_gb);
        }
        self.grown.lock().unwrap().push(size_gb);
        Ok(())
    }

    fn disk_size_gb(&self, _: &Path) -> Option<u64> {
        Some(200)
    }

    fn disks(&self) -> &dyn Disks {
        #[cfg(windows)]
        if self.real_disks {
            return &guesthouse_host_windows::windows::RealDisks;
        }
        &self.disks
    }

    fn report_parts(&self) -> Vec<(String, Result<String, String>)> {
        let log = "started\nrefused: pid 4 asked for a thing\nstopped\n";
        vec![
            ("service.log".to_owned(), Ok(crate::report_parts::without_refusals(log))),
            ("windows.txt".to_owned(), Ok("ProductName: Windows 11 Pro\n".to_owned())),
            ("crashes.txt".to_owned(), Err("wevtutil isn't here.".to_owned())),
        ]
    }

    fn network(&self) -> &dyn Network {
        &self.net
    }

    fn port_free(&self, port: u16) -> bool {
        !self.busy_ports.lock().unwrap().contains(&port)
    }

    fn log(&self, text: &str) {
        self.logged.lock().unwrap().push(text.to_owned());
    }

    fn this_pcs_addresses(&self) -> Vec<std::net::Ipv4Addr> {
        vec![THIS_PC]
    }

    fn source_towards(&self, _: std::net::Ipv4Addr) -> Option<std::net::Ipv4Addr> {
        *self.source.lock().unwrap()
    }

    fn udp_port_free(&self, port: u16) -> bool {
        !self.net.state.lock().unwrap().busy_udp.contains(&port)
    }

    /// A relay that's only an entry in the double's calls, made as it opens and as it closes.
    fn open_view(&self, view: &ViewSettings) -> Result<Opened, String> {
        let mut state = self.net.state.lock().unwrap();
        state.calls.push(format!("open_view {} {}", view.port, view.upstream));
        if state.refuse_view {
            return Err("the port is taken".into());
        }
        state.views.push(view.port);
        let unlisted = state
            .name_taken
            .then(|| "The machine isn't announced on the network: the name is taken.".to_owned());
        Ok(Opened { relay: Box::new(Relay { net: Arc::clone(&self.net.state), port: view.port }), unlisted })
    }

    fn free_space(&self, _: &Path) -> Result<u64, String> {
        Ok(self.free_space.unwrap_or(u64::MAX))
    }

    fn net(&self) -> Option<&dyn crate::fetch::Net> {
        self.downloads.as_deref()
    }

    fn open_mcp_screen(
        &self,
        id: &str,
        _name: &str,
        _linux: bool,
        _card: Option<&str>,
    ) -> Result<String, String> {
        Ok(format!(r"\\.\pipe\guesthouse-mcp-{id}"))
    }
}

/// A pretend relay, which says in the double's calls when it closes.
struct Relay {
    net: Arc<Mutex<network::NetState>>,
    port: u16,
}

impl Drop for Relay {
    fn drop(&mut self) {
        let mut state = self.net.lock().unwrap();
        state.calls.push(format!("close_view {}", self.port));
        state.views.retain(|port| *port != self.port);
    }
}

/// Disks as small files that name their parent, which is enough for the service's part. The disk
/// work itself is tested in host-windows' snapshots.
#[derive(Default)]
struct FileDisks {
    /// Telling a disk where its parent is fails, as it can with a disk that can't be opened.
    fail_set_parent: AtomicBool,
    /// The copies that nobody else may read, by name.
    secrets: Mutex<Vec<String>>,
}

impl Disks for FileDisks {
    fn differencing(&self, child: &Path, parent: &Path) -> Result<(), String> {
        assert!(parent.is_file(), "made on a disk that's there");
        fs::write(child, format!("on {}", parent.display())).map_err(|error| error.to_string())
    }

    fn merge_into_parent(&self, _: &Path) -> Result<(), String> {
        Ok(())
    }

    fn knows(&self, child: &Path, parent: &Path) -> Result<bool, String> {
        Ok(self.parent_of(child)? == parent)
    }

    fn names(&self, child: &Path, parent: &Path) -> Result<bool, String> {
        self.knows(child, parent)
    }

    fn know_again(&self, _: &Path, _: &Path) -> Result<(), String> {
        unreachable!()
    }

    fn names_no_parent(&self, disk: &Path) -> Result<(), String> {
        let text = fs::read_to_string(disk).map_err(|error| error.to_string())?;
        if text.starts_with("on ") { Err(format!("{} names a parent", disk.display())) } else { Ok(()) }
    }

    fn knows_its_parent(&self, _: &Path) -> Result<bool, String> {
        Ok(true)
    }

    fn is_unreadable(&self, _: &Path) -> bool {
        false
    }

    fn is_damaged(&self, _: &Path) -> bool {
        false
    }

    fn set_parent(&self, child: &Path, parent: &Path) -> Result<(), String> {
        if self.fail_set_parent.load(Ordering::SeqCst) {
            return Err(format!("{} can't be opened to be told its parent.", child.display()));
        }
        fs::write(child, format!("on {}", parent.display())).map_err(|error| error.to_string())
    }

    fn parent_of(&self, child: &Path) -> Result<PathBuf, String> {
        let text = fs::read_to_string(child).map_err(|error| error.to_string())?;
        text.strip_prefix("on ").map(PathBuf::from).ok_or_else(|| "it has no parent".into())
    }

    fn copy_secret(&self, from: &Path, to: &Path) -> Result<(), String> {
        self.secrets.lock().unwrap().push(to.file_name().unwrap().to_string_lossy().into_owned());
        fs::copy(from, to).map(drop).map_err(|error| error.to_string())
    }
}

/// A window that keeps every answer, may read every file unless told otherwise, and may close.
struct Window {
    answers: Sender<Answer>,
    readable: bool,
    gone: bool,
}

impl Connection for Window {
    fn send(&mut self, answer: &Answer) -> io::Result<()> {
        self.answers.send(answer.clone()).map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))
    }

    fn gone(&mut self) -> bool {
        self.gone
    }

    fn may_read(&mut self, path: &Path) -> Result<(PathBuf, Held), String> {
        let refused = || format!("You may not read {}.", path.display());
        self.readable.then(|| (path.to_owned(), Box::new(()) as Held)).ok_or_else(refused)
    }

    fn may_share(&mut self, path: &Path, _: bool) -> Result<Held, String> {
        self.may_read(path).map(|(_, held)| held)
    }

    /// A folder is kept in unless the user may not read it, or it's named `link`, as a link is.
    fn may_place(&mut self, path: &Path) -> Result<Held, String> {
        if path.file_name().is_some_and(|name| name == "link") {
            return Err(format!("{} is a link to another folder.", path.display()));
        }
        self.may_read(path).map(|(_, held)| held)
    }

    fn asker(&self) -> Asker {
        Asker { user: USER.into(), administrator: false }
    }
}

struct Setup {
    service: Arc<Service<Pretend>>,
    root: PathBuf,
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn setup(test: &str, work: Pretend) -> Setup {
    let root = std::env::temp_dir().join(format!("gh-requests-{test}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("machines")).unwrap();
    fs::write(root.join("image.iso"), b"iso").unwrap();
    Setup { service: Service::new(Store::new(root.join("machines")), work), root }
}

fn ask(service: &Arc<Service<Pretend>>, request: Request) -> Vec<Answer> {
    let (answers, received) = channel();
    service.answer(request, &mut Window { answers, readable: true, gone: false });
    received.try_iter().collect()
}

fn new_machine(setup: &Setup, name: &str) -> NewMachine {
    NewMachine {
        name: name.into(),
        image: setup.root.join("image.iso"),
        memory_mb: 8192,
        processors: 1,
        size_gb: 128,
        card: Card::Default,
        edition: String::new(),
        user: String::new(),
        folder: None,
        tpm: true,
        network: true,
        shares: Vec::new(),
        desktop: None,
        drive: None,
        distro: None,
    }
}

fn status(service: &Arc<Service<Pretend>>) -> Vec<Machine> {
    match ask(service, Request::Status).pop() {
        Some(Answer::Status { machines, .. }) => machines,
        other => panic!("{other:?}"),
    }
}

fn wait_for(service: &Arc<Service<Pretend>>, name: &str, state: State) {
    let started = std::time::Instant::now();
    // Far more than it takes even on a busy PC.
    while started.elapsed() < Duration::from_secs(120) {
        if service
            .machines()
            .lock()
            .get(name)
            .is_some_and(|entry| entry.state == state && (state != State::Off || entry.idle()))
        {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("{name} never became {state:?}: {:?}", network::log(service, name));
}

#[test]
fn an_image_the_user_may_not_read_is_refused() {
    let setup = setup("unreadable", Pretend::default());
    let (answers, received) = channel();
    let machine = new_machine(&setup, "win");
    setup.service.answer(Request::Create { machine }, &mut Window { answers, readable: false, gone: false });
    assert!(matches!(received.try_iter().collect::<Vec<_>>().as_slice(), [Answer::Refused { .. }]));
    assert!(!setup.service.machines().store.folder("win").exists());
}

#[test]
fn a_machine_starts_stops_and_only_then_is_deleted() {
    let setup = setup("lifecycle", Pretend::default());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    assert_eq!(ask(service, Request::Start { name: "win".into() }), [Answer::Ok]);
    wait_for(service, "win", State::Running);
    assert!(matches!(
        ask(service, Request::Start { name: "win".into() }).as_slice(),
        [Answer::Refused { .. }]
    ));
    assert!(matches!(
        ask(service, Request::Delete { name: "win".into() }).as_slice(),
        [Answer::Refused { .. }]
    ));
    assert_eq!(service.work.booted.lock().unwrap()[0].name, "guesthouse-win");
    assert_eq!(service.work.booted.lock().unwrap()[0].console_access, ["S-1-5-21-1-2-3-1001"]);

    assert_eq!(ask(service, Request::Stop { name: "win".into() }), [Answer::Ok]);
    wait_for(service, "win", State::Off);
    assert_eq!(status(service)[0].address.as_deref(), Some("172.29.1.2"));
    assert!(matches!(
        ask(service, Request::Stop { name: "win".into() }).as_slice(),
        [Answer::Refused { .. }]
    ));
    assert_eq!(
        ask(service, Request::Account { name: "win".into() }),
        [Answer::Account { user: "guesthouse".into(), password: "secret".into() }]
    );
    assert_eq!(ask(service, Request::Delete { name: "win".into() }), [Answer::Ok]);
    assert!(status(service).is_empty());
    assert!(!service.machines().store.folder("win").exists());
}

/// The console's pipe is named afresh by each boot, and listed only while the machine runs.
#[test]
fn a_machines_console_is_listed_by_the_name_its_boot_gave_and_only_while_it_runs() {
    let setup = setup("console", Pretend::default());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    assert_eq!(status(service)[0].console_pipe, None);
    for boot in 1..=2 {
        assert_eq!(ask(service, Request::Start { name: "win".into() }), [Answer::Ok]);
        wait_for(service, "win", State::Running);
        let pipe = format!(r"\\.\pipe\guesthouse-win-{boot}-console");
        assert_eq!(status(service)[0].console_pipe.as_deref(), Some(pipe.as_str()));
        assert_eq!(ask(service, Request::Stop { name: "win".into() }), [Answer::Ok]);
        wait_for(service, "win", State::Off);
        assert_eq!(status(service)[0].console_pipe, None);
    }
}

#[test]
fn a_watcher_gets_what_happened_and_what_happens_until_it_goes() {
    let setup = setup("watch", Pretend::default());
    let service = Arc::clone(&setup.service);
    ask(&service, Request::Create { machine: new_machine(&setup, "win") });
    let (answers, received) = channel();
    let watching = Arc::clone(&service);
    let watcher = thread::spawn(move || {
        watching.answer(
            Request::Watch { name: "win".into() },
            &mut Window { answers, readable: true, gone: false },
        );
    });
    assert_eq!(received.recv().unwrap(), Answer::Event { event: Event::State(State::Installing) });
    ask(&service, Request::Start { name: "win".into() });
    let running = Answer::Event { event: Event::State(State::Running) };
    while received.recv_timeout(Duration::from_secs(2)).unwrap() != running {}
    // The window closes its end: the watch ends with the next event.
    drop(received);
    ask(&service, Request::Stop { name: "win".into() });
    watcher.join().unwrap();
}

#[test]
fn a_linux_guest_is_given_a_copy_of_its_installer() {
    let root = std::env::temp_dir().join(format!("gh-requests-iso-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let iso = root.join("ubuntu.iso");
    fs::write(&iso, b"ubuntu").unwrap();
    let setup = setup("installer", Pretend { linux_installer: Some(iso.clone()), ..Pretend::default() });
    ask(&setup.service, Request::Create { machine: new_machine(&setup, "ubuntu") });
    let store = &setup.service.machines().store;
    let record = Record::load(&store.disk("ubuntu")).unwrap();
    assert_eq!(record.installer.as_deref(), Some(store.installer("ubuntu").as_path()));
    assert_eq!(fs::read(store.installer("ubuntu")).unwrap(), b"ubuntu");
    assert_eq!(status(&setup.service)[0].system, System::Linux);

    // Once it has installed, the copy goes at the next start.
    Record { installed: true, ..record }.save(&store.disk("ubuntu")).unwrap();
    ask(&setup.service, Request::Start { name: "ubuntu".into() });
    assert!(!store.installer("ubuntu").exists());
    ask(&setup.service, Request::Stop { name: "ubuntu".into() });
    wait_for(&setup.service, "ubuntu", State::Off);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn machines_left_running_are_ended_when_the_service_starts_and_stops() {
    let setup = setup("leftover", Pretend::default());
    ask(&setup.service, Request::Create { machine: new_machine(&setup, "win") });
    let again = Service::new(setup.service.machines().store.clone(), Pretend::default());
    assert_eq!(*again.work.ended.lock().unwrap(), ["guesthouse-win"]);

    ask(&again, Request::Start { name: "win".into() });
    wait_for(&again, "win", State::Running);
    again.stop_all(Duration::from_secs(2));
    assert!(again.machines().lock()["win"].idle(), "asked to shut down, it did");
}

#[test]
fn a_machine_is_ended_only_while_it_runs_and_has_a_screen_only_once_its_guest_says() {
    let setup = setup("end", Pretend::default());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    assert!(matches!(ask(service, Request::End { name: "win".into() }).as_slice(), [Answer::Refused { .. }]));
    assert!(matches!(
        ask(service, Request::Screen { name: "win".into() }).as_slice(),
        [Answer::Refused { .. }]
    ));
    ask(service, Request::Start { name: "win".into() });
    wait_for(service, "win", State::Running);
    assert_eq!(ask(service, Request::End { name: "win".into() }), [Answer::Ok]);
    assert_eq!(*service.work.ended.lock().unwrap(), ["guesthouse-win"]);
    ask(service, Request::Stop { name: "win".into() });
    wait_for(service, "win", State::Off);
}

fn change(service: &Arc<Service<Pretend>>, settings: MachineSettings) -> Vec<Answer> {
    ask(service, Request::Change { name: "WIN".into(), settings })
}

#[test]
fn settings_change_while_off_are_kept_and_reach_the_next_boot() {
    let setup = setup("change", Pretend::default());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    let machine = &status(service)[0];
    assert_eq!((machine.chosen_card.clone(), machine.nvapi_wrapper), (Card::Default, true));
    let wanted = MachineSettings {
        memory_mb: 16384,
        processors: 1,
        card: Card::Named("Radeon Graphics".into()),
        nvapi_wrapper: false,
        tpm: true,
        network: true,
        shares: Vec::new(),
        network_mode: NetworkMode::Shared,
        forwards: Vec::new(),
        nested_virtualization: false,
        vmm_backend: VmmBackend::HyperV,
    };
    assert_eq!(change(service, wanted.clone()), [Answer::Ok]);
    let machine = &status(service)[0];
    assert_eq!((machine.memory_mb, machine.card.as_deref()), (16384, Some("Radeon Graphics")));
    assert_eq!((machine.chosen_card.clone(), machine.nvapi_wrapper), (wanted.card.clone(), false));
    let kept = service.machines().store.load();
    assert_eq!((kept[0].1.memory_mb, kept[0].1.nvapi_wrapper), (16384, false));

    assert_eq!(ask(service, Request::Start { name: "win".into() }), [Answer::Ok]);
    wait_for(service, "win", State::Running);
    let booted = service.work.booted.lock().unwrap()[0].clone();
    assert_eq!((booted.memory_mb, booted.nvapi_wrapper), (16384, false));
    assert_eq!(booted.gpu, GpuChoice::Matching("Radeon Graphics".into()));
    let refused = change(service, MachineSettings { nvapi_wrapper: true, ..wanted.clone() });
    assert!(matches!(refused.as_slice(), [Answer::Refused { reason }] if reason.contains("while it's off")));
    ask(service, Request::Stop { name: "win".into() });
    wait_for(service, "win", State::Off);
}

fn hardware(memory_mb: u64, card: Card) -> MachineSettings {
    MachineSettings {
        memory_mb,
        processors: 1,
        card,
        nvapi_wrapper: true,
        tpm: true,
        network: true,
        shares: Vec::new(),
        network_mode: NetworkMode::Shared,
        forwards: Vec::new(),
        nested_virtualization: false,
        vmm_backend: VmmBackend::HyperV,
    }
}

#[test]
fn a_stopped_machine_is_changed_and_boots_with_it_next() {
    let setup = setup("change-boots", Pretend::default());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    let change = |hardware| ask(service, Request::Change { name: "WIN".into(), settings: hardware });

    let card = Card::Named("Radeon Graphics".into());
    assert_eq!(change(hardware(16384, card.clone())), [Answer::Ok]);
    let machine = &status(service)[0];
    assert_eq!(
        (machine.memory_mb, machine.card.as_deref(), &machine.chosen_card),
        (16384, Some("Radeon Graphics"), &card)
    );
    let kept = &service.machines().store.load()[0].1;
    assert_eq!((kept.memory_mb, &kept.card), (16384, &card), "it's kept for the service's next start");

    ask(service, Request::Start { name: "win".into() });
    wait_for(service, "win", State::Running);
    let booted = service.work.booted.lock().unwrap()[0].clone();
    assert_eq!((booted.memory_mb, booted.gpu), (16384, GpuChoice::Matching("Radeon Graphics".into())));

    // Not while it runs, and its address, which the guest said, outlasts a change.
    assert!(matches!(change(hardware(8192, Card::None)).as_slice(), [Answer::Refused { .. }]));
    ask(service, Request::Stop { name: "win".into() });
    wait_for(service, "win", State::Off);
    assert_eq!(change(hardware(8192, Card::None)), [Answer::Ok]);
    let machine = &status(service)[0];
    assert_eq!((machine.card.as_deref(), machine.address.as_deref()), (None, Some("172.29.1.2")));
}

#[test]
fn a_change_is_kept_to_the_services_rules() {
    let setup = setup("change-rules", Pretend::default());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    let fine = hardware(8192, Card::None);
    for (wrong, words) in [
        (MachineSettings { memory_mb: 1024, ..fine.clone() }, "MB of memory"),
        (MachineSettings { processors: 0, ..fine.clone() }, "processors"),
        (MachineSettings { card: Card::Named("Voodoo".into()), ..fine.clone() }, "no card called Voodoo"),
    ] {
        let said = change(service, wrong);
        assert!(
            matches!(said.as_slice(), [Answer::Refused { reason }] if reason.contains(words)),
            "{said:?}"
        );
    }
    let nobody = ask(service, Request::Change { name: "nope".into(), settings: fine.clone() });
    assert!(matches!(nobody.as_slice(), [Answer::Refused { .. }]));
    assert_eq!(change(service, fine), [Answer::Ok]);
    assert_eq!(status(service)[0].card, None);
}

#[test]
fn a_change_is_kept_to_the_services_rules_for_share_and_size_too() {
    let setup = setup("change-rules-more", Pretend::default());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    let refused = |hardware| {
        matches!(
            ask(service, Request::Change { name: "win".into(), settings: hardware }).as_slice(),
            [Answer::Refused { .. }]
        )
    };
    assert!(refused(hardware(1, Card::Default)));
    assert!(refused(hardware(u64::MAX, Card::Default)));
    assert!(refused(MachineSettings { processors: 0, ..hardware(8192, Card::Default) }));
    assert!(refused(hardware(8192, Card::Named("A card this PC hasn't".into()))));
    assert!(matches!(
        ask(service, Request::Change { name: "ubuntu".into(), settings: hardware(8192, Card::Default) })
            .as_slice(),
        [Answer::Refused { .. }]
    ));
    assert_eq!(status(service)[0].memory_mb, 8192, "nothing refused was kept");
}

#[test]
fn an_ubuntu_guest_keeps_its_card_but_not_its_size() {
    let root = std::env::temp_dir().join(format!("gh-requests-change-iso-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let iso = root.join("ubuntu.iso");
    fs::write(&iso, b"ubuntu").unwrap();
    let setup = setup("change-linux", Pretend { linux_installer: Some(iso), ..Pretend::default() });
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "ubuntu") });
    let change = |hardware| ask(service, Request::Change { name: "ubuntu".into(), settings: hardware });

    assert!(matches!(change(hardware(8192, Card::None)).as_slice(), [Answer::Refused { .. }]));
    assert!(matches!(
        change(hardware(8192, Card::Named("Radeon Graphics".into()))).as_slice(),
        [Answer::Refused { .. }]
    ));
    // The default card by its name is the same card.
    let same = Card::Named("NVIDIA GeForce RTX 5090".into());
    assert_eq!(change(hardware(16384, same.clone())), [Answer::Ok]);
    assert_eq!(status(service)[0].chosen_card, same);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_card_thats_gone_from_the_pc_doesnt_stop_a_change_of_size() {
    let setup = setup("change-gone", Pretend::default());
    let service = &setup.service;
    let gone = Card::Named("A card taken out".into());
    ask(
        service,
        Request::Create { machine: NewMachine { card: gone.clone(), ..new_machine(&setup, "win") } },
    );
    assert_eq!(
        ask(service, Request::Change { name: "win".into(), settings: hardware(16384, gone) }),
        [Answer::Ok]
    );
}

#[test]
fn a_new_machine_is_made_with_its_user_and_edition_and_boots_with_its_switches() {
    let setup = setup("switches", Pretend::default());
    let service = &setup.service;
    let folder = setup.root.join("shared");
    fs::create_dir_all(&folder).unwrap();
    let share = Share { folder: folder.clone(), read_only: true };
    let machine = NewMachine {
        user: "pat".into(),
        edition: " Windows 11 Home ".into(),
        tpm: false,
        network: false,
        shares: vec![share.clone()],
        ..new_machine(&setup, "win")
    };
    assert_eq!(ask(service, Request::Create { machine }).last(), Some(&Answer::Done { reason: None }));
    let prepared = service.work.prepared.lock().unwrap()[0].clone();
    assert_eq!((prepared.user.as_str(), prepared.edition.as_str()), ("pat", "Windows 11 Home"));
    let shown = &status(service)[0];
    assert_eq!(
        (shown.tpm, shown.network, &shown.shares, shown.size_gb),
        (false, false, &vec![share], Some(128))
    );

    ask(service, Request::Start { name: "win".into() });
    wait_for(service, "win", State::Running);
    let booted = service.work.booted.lock().unwrap()[0].clone();
    assert_eq!((booted.tpm, booted.network), (false, false));
    assert_eq!(booted.shares, [host_settings::Share { folder, read_only: true, slot: 0 }]);
    ask(service, Request::Stop { name: "win".into() });
    wait_for(service, "win", State::Off);
}

#[test]
fn with_no_user_named_the_guest_has_the_default_one() {
    let setup = setup("default-user", Pretend::default());
    ask(&setup.service, Request::Create { machine: new_machine(&setup, "win") });
    let prepared = setup.service.work.prepared.lock().unwrap()[0].clone();
    assert_eq!((prepared.user.as_str(), prepared.edition.as_str()), (DEFAULT_USER, ""));
}

#[test]
fn a_user_either_system_takes_is_passed_on_and_one_neither_takes_is_refused_with_its_reason() {
    let setup = setup("user-rules", Pretend::default());
    // Windows takes this one and Ubuntu doesn't: the image says which it is, once prepare opens it.
    ask(
        &setup.service,
        Request::Create { machine: NewMachine { user: "Ann B.Lee".into(), ..new_machine(&setup, "win") } },
    );
    let prepared = setup.service.work.prepared.lock().unwrap()[0].clone();
    assert_eq!(prepared.user, "Ann B.Lee");
    let answer = ask(
        &setup.service,
        Request::Create { machine: NewMachine { user: "a@b".into(), ..new_machine(&setup, "x") } },
    );
    let reason =
        "A Windows user name can hold letters, digits, dots, dashes, underscores and spaces between words.";
    assert_eq!(answer, [Answer::Refused { reason: reason.into() }]);
}

#[test]
fn a_user_edition_or_share_the_rules_refuse_makes_no_machine() {
    let setup = setup("create-refused", Pretend::default());
    let refused = |machine: NewMachine| {
        matches!(ask(&setup.service, Request::Create { machine }).as_slice(), [Answer::Refused { .. }])
    };
    assert!(refused(NewMachine { user: "Administrator".into(), ..new_machine(&setup, "x") }));
    assert!(refused(NewMachine { edition: r"..\x".into(), ..new_machine(&setup, "x") }));
    let missing = Share { folder: setup.root.join("missing"), read_only: false };
    assert!(refused(NewMachine { shares: vec![missing], ..new_machine(&setup, "x") }));
    let remote = Share { folder: PathBuf::from(r"\\server\share"), read_only: false };
    assert!(refused(NewMachine { shares: vec![remote], ..new_machine(&setup, "x") }));
    assert!(status(&setup.service).is_empty());
}

#[test]
fn turning_the_network_off_forgets_the_guests_address() {
    let setup = setup("network-off", Pretend::default());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    ask(service, Request::Start { name: "win".into() });
    wait_for(service, "win", State::Running);
    ask(service, Request::Stop { name: "win".into() });
    wait_for(service, "win", State::Off);
    assert!(status(service)[0].address.is_some());
    let off = MachineSettings { network: false, ..hardware(8192, Card::Default) };
    assert_eq!(ask(service, Request::Change { name: "win".into(), settings: off }), [Answer::Ok]);
    assert_eq!(status(service)[0].address, None);
}

mod create;
mod deleted_meanwhile;
mod drive;
mod drive_setup;
mod fetch;
mod hyper_v;
mod image;
mod mcp;
mod native_vmm;
#[cfg(windows)]
mod native_vmm_live;
#[cfg(windows)]
mod native_vmm_live_disks;
mod nested;
mod network;
#[cfg(windows)]
mod new_machine_live;
mod owners;
mod pairing;
mod pausing;
#[cfg(windows)]
mod pausing_live;
mod places;
mod ports;
use ports::linux_setup;
mod remote_view;
mod remote_view_ports;
mod reports;
use reports::Report;
mod shares;
mod snapshot_labels;
mod snapshots;
mod viewer;
use snapshots::{set_up, wait_idle};
mod start_refusals;
mod stop_all;
#[cfg(windows)]
mod stop_all_live;
use network::FakeNet;
