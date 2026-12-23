// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The serial port on a Unix socket.

use std::io::{Read, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixStream;

use super::*;
use crate::devices::pl011::MAX_SERIAL_CLIENTS;

#[test]
fn uart_console_log_rejects_fifo_without_waiting_for_a_reader() {
    use std::ffi::CString;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::mpsc;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("console.fifo");
    let name = CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: name is a valid NUL-terminated path in the test directory.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let (tx, rx) = mpsc::channel();
    let fifo = path.clone();
    let worker = std::thread::spawn(move || {
        let result = Com1Serial::new_unstarted(Arc::new(Lines::default()), Some(&fifo));
        tx.send(result.is_err()).unwrap();
    });
    assert!(rx.recv_timeout(Duration::from_secs(2)).expect("console open blocked on FIFO"));
    worker.join().unwrap();

    // With a reader attached the nonblocking open succeeds, so the file
    // type check itself must still reject the FIFO.
    let _reader = fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&path).unwrap();
    let result = Com1Serial::new_unstarted(Arc::new(Lines::default()), Some(&path));
    assert_eq!(result.err().unwrap().kind(), std::io::ErrorKind::InvalidInput);
}

#[test]
fn serial_socket_rejects_existing_files_and_symlinks_without_leaking_staging_paths() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    fs::write(&file, b"preserve").unwrap();
    let path = dir.path().join("serial.sock");
    symlink(&file, &path).unwrap();
    let uart = Arc::new(Com1Serial::new_unstarted(Arc::new(Lines::default()), None).unwrap());
    assert!(uart.bind_socket(&path).is_err());
    assert!(uart.bind_socket(&file).is_err());
    assert_eq!(fs::read_link(path).unwrap(), file);
    assert_eq!(fs::read(file).unwrap(), b"preserve");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn serial_socket_stages_in_a_long_run_directory() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    // At 103 bytes the destination fits sun_path on both macOS and Linux,
    // while the full-length staging name would exceed it on both.
    let parent = dir.path().join("x".repeat(90 - dir.path().as_os_str().len()));
    let path = parent.join("serial.sock");
    assert_eq!(path.as_os_str().len(), 103);
    let uart = Arc::new(Com1Serial::new_unstarted(Arc::new(Lines::default()), None).unwrap());
    let bound = uart.bind_socket(&path).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(fs::read_dir(&parent).unwrap().count(), 1);
    drop(bound);
    assert!(!path.exists());
}

#[test]
fn serial_socket_is_bidirectional_and_wakes_on_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("serial.sock");
    let uart = Arc::new(Com1Serial::new(Arc::new(Lines::default()), None).unwrap());
    let mut socket = uart.attach_socket(&path).unwrap();
    assert_eq!(socket.socket_path(), path);
    assert!(uart.attach_socket(&path).is_err());
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    let mut a = UnixStream::connect(&path).unwrap();
    let mut b = UnixStream::connect(&path).unwrap();
    wait_for(|| socket.client_count() == 2);
    a.write_all(b"hi").unwrap();
    wait_for(|| uart.rx_pending() == 2);
    assert_eq!((uart.pio_read(0, 1), uart.pio_read(0, 1)), (104, 105));
    for &byte in b"ok" {
        uart.pio_write(0, 1, u32::from(byte));
    }
    for stream in [&mut a, &mut b] {
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut buf = [0; 2];
        stream.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ok");
    }
    drop(a);
    wait_for(|| socket.client_count() == 1);
    socket.shutdown();
    assert!(!path.exists());
    drop(uart.attach_socket(&path).unwrap());
    assert!(!path.exists());
}

#[test]
fn serial_socket_loses_nothing_a_client_pastes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("serial.sock");
    let uart = Arc::new(Com1Serial::new(Arc::new(Lines::default()), None).unwrap());
    let socket = uart.attach_socket(&path).unwrap();
    let mut client = UnixStream::connect(&path).unwrap();
    wait_for(|| socket.client_count() == 1);

    let pasted: Vec<u8> = (0..1000).map(|i| (i % 251) as u8).collect();
    client.write_all(&pasted).unwrap();
    // The guest is slower: the buffer is full long before it reads.
    wait_for(|| uart.rx_pending() == 64);
    let mut read = Vec::new();
    while read.len() < pasted.len() {
        wait_for(|| uart.rx_pending() > 0);
        assert_eq!(uart.pio_read(5, 1) & 2, 0, "overrun after {} bytes", read.len());
        read.push(uart.pio_read(0, 1) as u8);
    }
    assert_eq!(read, pasted);

    // It still hears the guest while its own words wait.
    client.write_all(&pasted[..200]).unwrap();
    wait_for(|| uart.rx_pending() == 64);
    uart.pio_write(0, 1, u32::from(b'!'));
    client.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut said = [0; 1];
    client.read_exact(&mut said).unwrap();
    assert_eq!(&said, b"!");

    // A reset empties the buffer without a read. What still waits is for the next boot.
    uart.reset();
    wait_for(|| uart.rx_pending() == 64);
    assert_eq!(uart.pio_read(0, 1), u32::from(pasted[64]));
}

/// A guest that never reads COM1, as Windows, must not have the socket's places taken for good by clients
/// that typed and left. What the last of them typed still arrives once the guest does read.
#[test]
fn serial_clients_that_left_make_room_and_their_words_still_arrive() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("serial.sock");
    let uart = Arc::new(Com1Serial::new(Arc::new(Lines::default()), None).unwrap());
    let socket = uart.attach_socket(&path).unwrap();
    for round in 0..3 * MAX_SERIAL_CLIENTS {
        let mut client = UnixStream::connect(&path).unwrap();
        client.write_all(&[b'a' + round as u8; 100]).unwrap();
        // The guest's own words do not cost a client that left what it typed.
        uart.pio_write(0, 1, u32::from(b'!'));
        drop(client);
        // Until it is known to have left, its place is taken.
        std::thread::sleep(Duration::from_millis(20));
    }
    wait_for(|| socket.client_count() == MAX_SERIAL_CLIENTS && uart.rx_pending() == 64);

    // A new client is let in and hears the guest.
    let mut client = UnixStream::connect(&path).unwrap();
    client.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
    let mut said = [0; 1];
    wait_for(|| {
        uart.pio_write(0, 1, u32::from(b'?'));
        client.read_exact(&mut said).is_ok()
    });
    assert_eq!(&said, b"?");

    let mut read = Vec::new();
    wait_for(|| {
        while uart.rx_pending() > 0 {
            read.push(uart.pio_read(0, 1) as u8);
        }
        socket.client_count() == 1
    });
    let last = b'a' + 3 * MAX_SERIAL_CLIENTS as u8 - 1;
    assert_eq!(read.iter().filter(|&&byte| byte == last).count(), 100);
}
