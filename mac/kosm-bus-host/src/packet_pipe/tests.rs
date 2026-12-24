// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Two ends in one process, and those who aren't to be one.

use super::strangers::Stranger;
use super::*;
use std::fs::File;
use std::path::PathBuf;
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_CANT_OPEN_ANONYMOUS};
use windows::Win32::Security::{RevertToSelf, TOKEN_QUERY};
use windows::Win32::Storage::FileSystem::FILE_GENERIC_READ;
use windows::Win32::System::Pipes::{ImpersonateNamedPipeClient, PIPE_UNLIMITED_INSTANCES};
use windows::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

fn name(of: &str) -> PathBuf {
    format!(r"\\.\pipe\guesthouse-test-{of}-{}", std::process::id()).into()
}

fn pair(of: &str) -> (PacketPipe, PacketPipe) {
    let served = PacketPipe::serve(&name(of)).unwrap();
    let client = PacketPipe::connect(&name(of)).unwrap();
    assert!(served.accept(Duration::ZERO).unwrap());
    (served, client)
}

#[test]
fn packets_stay_apart_both_ways_and_the_end_is_an_empty_one() {
    let (served, client) = pair("apart");
    let mut packet = [0; 16];
    assert_eq!(client.receive(&mut packet, Some(Duration::ZERO)).unwrap(), None);
    for (from, to) in [(&client, &served), (&served, &client)] {
        assert!(from.send(&[1, 2, 3]).unwrap() && from.send(&[4]).unwrap());
        assert_eq!(to.receive(&mut packet, None).unwrap(), Some(3));
        assert_eq!(packet[..3], [1, 2, 3]);
        assert_eq!(to.receive(&mut packet, None).unwrap(), Some(1));
        assert_eq!(packet[0], 4);
    }
    // What was said before the end is still heard.
    client.send(&[5]).unwrap();
    drop(client);
    assert_eq!(served.receive(&mut packet, None).unwrap(), Some(1));
    assert_eq!(served.receive(&mut packet, None).unwrap(), Some(0));
    assert!(served.send(&[1]).is_err());
}

/// What a program that only plays a machine's sound is given.
#[test]
fn a_reader_in_the_served_ones_place_reads_the_same_packets_and_can_send_none() {
    let (served, client) = pair("reader");
    client.send(&[1; 100]).unwrap();
    client.send(&[2; 5]).unwrap();
    assert_eq!(served.waiting().unwrap(), 105);
    let reader = PacketPipe::handed_down(served.for_a_reader().unwrap()).unwrap();
    let mut packet = [0; 200];
    assert_eq!(reader.receive(&mut packet, Some(Duration::ZERO)).unwrap(), Some(100));
    assert_eq!(reader.send(&[3]).unwrap_err().raw_os_error(), Some(ERROR_ACCESS_DENIED.0 as i32));
    // It goes, and nothing else does with it.
    drop(reader);
    assert_eq!(served.waiting().unwrap(), 5);
    assert!(client.send(&[4]).unwrap() && served.send(&[5]).unwrap());

    // Whatever waits, also what is longer than any packet of ours, is dropped and followed by the next.
    client.send(&[6; 20_000]).unwrap();
    served.forget().unwrap();
    assert_eq!(served.waiting().unwrap(), 0);
    client.send(&[7]).unwrap();
    assert_eq!(served.receive(&mut packet, Some(Duration::ZERO)).unwrap(), Some(1));
    drop(client);
    assert!(served.waiting().is_err());
}

#[test]
fn an_end_that_takes_nothing_holds_nobody_up_and_gets_whole_packets_later() {
    let (served, client) = pair("full");
    let started = Instant::now();
    let sent = (0..200).filter(|_| client.send(&[7; 4096]).unwrap()).count();
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    assert!((10..=20).contains(&sent), "{sent}");
    let mut packet = [0; 8192];
    for _ in 0..sent {
        assert_eq!(served.receive(&mut packet, Some(Duration::ZERO)).unwrap(), Some(4096));
    }
    assert_eq!(served.receive(&mut packet, Some(Duration::ZERO)).unwrap(), None);
    assert!(client.send(&[8]).unwrap(), "there is room again");
}

#[test]
fn one_waits_for_a_client_as_long_as_it_is_told_and_nobody_else_gets_the_name() {
    let served = PacketPipe::serve(&name("wait")).unwrap();
    assert!(!served.accept(Duration::from_millis(20)).unwrap());
    assert!(PacketPipe::serve(&name("wait")).is_err());
    let _client = PacketPipe::connect(&name("wait")).unwrap();
    assert_eq!(open(&name("wait")), Err(ERROR_PIPE_BUSY), "there is room for one");
    assert!(served.accept(Duration::ZERO).unwrap());
    assert!(PacketPipe::connect(&name("nobody")).is_err());
}

/// A pipe as programs make them that say nothing of who may open it. Then everybody may read from it.
fn plain(name: &Path) -> io::Result<OwnedHandle> {
    // SAFETY: the name ends in a zero and lives through the call. The new handle is owned at once.
    unsafe {
        let pipe = CreateNamedPipeW(
            &HSTRING::from(name),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE,
            PIPE_UNLIMITED_INSTANCES,
            ROOM,
            ROOM,
            0,
            None,
        );
        if pipe == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(pipe.0))
    }
}

/// Opens a pipe only to read from it, which is the least that somebody might want.
fn open(name: &Path) -> Result<(), WIN32_ERROR> {
    let opened = OpenOptions::new().access_mode(FILE_GENERIC_READ.0).open(name);
    opened.map(|_: File| ()).map_err(|error| WIN32_ERROR(error.raw_os_error().unwrap() as u32))
}

