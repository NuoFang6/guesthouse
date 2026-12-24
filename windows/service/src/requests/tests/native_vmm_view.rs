//! Other devices view a machine on Guesthouse's own VMM, through the service's own code: the real VMM and the
//! guest's network in their jails, and a small Linux guest that stands in for Windows with remoteman's host. It
//! answers on remoteman's port, and to what the service asks on the serial port. It has no screen, the relay
//! listens for this PC alone, and the firewall is the tests' own.

use super::native_vmm_live::build::{DATA_AT, calls, initrd, program};
use super::native_vmm_live::needs::{for_every_container, skipped, vmm_and_kernel};
use super::native_vmm_live::own_name;
use super::network::{log, net, problems, start_and_run};
use super::remote_view::{HOST, PHONE, info, share, shown, wait_view};
use super::*;
use guesthouse_hcs::{disk, whp};
use guesthouse_host_windows::native_vmm::Start;
use guesthouse_host_windows::windows::native_vmm::{self, Parts, Running};
use guesthouse_remote_view_core::ctl_wire::{ANSWER, ASK};
use guesthouse_remote_view_core::share::ShareState;
use std::net::{Ipv4Addr, UdpSocket};
use std::sync::LazyLock;
use std::time::Instant;

/// How long each step may take, which is far more than it does even on a busy PC.
const LIMIT: Duration = Duration::from_secs(180);
static NAME: LazyLock<String> = LazyLock::new(|| own_name("view"));
const REMOTEMAN: u16 = 7791;
const SAYS_ITS_ADDRESS: &str = "guesthouse: address: 10.0.2.15";
/// What a datagram begins with that has the guest restart.
const RESTART: u8 = b'R';
/// And one that has it send to that device without a pause, for as long as it runs.
const ENDLESS: u8 = b'E';
const MOST: u64 = 1472;

/// `code` again and again.
fn forever(mut code: Vec<u8>) -> Vec<u8> {
    let back = -(code.len() as i32 + 5);
    code.push(0xe9); // jmp
    code.extend(back.to_le_bytes());
    code
}

