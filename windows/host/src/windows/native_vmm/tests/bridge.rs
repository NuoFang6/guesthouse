//! A bridged machine, with a stand-in for Hyper-V's switch: making a real one takes an administrator, and cuts
//! this PC's own connection for a moment.

use super::super::bridge::{HyperVs, Plugged, Switch};
use super::super::keeper::Beside;
use super::*;

use kosm_bus_host::net::{FramePush, NetHelperFrameBridge, NetHelperHandles};
use std::os::windows::io::{AsHandle, BorrowedHandle, FromRawHandle, IntoRawHandle};
use windows_sys::Win32::System::Diagnostics::Debug::{DebugActiveProcess, DebugActiveProcessStop};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};

#[path = "../../../../../../mac/kosm-bus-host/src/net/switch_port/stand_in.rs"]
mod stand_in;

const MAC: [u8; 6] = [0x00, 0x15, 0x5d, 1, 2, 3];
const ADAPTER: &str = "Ethernet";

/// Has one network, and says what it was asked for.
#[derive(Debug, Default)]
struct OneNetwork {
    asked: Mutex<Vec<(String, u128, [u8; 6])>>,
    network: Mutex<Option<stand_in::StandIn>>,
}

struct Plug(OwnedHandle);

impl Plugged for Plug {
    fn card(&self) -> BorrowedHandle<'_> {
        self.0.as_handle()
    }
}

impl Switch for OneNetwork {
    fn plug(
        &self,
        adapter: &str,
        machine: MachineId,
        mac: [u8; 6],
        _: &dyn Sink,
    ) -> Result<Box<dyn Plugged>, String> {
        self.asked.lock().unwrap().push((adapter.to_owned(), machine.0, mac));
        let (port, network) = stand_in::stand_in();
        *self.network.lock().unwrap() = Some(network);
        Ok(Box::new(Plug(port)))
    }
}

/// Nobody can plug into it.
#[derive(Debug)]
struct NoNetwork;

impl Switch for NoNetwork {
    fn plug(
        &self,
        adapter: &str,
        _: MachineId,
        _: [u8; 6],
        _: &dyn Sink,
    ) -> Result<Box<dyn Plugged>, String> {
        Err(format!("Bridging onto {adapter} failed."))
    }
}

fn bridged(folder: &Folder) -> BootSettings {
    let disk = folder.path("linux.vhdx");
    fs::write(&disk, b"vhdxfile").unwrap();
    let mac = Some("00-15-5D-01-02-03".into());
    let linux = Record { guest: Guest::Linux, installed: true, mac, ..Record::default() };
    linux.save(&disk).unwrap();
    BootSettings {
        vmm_backend: VmmBackend::Native,
        gpu: GpuChoice::None,
        network: true,
        bridge: Some(ADAPTER.into()),
        ssh_port: Some(1),
        forwards: vec![Forward { host_port: 2, guest_port: 80 }],
        ..BootSettings::new("guesthouse-test", disk)
    }
}

fn parts(folder: &Folder, switch: Option<Arc<dyn Switch>>) -> Parts {
    let start =
        Start::Kernel { kernel: folder.path("kernel"), initrd: folder.path("initrd"), append: "".into() };
    let vmm = PathBuf::from(std::env::var_os("ComSpec").unwrap());
    Parts {
        vmm,
        sound_helper: None,
        camera_helper: None,
        tpm: folder.path("none"),
        folders: folder.path("none"),
        start: Some(start),
        switch,
    }
}

