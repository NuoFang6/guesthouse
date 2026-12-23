// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use std::fs;
use std::io::Write;
use std::sync::Arc;
#[cfg(unix)]
use std::time::{Duration, Instant};

use super::*;
use crate::gic::{FakeIrqSink, IrqEvent};
use crate::os::test_link;

struct SharedBuf(Arc<Mutex<Vec<u8>>>);

impl Write for SharedBuf {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(unix)]
pub(super) fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool, msg: &str) {
    let deadline = Instant::now() + timeout;
    while !pred() {
        assert!(Instant::now() < deadline, "timed out: {msg}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn pl011_tx_output_rx_irq_lifecycle_and_primecell_ids() {
    let irq = Arc::new(FakeIrqSink::new());
    let captured = Arc::new(Mutex::new(Vec::new()));
    let uart = Pl011::with_writer(irq.clone(), Some(Box::new(SharedBuf(captured.clone()))));

    // Verify PrimeCell IDs at 0xFE0..0xFFC.
    for (i, &expected) in PL011_IDS.iter().enumerate() {
        assert_eq!(uart.read(0xfe0 + (i as u64) * 4, 4), u64::from(expected));
    }

    // Initial flags: TXFE | RXFE.
    assert_eq!(uart.read(UARTFR, 4), u64::from(FR_TXFE | FR_RXFE));

    // TX line-buffered output flushes on '\n'.
    for &b in b"UEFI boot ok\n" {
        uart.write(UARTDR, 4, u64::from(b));
    }
    assert_eq!(*captured.lock().unwrap(), b"UEFI boot ok\n");

    // Partial line flushes explicitly via flush().
    for &b in b"partial" {
        uart.write(UARTDR, 4, u64::from(b));
    }
    assert_eq!(*captured.lock().unwrap(), b"UEFI boot ok\n");
    uart.flush();
    assert_eq!(*captured.lock().unwrap(), b"UEFI boot ok\npartial");

    // Enable RXIM only, inject RX bytes, verify SPI 33 assertion and deassertion on drain.
    uart.write(UARTICR, 4, u64::from(INT_MASK_ALL));
    uart.write(UARTIMSC, 4, u64::from(INT_RX));
    assert!(irq.take_events().is_empty());

    uart.inject_rx(b"hi");
    assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: INTID_PL011, level: true }]);
    assert_eq!(uart.read(UARTFR, 4) & u64::from(FR_RXFE), 0);
    assert_eq!(uart.read(UARTMIS, 4), u64::from(INT_RX));

    assert_eq!(uart.read(UARTDR, 4), u64::from(b'h'));
    // One byte still remains in FIFO, so IRQ stays asserted.
    assert!(irq.take_events().is_empty());

    assert_eq!(uart.read(UARTDR, 4), u64::from(b'i'));
    // FIFO drained -> RXFE set and SPI 33 deasserted.
    assert_ne!(uart.read(UARTFR, 4) & u64::from(FR_RXFE), 0);
    assert_eq!(irq.take_events(), vec![IrqEvent::Spi { intid: INTID_PL011, level: false }]);
}

#[test]
fn pl011_writes_to_console_log_file() {
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("console.log");
    let irq = Arc::new(FakeIrqSink::new());
    {
        let uart = Pl011::new(irq, Some(&log_path)).unwrap();
        for &b in b"hello console\n" {
            uart.write(UARTDR, 1, u64::from(b));
        }
    }
    let content = fs::read_to_string(&log_path).unwrap();
    assert_eq!(content, "hello console\n");
}

#[test]
fn a_console_log_keeps_what_the_guest_said_before_it_restarted_within_the_cap() {
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("console.log");
    for line in ["before\n", "after\n", "too much\n"] {
        let uart = Pl011::new_with_cap(Arc::new(FakeIrqSink::new()), Some(&log_path), 16).unwrap();
        for b in line.bytes() {
            uart.write(UARTDR, 1, u64::from(b));
        }
    }
    assert_eq!(fs::read_to_string(&log_path).unwrap(), "before\nafter\ntoo");
}

#[test]
fn t_console_1_pl011_caps_console_log_size_enforces_0600_and_rejects_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("console.log");
    let irq = Arc::new(FakeIrqSink::new());
    let cap: u64 = 4096;
    {
        let uart = Pl011::new_with_cap(irq.clone(), Some(&log_path), cap).unwrap();
        #[cfg(unix)]
        {
            let mode = std::os::unix::fs::MetadataExt::mode(&fs::symlink_metadata(&log_path).unwrap());
            assert_eq!(mode & 0o777, 0o600, "console.log must have 0600 mode");
        }

        // Write 64 KiB (> cap) through UARTDR including newlines and full buffers.
        for i in 0..(cap * 16) {
            let b = if i % 64 == 63 { b'\n' } else { b'A' };
            uart.write(UARTDR, 1, u64::from(b));
        }
        uart.flush();
    }
    let len = fs::metadata(&log_path).unwrap().len();
    assert!(len <= cap, "console.log size {len} exceeded cap {cap}");
    assert_eq!(len, cap);

    // Symlink target must be rejected via O_NOFOLLOW.
    let real_file = dir.path().join("target.txt");
    fs::write(&real_file, b"untouched").unwrap();
    let link_path = dir.path().join("symlink.log");
    if test_link(&real_file, &link_path) {
        assert!(Pl011::new(irq, Some(&link_path)).is_err(), "symlink console.log must be rejected");
    }
    assert_eq!(fs::read(&real_file).unwrap(), b"untouched");
}

#[test]
fn uefi_key_translation_covers_common_boot_and_ascii_keys() {
    assert_eq!(uefi_qcode_to_bytes("spc"), Some(&b" "[..]));
    assert_eq!(uefi_qcode_to_bytes("ret"), Some(&b"\r"[..]));
    assert_eq!(uefi_qcode_to_bytes("esc"), Some(&b"\x1b"[..]));
    assert_eq!(uefi_qcode_to_bytes("tab"), Some(&b"\t"[..]));
    assert_eq!(uefi_qcode_to_bytes("backspace"), Some(&b"\x08"[..]));
    assert_eq!(uefi_qcode_to_bytes("up"), Some(&b"\x1b[A"[..]));
    assert_eq!(uefi_qcode_to_bytes("down"), Some(&b"\x1b[B"[..]));
    assert_eq!(uefi_qcode_to_bytes("right"), Some(&b"\x1b[C"[..]));
    assert_eq!(uefi_qcode_to_bytes("left"), Some(&b"\x1b[D"[..]));
    assert_eq!(uefi_qcode_to_bytes("a"), Some(&b"a"[..]));
    assert_eq!(uefi_qcode_to_bytes("shift"), None);

    assert_eq!(uefi_evdev_to_bytes(57), Some(&b" "[..]));
    assert_eq!(uefi_evdev_to_bytes(28), Some(&b"\r"[..]));
    assert_eq!(uefi_evdev_to_bytes(103), Some(&b"\x1b[A"[..]));
    assert_eq!(uefi_evdev_to_bytes(42), None);
}