/// Gives each datagram back with its first byte one higher, and restarts the guest for one with [`RESTART`].
/// After one with [`ENDLESS`] it does nothing else on the network.
/// Beside that, it answers whatever is asked on the serial port with the same status.
fn stand_in_for_remoteman() -> Vec<u8> {
    let [read, write, ioctl, socket, sendto, recvfrom, bind, fork, reboot] =
        [0, 1, 16, 41, 44, 45, 49, 57, 169];
    let [set_flags, set_address, set_mask] = [0x8914, 0x8916, 0x891c];
    const CONSOLE: u64 = 1;
    const SOCKET: u64 = 3;

    let mut data = Vec::new();
    let mut keep = |bytes: &[u8]| {
        data.resize(data.len().next_multiple_of(8), 0);
        let at = DATA_AT + data.len() as u64;
        data.extend(bytes);
        at
    };
    let address = |port: u16, address: [u8; 4]| {
        let mut raw = [0; 16];
        raw[0] = 2;
        raw[2..4].copy_from_slice(&port.to_be_bytes());
        raw[4..8].copy_from_slice(&address);
        raw
    };
    let card = |rest: [u8; 16]| [&b"eth0\0\0\0\0\0\0\0\0\0\0\0\0"[..], &rest, &[0; 8]].concat();
    let own = keep(&card(address(0, [10, 0, 2, 15])));
    let mask = keep(&card(address(0, [255, 255, 255, 0])));
    let up = keep(&card([0x41, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    let anyone = keep(&address(REMOTEMAN, [0; 4]));
    let (from, length) = (keep(&[0; 16]), keep(&16u64.to_le_bytes()));
    let (datagram, line) = (keep(&[0; MOST as usize]), keep(&[0; 512]));
    let words = format!("{SAYS_ITS_ADDRESS}\nguesthouse: screen: fingerprint {HOST}\n");
    let says = keep(words.as_bytes());
    let status = format!(
        r#"{{"fingerprint":"{HOST}","pairing":false,"clipboard":true,"files":true,"devices":[{{"fingerprint":"{PHONE}","name":"Phone","connected":true}}]}}"#
    );
    let [whole] = &answer_lines(1, 0, status.as_bytes()).unwrap()[..] else { panic!("one line") };
    let behind = format!("{}\n", whole.strip_prefix(&format!("{ANSWER}1")).unwrap());
    let (answer, rest) = (keep(ANSWER.as_bytes()), keep(behind.as_bytes()));

    let mut start = calls(&[(socket, &[2, 2, 0])]);
    // Linux finds the card while the program runs already.
    let sets = calls(&[(ioctl, &[SOCKET, set_address, own])]);
    let back = -(sets.len() as i32 + 8);
    start.extend(sets);
    start.extend([0x85, 0xc0, 0x0f, 0x85]); // test eax, eax; jnz
    start.extend(back.to_le_bytes());
    start.extend(calls(&[
        (ioctl, &[SOCKET, set_mask, mask]),
        (ioctl, &[SOCKET, set_flags, up]),
        (bind, &[SOCKET, anyone, 16]),
        (write, &[CONSOLE, says, words.len() as u64]),
        (fork, &[]),
    ]));

    let r9 = |value: u64| [&[0x49, 0xb9][..], &value.to_le_bytes()].concat();
    let first = (datagram as u32).to_le_bytes();
    let restarts = calls(&[(reboot, &[0xfee1_dead, 672_274_793, 0x0123_4567])]);
    let mut echoes = r9(length);
    echoes.extend(calls(&[(recvfrom, &[SOCKET, datagram, MOST, 0, from])]));
    echoes.extend([0x49, 0x89, 0xc4]); // mov r12, rax
    echoes.extend([0x80, 0x3c, 0x25]); // cmp byte [datagram], RESTART
    echoes.extend(first);
    echoes.extend([RESTART, 0x75, restarts.len() as u8]); // jne
    echoes.extend(restarts);
    let sends = forever(calls(&[(sendto, &[SOCKET, datagram, 1200, 0, from])]));
    let endless = [r9(16), sends].concat();
    echoes.extend([0x80, 0x3c, 0x25]); // cmp byte [datagram], ENDLESS
    echoes.extend(first);
    echoes.extend([ENDLESS, 0x0f, 0x85]); // jne
    echoes.extend((endless.len() as i32).to_le_bytes());
    echoes.extend(endless);
    echoes.extend([0xfe, 0x04, 0x25]); // inc byte [datagram]
    echoes.extend(first);
    echoes.extend(r9(16));
    // The length is only known here, so this call goes without the last of its instructions, and has that before.
    let send = calls(&[(sendto, &[SOCKET, datagram, 0, 0, from])]);
    let (loads, call) = send.split_at(send.len() - 7);
    echoes.extend(loads);
    echoes.extend([0x4c, 0x89, 0xe2]); // mov rdx, r12
    echoes.extend(call);

    let mut answers = calls(&[(read, &[0, line, 512]), (write, &[CONSOLE, answer, ANSWER.len() as u64])]);
    // The request's number, up to the space behind it.
    answers.extend([0x48, 0xbe]); // mov rsi
    answers.extend((line + ASK.len() as u64).to_le_bytes());
    answers.extend([0x31, 0xd2]); // xor edx, edx
    answers.extend([0x48, 0xff, 0xc2, 0x80, 0x3c, 0x16, b' ', 0x75, 0xf7]); // inc rdx; cmp; jne
    answers.extend([0xbf, 1, 0, 0, 0, 0xb8, 1, 0, 0, 0, 0x0f, 0x05]); // write to the console
    answers.extend(calls(&[(write, &[CONSOLE, rest, behind.len() as u64])]));

    let (echoes, answers) = (forever(echoes), forever(answers));
    // The parent, which fork gives a number, goes on behind what the child does.
    let mut code = [start, vec![0x85, 0xc0, 0x0f, 0x85]].concat();
    code.extend((echoes.len() as i32).to_le_bytes());
    program(&[code, echoes, answers].concat(), &data)
}

fn wait_until(service: &Arc<Service<Pretend>>, what: &str, mut is_so: impl FnMut() -> bool) {
    let started = Instant::now();
    while !is_so() {
        assert!(started.elapsed() < LIMIT, "{what}: {:?}", log(service, &NAME));
        thread::sleep(Duration::from_millis(20));
    }
}

/// A device on the network, as the relay sees one.
struct Device(UdpSocket);

impl Device {
    fn new() -> Self {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        Self(socket)
    }

    fn hears_back(&self, port: u16, data: &[u8]) -> bool {
        self.0.send_to(data, (Ipv4Addr::LOCALHOST, port)).unwrap();
        let (mut heard, mut wanted) = ([0; 2048], data.to_vec());
        wanted[0] += 1;
        // What it sent earlier may still come back.
        while let Ok((length, from)) = self.0.recv_from(&mut heard) {
            assert_eq!(from.port(), port);
            if heard[..length] == wanted {
                return true;
            }
        }
        false
    }

    /// Sends until it's answered, as the guest may only be starting.
    fn reaches(&self, service: &Arc<Service<Pretend>>, port: u16, data: &[u8]) {
        wait_until(service, "the guest never answered a device", || self.hears_back(port, data));
    }
}

fn is_free(port: u16) -> bool {
    UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
}

#[test]
fn other_devices_reach_the_guest_while_the_switch_is_on_and_nothing_listens_otherwise() {
    let Some((vmm, kernel)) = vmm_and_kernel() else { return };
    if !whp::has_hyper_vs_devices() {
        return skipped("this Windows is too old to give a guest Hyper-V's network card");
    }
    let files = std::env::temp_dir().join(format!("gh-requests-native-view-real-{}", std::process::id()));
    let start = Start::Kernel {
        kernel: files.join("kernel"),
        initrd: files.join("initrd"),
        append: "console=ttyS0 panic=-1 quiet".into(),
    };
    let parts = Parts {
        vmm,
        sound_helper: None,
        camera_helper: None,
        tpm: files.join("none"),
        folders: files.join("none"),
        switch: None,
        start: Some(start),
    };
    let running = Arc::new(Running::with(parts));
    let (boots, ways) = (Arc::clone(&running), Arc::clone(&running));
    let work = Pretend {
        native_vmm: platform_stands(HyperV::On).into(),
        boots: Some(Box::new(move |settings, sink, stop, ctl| {
            let settings = BootSettings { jail: false, ..settings.clone() };
            native_vmm::boot(&settings, &HeldShares::default(), sink, stop, ctl, &boots)
        })),
        ways: Some(Box::new(move |id| ways.reach(id)?.view)),
        relays: true,
        ..Pretend::default()
    };
    let setup = setup("native-view-real", work);
    assert_eq!(setup.root, files);
    fs::write(files.join("kernel"), fs::read(kernel).unwrap()).unwrap();
    fs::write(files.join("initrd"), initrd(stand_in_for_remoteman())).unwrap();
    for installed in ["kernel", "initrd"] {
        for_every_container(&files.join(installed));
    }

    let service = &setup.service;
    ask(
        service,
        Request::Create { machine: NewMachine { card: Some(Card::None), ..new_machine(&setup, &NAME) } },
    );
    let settings =
        MachineSettings { vmm_backend: VmmBackend::Native, tpm: false, ..hardware(2048, Card::None) };
    assert_eq!(ask(service, Request::Change { name: NAME.clone(), settings }), [Answer::Ok]);
    // What a set-up machine has, in place of what the pretended setup made.
    let disk = service.machines().store.disk(&NAME);
    fs::remove_file(&disk).unwrap();
    disk::create_vhdx(&disk, 1 << 30).unwrap();
    Record { guest: Guest::Windows, installed: true, ..Record::default() }.save(&disk).unwrap();
    /// Ends the machine when the test fails too.
    struct Ends(Arc<Running>);
    impl Drop for Ends {
        fn drop(&mut self) {
            self.0.end(&vm_id(&NAME));
        }
    }
    let _ends = Ends(Arc::clone(&running));

    let starts = || {
        log(service, &NAME).iter().filter(|event| **event == Event::Guest(SAYS_ITS_ADDRESS.into())).count()
    };
    let off = |what: &str| {
        wait_until(service, what, || {
            let machines = service.machines().lock();
            machines[&*NAME].state == State::Off && machines[&*NAME].idle()
        });
        assert!(net(service).rules.is_empty(), "{what}");
    };

    // Off, it's as it was. On, two devices at once get their own answers, as large as they come.
    start_and_run(service, &NAME);
    wait_until(service, "the guest never started", || starts() == 1);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(net(service).calls, [""; 0]);
    let port = info(share(service, &NAME, Some(true))).port.unwrap();
    wait_view(service, &NAME, ShareState::Listening);
    assert_eq!(net(service).calls[1], format!("open_view {port} 10.0.2.15:{REMOTEMAN} through"));
    let (one, two) = (Device::new(), Device::new());
    one.reaches(service, port, b"one");
    two.reaches(service, port, &[2; MOST as usize]);
    one.reaches(service, port, b"one again");

    // What the service asks on the serial port is answered there, and shown to nobody else.
    wait_until(service, "remoteman never said its status", || {
        let shown = shown(service, &NAME);
        shown.fingerprint.as_deref() == Some(HOST)
            && shown.devices.iter().any(|device| device.name == "Phone")
    });
    assert!(!log(service, &NAME).iter().any(|event| format!("{event:?}").contains("ctl")));
    let console = || fs::read_to_string(disk.with_extension("console.log")).unwrap();
    let kept_no_answer =
        |console: &str| console.contains(SAYS_ITS_ADDRESS) && !console.contains("guesthouse: ctl");
    assert!(kept_no_answer(&console()), "{}", console());
    assert_eq!(Record::load(&disk).unwrap().screen.as_deref(), Some(HOST));

    // Off again nothing listens. A port that somebody else took is said, and leaves no rule.
    let closed = |service| {
        wait_until(service, "the port stays open", || is_free(port) && net(service).rules.is_empty());
    };
    share(service, &NAME, Some(false));
    closed(service);
    let taken = UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
    assert!(!one.hears_back(port, b"nobody"));
    share(service, &NAME, Some(true));
    wait_view(service, &NAME, ShareState::Failed);
    assert!(shown(service, &NAME).reason.unwrap().contains(&port.to_string()));
    assert!(net(service).rules.is_empty());
    drop(taken);
    share(service, &NAME, Some(false));
    wait_view(service, &NAME, ShareState::Off);
    share(service, &NAME, Some(true));
    wait_view(service, &NAME, ShareState::Listening);
    one.reaches(service, port, b"back");

    // A guest that restarts does so in its VMM. Its network and the relay stay, and the devices find it again.
    let of_now = || (running.reach(&vm_id(&NAME)).unwrap().process, net(service).calls.len());
    let before = of_now();
    one.0.send_to(&[RESTART], (Ipv4Addr::LOCALHOST, port)).unwrap();
    wait_until(service, "the guest never restarted", || starts() == 2);
    one.reaches(service, port, b"one after");
    two.reaches(service, port, b"two after");
    assert_eq!(of_now(), before);

    // A guest that sends without a pause doesn't hold up the switch.
    one.0.send_to(&[ENDLESS], (Ipv4Addr::LOCALHOST, port)).unwrap();
    let mut heard = [0; 2048];
    for _ in 0..100 {
        wait_until(service, "the guest never sent on", || {
            one.0.recv(&mut heard).is_ok_and(|length| length == 1200 && heard[0] == ENDLESS)
        });
    }
    let began = Instant::now();
    share(service, &NAME, Some(false));
    closed(service);
    assert!(began.elapsed() < Duration::from_secs(10), "it took {:?}", began.elapsed());
    share(service, &NAME, Some(true));
    wait_view(service, &NAME, ShareState::Listening);

    // Ended at once, it leaves nothing behind.
    running.end(&vm_id(&NAME)).unwrap().unwrap();
    off("it never ended");
    assert!(is_free(port));
    assert!(running.reach(&vm_id(&NAME)).is_none());
    assert!(kept_no_answer(&console()), "{}", console());

    // The switch stays on for the next start, which a stop ends. This guest doesn't mind being asked to shut
    // down, so it's asked twice.
    start_and_run(service, &NAME);
    wait_until(service, "the guest never started again", || starts() == 3);
    wait_view(service, &NAME, ShareState::Listening);
    two.reaches(service, port, b"two again");
    for _ in 0..2 {
        ask(service, Request::Stop { name: NAME.clone() });
        super::wait_for(service, &NAME, State::Stopping);
    }
    off("it never stopped");
    assert!(is_free(port));

    let [problem] = &problems(service, &NAME)[..] else { panic!("{:?}", problems(service, &NAME)) };
    assert!(problem.contains(&format!("port {port}")), "{problem}");
}