#[test]
fn a_pipe_that_a_contained_program_made_first_is_neither_joined_nor_used() {
    let contained = Stranger::less_trusted();
    let theirs = contained.does(|| PacketPipe::over(plain(&name("taken"))?)).unwrap();
    assert!(PacketPipe::serve(&name("taken")).is_err(), "one end of ours and one of theirs");
    let refused = PacketPipe::connect(&name("taken")).err().expect("it isn't ours");
    assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
    assert!(theirs.accept(Duration::ZERO).unwrap(), "it was opened");
    assert_eq!(theirs.receive(&mut [0; 16], None).unwrap(), Some(0), "and nothing was said");
    // Nor can such a program make one that looks like ours.
    assert!(contained.does(|| PacketPipe::serve(&name("alike"))).is_err());
}

#[test]
fn only_this_user_s_own_programs_get_in() {
    let _plain = [plain(&name("plain")).unwrap(), plain(&name("plain")).unwrap()];
    let served = PacketPipe::serve(&name("own")).unwrap();
    for (who, stranger) in
        [("less trusted", Stranger::less_trusted()), ("somebody else", Stranger::somebody_else())]
    {
        assert_eq!(stranger.does(|| open(&name("plain"))), Ok(()), "{who} would get in");
        assert_eq!(stranger.does(|| open(&name("own"))), Err(ERROR_ACCESS_DENIED), "{who}");
    }
    let contained = Stranger::contained("guesthouse.test.one");
    assert_eq!(contained.does(|| open(&name("own"))), Err(ERROR_ACCESS_DENIED));
    let _client = PacketPipe::connect(&name("own")).unwrap();
    assert!(served.accept(Duration::ZERO).unwrap());
}

#[test]
fn one_container_is_let_in_where_it_is_named_and_nobody_else_with_it() {
    let vmm = Stranger::contained("guesthouse.test.one");
    let served = PacketPipe::serve_for(&name("container"), Some(&vmm.container.parse().unwrap())).unwrap();
    for stranger in
        [Stranger::contained("guesthouse.test.another"), Stranger::less_trusted(), Stranger::somebody_else()]
    {
        assert_eq!(stranger.does(|| open(&name("container"))), Err(ERROR_ACCESS_DENIED));
    }
    vmm.does(|| {
        let client = PacketPipe::connect(&name("container")).unwrap();
        assert!(served.accept(Duration::ZERO).unwrap());
        let mut packet = [0; 16];
        assert!(client.send(&[1, 2]).unwrap() && served.send(&[3]).unwrap());
        assert_eq!(served.receive(&mut packet, None).unwrap(), Some(2));
        assert_eq!(client.receive(&mut packet, None).unwrap(), Some(1));
    });
    // The user's own programs still are.
    served.let_go().unwrap();
    assert!(!served.accept(Duration::ZERO).unwrap());
    PacketPipe::connect(&name("container")).unwrap();
}

#[test]
fn only_the_sid_of_one_container_is_taken_for_one() {
    let one = Stranger::contained("guesthouse.test.one").container;
    assert!(one.parse::<Container>().is_ok(), "{one}");
    let more = format!("{one})(A;;GA;;;WD");
    // All containers, all restricted ones, everybody, and one of a container within that one.
    for wrong in ["", "S-1-15-2-1", "S-1-15-2-2", "S-1-1-0", &more, &format!("{one}-1-2-3-4"), &one[..20]] {
        assert!(wrong.parse::<Container>().is_err(), "{wrong}");
    }
}

#[test]
fn nobody_gets_in_over_the_network() {
    let over_there = |of: &str| PathBuf::from(name(of).to_str().unwrap().replacen('.', "localhost", 1));
    let _plain = plain(&name("shared")).unwrap();
    if let Err(why) = open(&over_there("shared")) {
        eprintln!("skipped: this PC doesn't let itself in over the network: {why:?}");
        return;
    }
    let _served = PacketPipe::serve(&name("here")).unwrap();
    assert!(open(&over_there("here")).is_err());
    assert_eq!(open(&name("here")), Ok(()));
}

#[test]
fn whoever_serves_a_pipe_can_t_act_as_its_client() {
    let (served, client) = pair("anonymous");
    client.send(&[1]).unwrap();
    served.receive(&mut [0; 16], None).unwrap();
    let mut token = HANDLE::default();
    // SAFETY: the pipe is open, there is a place for the token, and the thread is itself again at once.
    let got = unsafe {
        ImpersonateNamedPipeClient(raw(&served.pipe)).unwrap();
        let got = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &raw mut token);
        RevertToSelf().unwrap();
        got
    };
    assert_eq!(got.err().as_ref().and_then(code), Some(ERROR_CANT_OPEN_ANONYMOUS));
}

#[test]
fn one_who_only_looks_makes_room_for_the_next() {
    let served = PacketPipe::serve(&name("look")).unwrap();
    assert!(name("look").exists() && served.accept(Duration::ZERO).unwrap());
    assert_eq!(served.receive(&mut [0; 16], None).unwrap(), Some(0));
    thread::scope(|scope| {
        let next = scope.spawn(|| PacketPipe::connect(&name("look")).unwrap());
        // There is no room yet, so the next one waits.
        thread::sleep(Duration::from_millis(100));
        served.let_go().unwrap();
        assert!(served.accept(Duration::from_secs(5)).unwrap());
        next.join().unwrap().send(&[1]).unwrap();
    });
    assert_eq!(served.receive(&mut [0; 16], None).unwrap(), Some(1));
}