/// Gives its card the address 192.0.2.2, and does nothing for ever.
fn has_an_address() -> Vec<u8> {
    let [write, ioctl, pause, socket] = [1, 16, 34, 41];
    const SET_ADDRESS: u64 = 0x8916;
    const SET_FLAGS: u64 = 0x8914;
    // 0 to 2 are the console.
    const SOCKET: u64 = 3;
    // The card's name in 16 bytes, and what is set in 24. Up and running are 1 and 0x40.
    let request = |what: &[u8]| {
        let mut request = b"eth0".to_vec();
        request.resize(16, 0);
        request.extend(what);
        request.resize(40, 0);
        request
    };
    let data = [request(&[2, 0, 0, 0, 192, 0, 2, 2]), request(&[0x41, 0]), guest::WAITING.into()].concat();
    let code = guest::calls(&[
        (socket, &[2, 2, 0]),
        (ioctl, &[SOCKET, SET_ADDRESS, guest::DATA_AT]),
        (ioctl, &[SOCKET, SET_FLAGS, guest::DATA_AT + 40]),
        (write, &[1, guest::DATA_AT + 80, guest::WAITING.len() as u64]),
        (pause, &[]),
    ]);
    guest::program(&code, &data)
}

/// Linux' own driver and network, asked from the other end which card has its address.
#[test]
fn a_real_guest_answers_at_its_own_address() {
    let folder = Folder::new("on-a-switch");
    let settings = BootSettings { network: true, ..real_settings(&folder) };
    let Some(mut ready) = real_with(&folder, has_an_address(), settings, None, None) else { return };
    let switch = Arc::new(OneNetwork::default());
    ready.switch = Some(Arc::<OneNetwork>::clone(&switch));
    let network = ready.network.as_mut().unwrap();
    network.bridge = Some(ADAPTER.into());
    let mac = network.mac;
    let asker = [2, 0, 0, 0, 0, 9];
    let question = [
        &[0xff; 6][..],
        &asker,
        &[8, 6, 0, 1, 8, 0, 6, 4, 0, 1],
        &asker,
        &[192, 0, 2, 1],
        &[0; 6],
        &[192, 0, 2, 2],
        &[0; 18],
    ]
    .concat();
    let watched = Watched::default();
    thread::scope(|scope| {
        let ran = scope.spawn(|| watched.run(&ready));
        let ends = Ends(&watched, &ready.name);
        watched.wait_for(&Event::Guest(guest::WAITING.trim_end().into()));
        let network = switch.network.lock().unwrap().take().unwrap();
        let is_the_answer = |frame: &[u8]| frame[..6] == asker && frame[12..14] == [8, 6];
        let mut answer = None;
        until("the guest never answered", || {
            network.send(&[&question]);
            while let Some(frame) = network.next_within(Duration::from_millis(200)) {
                assert_eq!(frame[6..12], mac, "as another card");
                if is_the_answer(&frame) {
                    answer.get_or_insert(frame);
                }
            }
            answer.is_some()
        });
        let answer = answer.unwrap();
        assert_eq!(
            (&answer[20..22], &answer[22..28], &answer[28..32]),
            (&[0, 2][..], &mac[..], &[192, 0, 2, 2][..])
        );
        drop(ends);
        assert_eq!(ran.join().unwrap(), Ok(()));
    });
}

fn on_the_adapter() -> GuestNetwork {
    GuestNetwork {
        mac: MAC,
        bridge: Some(ADAPTER.into()),
        forwards: Vec::new(),
        for_others: Vec::new(),
        listens_at: Ipv4Addr::LOCALHOST,
    }
}

