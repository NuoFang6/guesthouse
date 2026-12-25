//! What this PC calls in a guest, by the real VMM in its container: SSH without a network, and the screen helper. The
//! guest listens where its sshd's socket would, or the helper.

use super::*;
use crate::ssh::{Dial, port_free};
use guest::{DATA_AT, calls, program};
use guesthouse_frames_core::wire::SESSION_PORT;
use std::io::Write;
use std::net::{Ipv4Addr, TcpListener, TcpStream};

const LISTENS: &str = "guesthouse: listening\n";
const ASKS: &[u8] = b"guesthouse: from this PC\n";
const ANSWER: &[u8] = b"guesthouse: from the guest";

/// Answers twice, the second time in a connection that the guest ends itself, and restarts.
fn answers_and_restarts(port: u32) -> Vec<u8> {
    let [write, close, socket, accept, receive, bind, listen, pause, reboot] =
        [1, 3, 41, 43, 45, 49, 50, 35, 169];
    let [vsock, stream, any] = [40u64, 1, 0xffff_ffff];
    const WAIT_ALL: u64 = 0x100;
    const RESTART: u64 = 0x0123_4567;
    let mut data = Vec::new();
    let mut put = |bytes: &[u8]| {
        data.resize(data.len().next_multiple_of(8), 0);
        let at = DATA_AT + data.len() as u64;
        data.extend(bytes);
        at
    };
    let address = put(&[(vsock | u64::from(port) << 32).to_le_bytes(), any.to_le_bytes()].concat());
    let (listens, answer, room) = (put(LISTENS.as_bytes()), put(ANSWER), put(&[0; ASKS.len()]));
    let second = put(&[1u64.to_le_bytes(), 0u64.to_le_bytes()].concat());
    // 0 to 2 are the console.
    let mut all: Vec<(u32, &[u64])> = Vec::new();
    let listener = [
        (socket, vec![vsock, stream, 0]),
        (bind, vec![3, address, 16]),
        (listen, vec![3, 8]),
        (write, vec![1, listens, LISTENS.len() as u64]),
    ];
    let connection = [
        (accept, vec![3, 0, 0]),
        (receive, vec![4, room, ASKS.len() as u64, WAIT_ALL, 0]),
        (write, vec![1, room, ASKS.len() as u64]),
        (write, vec![4, answer, ANSWER.len() as u64]),
        (close, vec![4]),
    ];
    let end = [(pause, vec![second, 0]), (reboot, vec![0xfee1_dead, 672_274_793, RESTART])];
    all.extend(listener.iter().map(|(number, words)| (*number, &words[..])));
    for _ in 0..2 {
        all.extend(connection.iter().map(|(number, words)| (*number, &words[..])));
    }
    all.extend(end.iter().map(|(number, words)| (*number, &words[..])));
    program(&calls(&all), &data)
}

