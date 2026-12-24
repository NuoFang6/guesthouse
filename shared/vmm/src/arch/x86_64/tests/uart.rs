// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The serial port.

use super::*;

#[test]
fn uart_divisor_irq_priority_and_fifo_overrun() {
    let irq = Arc::new(Lines::default());
    let uart = Com1Serial::new(irq.clone(), None).unwrap();
    assert_eq!(uart.pio_read(5, 1), 0x60);
    uart.pio_write(3, 1, 0x83);
    uart.pio_write(0, 1, 0x12);
    uart.pio_write(1, 1, 0x34);
    assert_eq!((uart.pio_read(0, 1), uart.pio_read(1, 1)), (0x12, 0x34));
    uart.pio_write(3, 1, 3);
    assert_eq!(uart.pio_read(1, 1), 0);
    uart.pio_write(7, 1, 0xa5);
    assert_eq!(uart.pio_read(7, 1), 0xa5);

    uart.pio_write(2, 1, 7);
    uart.pio_write(1, 1, 7);
    assert_eq!(uart.pio_read(2, 1), 0xc2); // TX empty, read clears
    assert_eq!(uart.pio_read(2, 1), 0xc1);
    assert_eq!(irq.take(), [(4, true), (4, false)]);
    uart.inject_rx(b"ab");
    uart.inject_rx(&[0x5a; 64]);
    assert_eq!(uart.rx_pending(), 64);
    assert_eq!(uart.pio_read(2, 1), 0xc6); // Line status before data
    assert_eq!(uart.pio_read(5, 1), 0x63);
    assert_eq!(uart.pio_read(5, 1), 0x61);
    assert_eq!(uart.pio_read(2, 1), 0xc4);
    assert_eq!(uart.pio_read(0, 1), u32::from(b'a'));
    assert_eq!(uart.pio_read(0, 1), u32::from(b'b'));
    assert_eq!(irq.take(), [(4, true)]);
    uart.pio_write(2, 1, 3);
    assert_eq!(uart.rx_pending(), 0);
    assert_eq!(irq.take(), [(4, false)]);
    uart.pio_write(0, 1, 42);
    assert_eq!(uart.pio_read(2, 1), 0xc2);
    assert_eq!(irq.take(), [(4, true), (4, false)]);
}

#[test]
fn what_the_system_writes_is_told_apart_from_what_its_firmware_did() {
    let uart = Com1Serial::new(Arc::new(Lines::default()), None).unwrap();
    let write = |text: &str| text.bytes().for_each(|byte| uart.pio_write(0, 1, u32::from(byte)));
    write("GNU GRUB");
    assert!(!uart.system_said());
    uart.system_has_started();
    write("\r\n ");
    assert!(!uart.system_said(), "nothing that can be seen");
    // The guest restarts, and its firmware writes again.
    PioDevice::reset(&uart);
    write("BdsDxe: loading");
    assert!(!uart.system_said());
    uart.system_has_started();
    write("L");
    assert!(uart.system_said());
    PioDevice::reset(&uart);
    assert!(uart.system_said(), "it said it before it restarted");
}

#[test]
fn uart_below_trigger_timeout_wakes_a_halted_guest() {
    let irq = Arc::new(Lines::default());
    let uart = Com1Serial::new(irq.clone(), None).unwrap();
    uart.pio_write(3, 1, 0x83);
    uart.pio_write(0, 1, 12); // 9600 baud, 8N1
    uart.pio_write(3, 1, 3);
    uart.pio_write(2, 1, 0x41); // Trigger at four bytes
    uart.pio_write(1, 1, 1);
    let start = Instant::now();
    uart.inject_rx(b"a");
    // No guest I/O until the interrupt has arrived.
    wait_for(|| !irq.0.lock().unwrap().is_empty());
    assert!(start.elapsed() >= Duration::from_millis(4));
    assert_eq!(uart.pio_read(2, 1), 0xcc);
    assert_eq!(uart.pio_read(0, 1), 97);
    assert_eq!(irq.take(), [(4, true), (4, false)]);
    uart.inject_rx(b"abcd");
    assert_eq!(uart.pio_read(2, 1), 0xc4);
    uart.pio_write(2, 1, 0x43);
    assert_eq!(irq.take(), [(4, true), (4, false)]);
}

#[test]
fn uart_loopback_routes_modem_lines_and_rx() {
    let irq = Arc::new(Lines::default());
    let uart = Com1Serial::new(irq.clone(), None).unwrap();
    uart.pio_write(1, 1, 9);
    uart.pio_write(4, 1, 0x1e);
    assert_eq!(uart.pio_read(2, 1), 0);
    assert_eq!(uart.pio_read(6, 1), 0xd2);
    assert_eq!(uart.pio_read(6, 1), 0xd0);
    uart.inject_rx(b"ignored");
    uart.pio_write(0, 1, 0x42);
    assert_eq!(uart.pio_read(2, 1), 4);
    assert_eq!(uart.pio_read(0, 1), 0x42);
    assert_eq!(uart.rx_pending(), 0);
    assert_eq!(irq.take(), [(4, true), (4, false), (4, true), (4, false)]);
}

#[test]
fn uart_console_log_is_private_bounded_and_rejects_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("console.log");
    let irq = Arc::new(Lines::default());
    let uart = Com1Serial::new_with_cap(irq.clone(), Some(&path), 12).unwrap();
    for &byte in b"test\nstart\nnewest\n" {
        uart.pio_write(0, 1, u32::from(byte));
    }
    uart.flush();
    assert_eq!(fs::read(&path).unwrap(), b"test\nsnewest", "its start and what came last");
    #[cfg(unix)]
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&path).unwrap().permissions()) & 0o777,
        0o600
    );
    let link = dir.path().join("link");
    if test_link(&path, &link) {
        assert!(Com1Serial::new(irq, Some(&link)).is_err());
    }
    assert_eq!(fs::read(&path).unwrap(), b"test\nsnewest");
}
