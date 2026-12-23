// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::{Duration, Instant};

use super::*;
use crate::devices::pl011::tests::wait_until;
use crate::devices::pl011::*;
use crate::gic::{FakeIrqSink, IrqEvent};

fn read_exact_with_timeout(stream: &mut UnixStream, len: usize) -> Vec<u8> {
    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut out = vec![0u8; len];
    stream.read_exact(&mut out).unwrap();
    out
}

#[test]
fn serial_socket_bidirectional_io_without_console_log_and_clean_drop() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let sock_path = dir.path().join("serial.sock");
    let irq = Arc::new(FakeIrqSink::new());
    let uart = Arc::new(Pl011::new(irq.clone(), None).unwrap());

    // Enable RX interrupt delivery to verify client-to-guest IRQ signaling.
    uart.write(UARTICR, 4, u64::from(INT_MASK_ALL));
    uart.write(UARTIMSC, 4, u64::from(INT_RX));
    let _ = irq.take_events();

    let server = uart.attach_socket(&sock_path).unwrap();
    assert_eq!(server.socket_path(), sock_path.as_path());
    assert_eq!(fs::symlink_metadata(&sock_path).unwrap().mode() & 0o777, 0o600);

    let mut client = UnixStream::connect(&sock_path).unwrap();
    wait_until(Duration::from_secs(2), || server.client_count() == 1, "client accepted");

    // Partial prompt without trailing newline must be delivered promptly for interactive consoles.
    for &b in b"login: " {
        uart.write(UARTDR, 1, u64::from(b));
    }
    assert_eq!(read_exact_with_timeout(&mut client, 7), b"login: ");

    // Client input injects into PL011 RX FIFO and asserts SPI 33.
    client.write_all(b"root\r").unwrap();
    client.flush().unwrap();
    wait_until(Duration::from_secs(2), || uart.rx_pending() == 5, "RX bytes injected");
    assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: INTID_PL011, level: true }]);

    let mut rx = Vec::new();
    for _ in 0..5 {
        rx.push(uart.read(UARTDR, 4) as u8);
    }
    assert_eq!(rx, b"root\r");
    assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: INTID_PL011, level: false }]);

    // Dropping the RAII guard joins the worker thread, detaches TX hook, and unlinks the socket.
    drop(server);
    assert!(!sock_path.exists(), "serial.sock must be unlinked on Drop");
    let mut eof_probe = [0u8; 8];
    match client.read(&mut eof_probe) {
        Ok(0) => {}
        Err(e) if matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::BrokenPipe) => {}
        other => panic!("expected EOF after server drop, got {other:?}"),
    }

    // After drop, a new socket server can be attached cleanly to the same PL011.
    let server2 = uart.attach_socket(&sock_path).unwrap();
    assert!(sock_path.exists());
    drop(server2);
    assert!(!sock_path.exists());
}

#[test]
fn serial_socket_remains_active_when_console_log_hits_cap() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let log_path = dir.path().join("console.log");
    let sock_path = dir.path().join("serial.sock");
    let irq = Arc::new(FakeIrqSink::new());
    let uart = Arc::new(Pl011::new_with_cap(irq, Some(&log_path), 16).unwrap());
    let server = uart.attach_socket(&sock_path).unwrap();

    let mut client = UnixStream::connect(&sock_path).unwrap();
    wait_until(Duration::from_secs(2), || server.client_count() == 1, "client accepted");

    let msg = b"0123456789abcdef-beyond-console-log-cap-still-interactive!\n";
    for &b in msg {
        uart.write(UARTDR, 1, u64::from(b));
    }
    uart.flush();

    assert_eq!(read_exact_with_timeout(&mut client, msg.len()), msg);
    assert_eq!(fs::read(&log_path).unwrap(), b"0123456789abcdef");
}

#[test]
fn serial_socket_multiclient_fanout_and_enforces_max_client_cap() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let sock_path = dir.path().join("serial.sock");
    let irq = Arc::new(FakeIrqSink::new());
    let uart = Arc::new(Pl011::new(irq, None).unwrap());
    let server = uart.attach_socket(&sock_path).unwrap();

    let mut clients: Vec<UnixStream> =
        (0..MAX_SERIAL_CLIENTS).map(|_| UnixStream::connect(&sock_path).unwrap()).collect();
    wait_until(
        Duration::from_secs(2),
        || server.client_count() == MAX_SERIAL_CLIENTS,
        "all 4 serial clients accepted",
    );

    // 5th client exceeds MAX_SERIAL_CLIENTS -> accepted and closed immediately.
    let mut rejected = UnixStream::connect(&sock_path).unwrap();
    // On macOS, SO_RCVTIMEO may return EINVAL if the peer already closed the socket.
    let _ = rejected.set_read_timeout(Some(Duration::from_secs(2)));
    let mut probe = [0u8; 8];
    match rejected.read(&mut probe) {
        Ok(0) => {}
        Err(e) if matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::BrokenPipe) => {}
        other => panic!("5th client must receive immediate EOF, got {other:?}"),
    }
    assert_eq!(server.client_count(), MAX_SERIAL_CLIENTS);

    // Guest TX fans out to all 4 connected clients.
    for &b in b"fanout!" {
        uart.write(UARTDR, 1, u64::from(b));
    }
    for c in &mut clients {
        assert_eq!(read_exact_with_timeout(c, 7), b"fanout!");
    }

    // Disconnecting one client frees a slot for a new connection.
    clients.pop();
    wait_until(
        Duration::from_secs(2),
        || server.client_count() == MAX_SERIAL_CLIENTS - 1,
        "disconnected client reaped",
    );
    let mut replacement = UnixStream::connect(&sock_path).unwrap();
    wait_until(
        Duration::from_secs(2),
        || server.client_count() == MAX_SERIAL_CLIENTS,
        "replacement client accepted",
    );
    for &b in b"ok" {
        uart.write(UARTDR, 1, u64::from(b));
    }
    assert_eq!(read_exact_with_timeout(&mut replacement, 2), b"ok");
}