/// Windows doesn't let a process go before its debugger has heard of its end. So a debugger that doesn't listen
/// stands in for a switch's driver that isn't through with what it was asked for.
#[test]
fn a_machine_stops_though_the_program_with_its_card_does_not_go() {
    let Some(vmm) = built(VMM) else {
        skipped("guesthouse-vmm isn't built");
        return;
    };
    let kept = Arc::<Kept>::default();
    let sink: Arc<dyn Sink> = Arc::<Kept>::clone(&kept);
    let switch = OneNetwork::default();
    let id = new_id().unwrap().0;
    let started = Beside::start(&vmm, Some(&on_the_adapter()), Some(&switch), None, id, &sink).unwrap();
    let network = switch.network.lock().unwrap().take().unwrap();
    let process = started.network.as_ref().unwrap().id();
    // SAFETY: no memory is passed. This thread is its debugger until it says otherwise.
    assert_ne!(unsafe { DebugActiveProcess(process) }, 0, "{}", std::io::Error::last_os_error());

    let since = Instant::now();
    drop(started);
    let took = since.elapsed();
    assert!((10..20).contains(&took.as_secs()), "{took:?}");
    let events = std::mem::take(&mut *kept.0.lock().unwrap());
    let [Event::Problem(said)] = &events[..] else { panic!("{events:?}") };
    assert!(said.contains(&format!("process {process}")) && said.contains("still there"), "{said}");
    assert_eq!(Arc::strong_count(&kept), 2, "somebody still has the log");
    let is_there = || {
        // SAFETY: no memory is passed.
        let found = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, process) };
        if !found.is_null() {
            // SAFETY: the handle is new, and nothing else has it.
            drop(unsafe { OwnedHandle::from_raw_handle(found) });
        }
        !found.is_null()
    };
    assert!(is_there(), "the program had gone, so nothing was tried");

    // It was ended, so it goes as soon as it can. Windows forgets it then, unless somebody still has a handle of it.
    // SAFETY: no memory is passed.
    assert_ne!(unsafe { DebugActiveProcessStop(process) }, 0, "{}", std::io::Error::last_os_error());
    until("somebody still has a handle of the program", || !is_there());
    assert_eq!(network.waiting(), None, "somebody still has the card");
}

/// The next frame of the trial's own kind, past all else that a real network has.
fn next_of_the_trial(guest: &NetHelperFrameBridge) -> Vec<u8> {
    let mut frame = Vec::new();
    until("the frame never came through the switch", || {
        guest.recv_frame(&mut frame) && frame[12..14] == TRIAL
    });
    frame
}

/// A kind of frame that is set aside for trials, which nothing on a network answers.
const TRIAL: [u8; 2] = [0x88, 0xb5];

/// Two machines' cards on Hyper-V's own switch, each with its program in its jail. It has to run as an
/// administrator, where Hyper-V is on, with the adapter's name in `GUESTHOUSE_TEST_BRIDGE`. It makes the switch if
/// there is none for that adapter, which cuts the PC's connection for a moment, and leaves it there.
#[test]
#[ignore = "makes a switch on a real adapter, as an administrator"]
fn two_cards_on_a_real_switch_hear_each_other() {
    let adapter = std::env::var("GUESTHOUSE_TEST_BRIDGE").expect("GUESTHOUSE_TEST_BRIDGE names no adapter");
    let vmm = built(VMM).expect("guesthouse-vmm isn't built");
    let sink: Arc<dyn Sink> = Arc::<Kept>::default();
    let macs = [[0x00, 0x15, 0x5d, 0xfe, 0, 1], [0x00, 0x15, 0x5d, 0xfe, 0, 2]];
    let plug = |id: u128, mac| {
        let network = GuestNetwork {
            mac,
            bridge: Some(adapter.clone()),
            forwards: Vec::new(),
            for_others: Vec::new(),
            listens_at: Ipv4Addr::LOCALHOST,
        };
        let mut beside = Beside::start(&vmm, Some(&network), Some(&HyperVs), None, id, &sink).unwrap();
        let at = beside.words.iter().position(|word| word == "--net-helper-handles").unwrap();
        std::mem::take(&mut beside.handles).into_iter().for_each(|handle| _ = handle.into_raw_handle());
        // SAFETY: nothing else has the handles any more.
        let handles = unsafe { NetHelperHandles::from_option(&beside.words[at + 1]) }.unwrap();
        (NetHelperFrameBridge::adopt(handles, mac, 1500).unwrap(), beside)
    };
    let ids = [(); 2].map(|()| new_id().unwrap().0);
    let (other, _others) = plug(ids[1], macs[1]);
    // A machine that starts again plugs its card in as soon as the last one has gone.
    drop(plug(ids[0], macs[0]));
    let (one, _ones) = plug(ids[0], macs[0]);
    let frame = |to: [u8; 6], from: [u8; 6], len| [&to[..], &from, &TRIAL, &vec![7; len]].concat();
    let to_all = frame([0xff; 6], macs[0], 64);
    assert_eq!(one.push_frame(&to_all), FramePush::Sent);
    assert_eq!(next_of_the_trial(&other), to_all);
    let to_one = frame(macs[0], macs[1], 1500);
    assert_eq!(other.push_frame(&to_one), FramePush::Sent);
    assert_eq!(next_of_the_trial(&one), to_one);
}