/// Asks the guest at `port` until it answers, as it may not listen yet.
fn asks(port: u16) {
    let end = Instant::now() + LIMIT;
    loop {
        let mut guest = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        guest.set_read_timeout(Some(LIMIT)).unwrap();
        let mut answer = Vec::new();
        // To the end, which the guest makes.
        if guest.write_all(ASKS).is_ok() && guest.read_to_end(&mut answer).is_ok() && !answer.is_empty() {
            assert_eq!(answer, ANSWER);
            return;
        }
        assert!(Instant::now() < end, "the guest doesn't answer");
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_guest_without_a_network_is_reached_on_this_pcs_port_again_after_a_restart() {
    let folder = Folder::new("ssh");
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
    let settings = BootSettings { ssh_port: Some(port), ..real_settings(&folder) };
    let Some(ready) = real_with(&folder, answers_and_restarts(22), settings, None, None) else { return };
    assert!(ready.network.is_none() && ready.calls == Some(Called::Ssh(port)));
    let watched = Watched::default();
    run_for_a_while(&watched, &ready, || {
        for _ in 0..4 {
            asks(port);
        }
        // Its program takes no notice of the first.
        watched.stop.store(true, Ordering::SeqCst);
        watched.wait_for(&Event::State(State::Stopping));
        watched.stop.store(true, Ordering::SeqCst);
    });
    let said = watched.log();
    let count =
        |line: &str| said.iter().filter(|event| **event == Event::Guest(line.trim_end().into())).count();
    let asked = std::str::from_utf8(ASKS).unwrap();
    assert!(count(LISTENS) >= 2 && count(asked) == 4, "{said:?}");
    let line = guesthouse_control::ssh_line(port, "USER");
    assert!(said.iter().any(|event| matches!(event, Event::Note(said) if said.contains(&line))), "{said:?}");
    assert!(!said.iter().any(|event| matches!(event, Event::Problem(_))), "{said:?}");
    assert!(port_free(port), "it's nobody's any more");
}

/// The guest isn't Windows, but it's said to have it, and listens where Windows' helper does.
#[test]
fn a_windows_guests_screen_helper_is_reached_again_after_a_restart() {
    let folder = Folder::new("helper");
    tpm::make_state(&folder, Kind::Builtin);
    let (guest, none) = (answers_and_restarts(SESSION_PORT), folder.path("none"));
    let Some(ready) = real_with(&folder, guest, real_settings(&folder), None, Some(none)) else { return };
    assert_eq!(ready.calls, Some(Called::Helper));
    let watched = Watched::default();
    run_for_a_while(&watched, &ready, || {
        let end = Instant::now() + LIMIT;
        // It stays the same over the restarts.
        let helper = loop {
            if let Some(helper) = watched.running.reach(&ready.name).and_then(|reach| reach.helper) {
                break helper;
            }
            assert!(Instant::now() < end, "it doesn't start");
            thread::sleep(Duration::from_millis(10));
        };
        for _ in 0..4 {
            let mut answer = Vec::new();
            while answer.is_empty() {
                assert!(Instant::now() < end, "the guest doesn't answer");
                let Ok(mut call) = helper.dial() else { continue };
                let _ = call.write_all(ASKS).and_then(|()| call.read_to_end(&mut answer));
                call.close();
            }
            assert_eq!(answer, ANSWER);
        }
        watched.stop.store(true, Ordering::SeqCst);
        watched.wait_for(&Event::State(State::Stopping));
        watched.stop.store(true, Ordering::SeqCst);
    });
    let said = watched.log();
    assert!(!said.iter().any(|event| matches!(event, Event::Problem(_))), "{said:?}");
}

/// The VMM takes no calls for a guest without Hyper-V's sockets, so the machine starts without them.
#[test]
fn a_guest_that_may_run_machines_of_its_own_has_no_ssh_without_a_network() {
    let folder = Folder::new("ssh-nested");
    let settings = BootSettings { ssh_port: Some(2201), ..real_settings(&folder) };
    fs::write(&settings.disk, b"no disk").unwrap();
    Record { guest: Guest::Linux, installed: true, ..Record::default() }.save(&settings.disk).unwrap();
    let start =
        Start::Kernel { kernel: folder.path("kernel"), initrd: folder.path("initrd"), append: "".into() };
    let vmm = PathBuf::from(std::env::var_os("ComSpec").unwrap());
    let parts = Parts { vmm, sound_helper: None, start: Some(start), ..Parts::in_folder(&folder.0) };
    let running = Running::with(parts);
    let made = ready(&settings, &HeldShares::default(), &running).unwrap();
    assert!(made.calls == Some(Called::Ssh(2201)) && made.told.is_empty(), "{:?}", made.told);
    drop(made);
    let nested = BootSettings { nested_virtualization: true, ..settings };
    let made = ready(&nested, &HeldShares::default(), &running).unwrap();
    let [Event::Problem(why)] = &made.told[..] else { panic!("{:?}", made.told) };
    assert!(
        made.calls.is_none() && why.contains("no SSH") && why.contains("virtual machines of its own"),
        "{why}"
    );
}
