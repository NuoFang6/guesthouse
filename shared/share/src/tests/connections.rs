// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

#[test]
fn a_quiet_connection_ends() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let (ours, guest) = std::os::unix::net::UnixStream::pair().unwrap();
    limit_quiet(&ours, std::time::Duration::from_millis(200)).unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let ended =
            Share::new(&root, KEY, Access::ReadWrite).unwrap().serve(io::BufReader::new(&ours), &ours);
        sender.send(ended.is_ok())
    });
    let ended = receiver.recv_timeout(std::time::Duration::from_secs(5));
    assert_eq!(ended, Ok(true), "a connection that says nothing must end by itself");
    drop(guest);
}

#[test]
fn shared_socket_releases_an_idle_worker_after_the_last_response() {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let scratch = Scratch::new();
    let share = Share::new(&shared(&scratch), KEY, Access::ReadOnly).unwrap();
    let (ours, mut guest) = UnixStream::pair().unwrap();
    guest.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
    let worker = std::thread::spawn(move || share.serve_socket(&ours));
    guest.write_all(b"GET /k3y/hello.txt HTTP/1.1\r\n\r\n").unwrap();
    let response = io::read_to_string(guest).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK"));
    assert!(response.ends_with("hi"));
    worker.join().unwrap().unwrap();
}

#[test]
fn a_peer_closing_during_the_idle_read_ends_the_connection_cleanly() {
    use std::io::{BufReader, Read};
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    // Close after the idle timeout is set, before the blocking read returns.
    struct Closing<'a>(&'a UnixStream, Option<UnixStream>);
    impl Read for Closing<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            drop(self.1.take());
            self.0.read(buf)
        }
    }

    let scratch = Scratch::new();
    let share = Share::new(&shared(&scratch), KEY, Access::ReadOnly).unwrap();
    let (ours, guest) = UnixStream::pair().unwrap();
    let reader = BufReader::new(Closing(&ours, Some(guest)));
    share.serve_inner(reader, &ours, Some((ours.as_fd(), Duration::from_secs(2)))).unwrap();
}

#[test]
fn idle_connections_end_but_an_upload_can_pause_and_pipeline_another_request() {
    use std::io::{BufReader, Write};
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let scratch = Scratch::new();
    let root = shared(&scratch);
    let (ours, mut guest) = UnixStream::pair().unwrap();
    guest.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
    let share = Share::new(&root, KEY, Access::ReadWrite).unwrap();
    let worker = std::thread::spawn(move || {
        share.serve_inner(BufReader::new(&ours), &ours, Some((ours.as_fd(), Duration::from_millis(150))))
    });
    write!(guest, "PUT /k3y/slow HTTP/1.1\r\nContent-Length: 4\r\nExpect: 100-continue\r\n\r\n").unwrap();
    let mut reader = BufReader::new(&guest);
    let line = guesthouse_basics::capped_line::read_capped_line(&mut reader, 128).unwrap().unwrap();
    assert_eq!(line, "HTTP/1.1 100 Continue\r");
    std::thread::sleep(Duration::from_millis(350));
    write!(&guest, "dataGET /k3y/slow HTTP/1.1\r\n\r\n").unwrap();
    let response = io::read_to_string(reader).unwrap();
    assert!(response.contains("HTTP/1.1 201 Created"));
    assert!(response.contains("HTTP/1.1 200 OK"));
    assert!(response.ends_with("data"));
    worker.join().unwrap().unwrap();
}

#[test]
fn the_listener_outlives_a_guest_that_uses_up_its_file_handles() {
    use crate::listener::{after_refused, raise_handle_limit};
    use rustix::io::Errno;
    use std::time::Duration;
    // What accept gives when every handle is taken by connections deep in the folder.
    for errno in [Errno::MFILE, Errno::NFILE, Errno::NOBUFS, Errno::NOMEM] {
        let pause = after_refused(&io::Error::from(errno)).expect("the server must go on");
        assert!(pause > Duration::ZERO, "a full table must not be asked again at once");
    }
    assert_eq!(after_refused(&io::Error::from(Errno::INTR)), Some(Duration::ZERO));
    assert_eq!(after_refused(&io::Error::from(Errno::CONNABORTED)), Some(Duration::ZERO));
    // A listener that is no socket any more cannot be waited out.
    assert_eq!(after_refused(&io::Error::from(Errno::BADF)), None);
    assert_eq!(after_refused(&io::Error::from(Errno::INVAL)), None);
    // More than the 256 a program started from the Dock has, when the Mac allows it.
    raise_handle_limit();
    let limit = rustix::process::getrlimit(rustix::process::Resource::Nofile);
    let allowed = limit.maximum.unwrap_or(u64::MAX).min(10_240);
    assert!(limit.current.is_none_or(|current| current >= allowed), "{limit:?}");
}

#[test]
fn the_listener_serves_each_connection_on_the_shared_socket() {
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let socket = scratch.path("s");
    let listener = UnixListener::bind(&socket).unwrap();
    let share = Share::new(&root, KEY, Access::ReadOnly).unwrap();
    // Ends with the test's process: a listener has no last connection.
    std::thread::spawn(move || crate::serve_listener(share, &listener));
    for _ in 0..3 {
        let mut stream = UnixStream::connect(&socket).unwrap();
        stream.write_all(&request("GET", "/hello.txt", &[("Connection", "close")], b"")).unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 200 OK\r\n") && reply.ends_with("\r\n\r\nhi"), "{reply}");
    }
}

#[test]
fn only_a_few_folder_listings_are_held_at_once() {
    use crate::listener::Gate;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;
    let gate = Arc::new(Gate::new(2));
    let (first, second) = (gate.enter(), gate.enter());
    let (entered, seen) = mpsc::channel();
    let waiting = Arc::clone(&gate);
    let third = std::thread::spawn(move || {
        let _turn = waiting.enter();
        entered.send(()).unwrap();
    });
    assert!(seen.recv_timeout(Duration::from_millis(100)).is_err(), "a third listing must wait");
    drop(first);
    seen.recv_timeout(Duration::from_secs(5)).expect("a freed turn goes to the one waiting");
    third.join().unwrap();
    drop(second);
    // Both turns are back.
    let _both = (gate.enter(), gate.enter());
}