#[test]
fn a_bridged_machine_is_refused_until_there_is_a_switch_for_it() {
    let folder = Folder::new("no-switch");
    let settings = bridged(&folder);
    let refused =
        ready(&settings, &HeldShares::default(), &Running::with(parts(&folder, None))).err().unwrap();
    assert!(refused.contains("bridged onto a network"), "{refused}");
    assert!(Parts::in_folder(&folder.0).switch.is_none(), "it's on and hasn't been tried");
}

/// It's at its own address there, so no port of this PC leads to it.
#[test]
fn a_bridged_machine_has_no_ports_of_this_pc() {
    let folder = Folder::new("bridged");
    let parts = parts(&folder, Some(Arc::new(OneNetwork::default())));
    let ready = ready(&bridged(&folder), &HeldShares::default(), &Running::with(parts)).unwrap();
    let network = ready.network.unwrap();
    assert_eq!((network.bridge.as_deref(), network.mac), (Some(ADAPTER), MAC));
    assert!(network.forwards.is_empty() && network.for_others.is_empty());
    let [Event::Note(way)] = &ready.told[..] else { panic!("{:?}", ready.told) };
    assert!(way.contains("its own address"), "{way}");
}

#[test]
fn a_bridged_guest_is_on_the_network_that_its_card_is_plugged_into() {
    let network = on_the_adapter();
    let id = new_id().unwrap();
    let sink: Arc<dyn Sink> = Arc::<Kept>::default();
    let beside = |program: &Path, switch: Option<&dyn Switch>| {
        Beside::start(program, Some(&network), switch, None, id.0, &sink)
    };
    let nothing = Path::new("none.exe");
    assert_eq!(beside(nothing, Some(&NoNetwork)).err().unwrap(), "Bridging onto Ethernet failed.");
    assert!(beside(nothing, None).err().unwrap().contains("no switch"));

    let Some(vmm) = built(VMM) else {
        skipped("guesthouse-vmm isn't built");
        return;
    };
    let switch = OneNetwork::default();
    let mut started = beside(&vmm, Some(&switch)).unwrap();
    assert_eq!(*switch.asked.lock().unwrap(), [(ADAPTER.to_owned(), id.0, MAC)]);

    let at = started.words.iter().position(|word| word == "--net-helper-handles").unwrap();
    // The VMM inherits them all, and here they are this process's.
    std::mem::take(&mut started.handles).into_iter().for_each(|handle| _ = handle.into_raw_handle());
    // SAFETY: nothing else has the handles any more.
    let handles = unsafe { NetHelperHandles::from_option(&started.words[at + 1]) }.unwrap();
    let guest = NetHelperFrameBridge::adopt(handles, MAC, 1500).unwrap();
    let mine = [&[0xff; 6][..], &MAC, &[8, 0], &[5; 64]].concat();
    assert_eq!(guest.push_frame(&mine), FramePush::Sent);
    let network = switch.network.lock().unwrap().take().unwrap();
    assert_eq!(network.next(|_| true), mine);
    let for_it = [&MAC[..], &[2, 0, 0, 0, 0, 9], &[8, 0], &[6; 64]].concat();
    network.send(&[&for_it]);
    let mut frame = Vec::new();
    until("the frame never came", || guest.has_rx_frames());
    assert!(guest.recv_frame(&mut frame) && frame == for_it);

    // Nobody has the card once this is gone, so the machine's next start can plug one in under the same name.
    drop(started);
    assert_eq!(network.waiting(), None);
}