#[test]
fn serial_socket_stalled_client_never_blocks_vcpu_or_healthy_client() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let sock_path = dir.path().join("serial.sock");
    let irq = Arc::new(FakeIrqSink::new());
    let uart = Arc::new(Pl011::new(irq, None).unwrap());
    let server = uart.attach_socket(&sock_path).unwrap();

    let mut healthy = UnixStream::connect(&sock_path).unwrap();
    healthy.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    // Stalled client connects and does not read while we flood TX beyond socket + tx_buf caps.
    let mut stalled = UnixStream::connect(&sock_path).unwrap();
    wait_until(Duration::from_secs(2), || server.client_count() == 2, "both clients accepted");

    let sentinel = b"<END-MARKER>";
    let reader = thread::spawn(move || {
        let mut received = 0usize;
        let mut tail = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            match healthy.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    received += n;
                    tail.extend_from_slice(&buf[..n]);
                    if tail.len() > 256 {
                        tail.drain(..tail.len() - 256);
                    }
                    if tail.windows(sentinel.len()).any(|w| w == sentinel) {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        (received, tail.windows(sentinel.len()).any(|w| w == sentinel))
    });

    // Flood 256 KiB (> 4x MAX_CLIENT_TX_BUF and > kernel AF_UNIX buffer) from vCPU thread.
    let total_bytes = 256 * 1024usize;
    let start = Instant::now();
    for i in 0..total_bytes {
        uart.write(UARTDR, 1, u64::from(b'A' + (i % 26) as u8));
        if i % 8192 == 8191 {
            thread::sleep(Duration::from_millis(1));
        }
    }
    for &b in sentinel {
        uart.write(UARTDR, 1, u64::from(b));
    }
    assert!(start.elapsed() < Duration::from_secs(2), "vCPU UARTDR writes stalled on slow client");

    let (received, saw_marker) = reader.join().unwrap();
    assert!(received > 0 && saw_marker, "healthy client missed marker while stalled client was blocked");

    // Once the stalled client resumes reading, queued bytes drain cleanly via write readiness.
    stalled.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut drained = [0u8; 4096];
    let n = stalled.read(&mut drained).unwrap();
    assert!(n > 0, "stalled client should receive queued TX once it starts reading");

    // Dropping the server while `stalled` is still open must complete promptly without hanging.
    let drop_start = Instant::now();
    drop(server);
    assert!(drop_start.elapsed() < Duration::from_secs(1), "Drop hung with stalled client open");
    drop(stalled);
}

#[test]
fn push_bounded_caps_memory_and_retains_latest_bytes() {
    let mut buf = VecDeque::new();
    socket::push_bounded(&mut buf, b"abcd", 6);
    assert_eq!(buf.iter().copied().collect::<Vec<_>>(), b"abcd");

    socket::push_bounded(&mut buf, b"efgh", 6);
    assert_eq!(buf.iter().copied().collect::<Vec<_>>(), b"cdefgh");

    socket::push_bounded(&mut buf, b"0123456789", 6);
    assert_eq!(buf.iter().copied().collect::<Vec<_>>(), b"456789");
}

#[test]
fn serial_socket_security_rejects_symlink_replaces_stale_and_prevents_double_attach() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let irq = Arc::new(FakeIrqSink::new());
    let uart = Arc::new(Pl011::new(irq, None).unwrap());

    // 1. Refuse to bind over an existing symlink.
    let victim = dir.path().join("victim.txt");
    fs::write(&victim, b"preserve").unwrap();
    let sym_sock = dir.path().join("sym.sock");
    symlink(&victim, &sym_sock).unwrap();
    assert_eq!(uart.attach_socket(&sym_sock).unwrap_err().kind(), ErrorKind::InvalidInput);
    assert_eq!(fs::read(&victim).unwrap(), b"preserve");

    // 2. Replace a stale non-symlink Unix socket cleanly.
    let stale_sock = dir.path().join("serial.sock");
    {
        let _stale_listener = UnixListener::bind(&stale_sock).unwrap();
    }
    assert!(stale_sock.exists());
    let server = uart.attach_socket(&stale_sock).unwrap();
    assert_eq!(fs::symlink_metadata(&stale_sock).unwrap().mode() & 0o777, 0o600);

    // 3. Reject a second concurrent attach on the same PL011 without creating the second path.
    let second_sock = dir.path().join("serial2.sock");
    assert_eq!(uart.attach_socket(&second_sock).unwrap_err().kind(), ErrorKind::AlreadyExists);
    assert!(!second_sock.exists());

    drop(server);
    assert!(!stale_sock.exists());
}
