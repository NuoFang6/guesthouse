// SPDX-License-Identifier: GPL-2.0-or-later
//! ARM PrimeCell PL011 UART0 (`0x0900_0000`, GIC SPI 33) with line-buffered
//! `<run_dir>/console.log` capture and host-to-guest RX injection.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::layout::INTID_PL011;
use crate::traits::{IrqSink, MmioDevice};

// Register offsets (PL011 TRM Table 3-1).
const UARTDR: u64 = 0x000;
const UARTRSR_ECR: u64 = 0x004;
const UARTFR: u64 = 0x018;
const UARTILPR: u64 = 0x020;
const UARTIBRD: u64 = 0x024;
const UARTFBRD: u64 = 0x028;
const UARTLCR_H: u64 = 0x02c;
const UARTCR: u64 = 0x030;
const UARTIFLS: u64 = 0x034;
const UARTIMSC: u64 = 0x038;
const UARTRIS: u64 = 0x03c;
const UARTMIS: u64 = 0x040;
const UARTICR: u64 = 0x044;
const UARTDMACR: u64 = 0x048;

// Flag register bits (`UARTFR`).
const FR_RXFE: u32 = 1 << 4;
const FR_TXFF: u32 = 1 << 5;
const FR_RXFF: u32 = 1 << 6;
const FR_TXFE: u32 = 1 << 7;

// Interrupt bits (`UARTIMSC` / `UARTRIS` / `UARTMIS` / `UARTICR`).
const INT_RX: u32 = 1 << 4;
const INT_TX: u32 = 1 << 5;
const INT_RT: u32 = 1 << 6;
const INT_MASK_ALL: u32 = 0x7ff;

/// ARM PrimeCell Peripheral ID (0xFE0..0xFEC) and PrimeCell ID (0xFF0..0xFFC).
const PL011_IDS: [u8; 8] = [0x11, 0x10, 0x14, 0x00, 0x0d, 0xf0, 0x05, 0xb1];

/// Maximum RX FIFO capacity (generous for host serial injection bursts).
const RX_FIFO_CAP: usize = 1024;
/// Flush TX buffer automatically once it reaches this byte count (or on `\n`).
const TX_FLUSH_THRESHOLD: usize = 256;
/// Default upper cap on `<run_dir>/console.log` growth (16 MiB) preventing host disk exhaustion.
pub const DEFAULT_CONSOLE_LOG_MAX_BYTES: u64 = 16 * 1024 * 1024;

struct Pl011Inner {
    rx_fifo: VecDeque<u8>,
    tx_buf: Vec<u8>,
    log_sink: Option<Box<dyn Write + Send>>,
    bytes_written: u64,
    max_log_bytes: u64,
    log_capped: bool,
    rsr: u32,
    ilpr: u32,
    ibrd: u32,
    fbrd: u32,
    lcr_h: u32,
    cr: u32,
    ifls: u32,
    imsc: u32,
    ris: u32,
    dmacr: u32,
    irq_level: bool,
}

impl Pl011Inner {
    fn new(log_sink: Option<Box<dyn Write + Send>>, max_log_bytes: u64) -> Self {
        Self {
            rx_fifo: VecDeque::with_capacity(64),
            tx_buf: Vec::with_capacity(TX_FLUSH_THRESHOLD),
            log_sink,
            bytes_written: 0,
            max_log_bytes,
            log_capped: false,
            rsr: 0,
            ilpr: 0,
            ibrd: 0,
            fbrd: 0,
            lcr_h: 0,
            cr: 0x0300, // TXE | RXE enabled by default on reset
            ifls: 0x12, // 1/2 full TX and RX FIFO trigger levels
            imsc: 0,
            ris: INT_TX, // TX FIFO starts empty
            dmacr: 0,
            irq_level: false,
        }
    }

    fn flags(&self) -> u32 {
        let mut fr = FR_TXFE;
        if self.rx_fifo.is_empty() {
            fr |= FR_RXFE;
        }
        if self.rx_fifo.len() >= RX_FIFO_CAP {
            fr |= FR_RXFF;
        }
        // TX drains immediately, so FR_TXFF is never set.
        let _ = FR_TXFF;
        fr
    }

    fn flush_tx(&mut self) {
        if self.tx_buf.is_empty() {
            return;
        }
        if !self.log_capped
            && let Some(ref mut sink) = self.log_sink
        {
            let remaining = self.max_log_bytes.saturating_sub(self.bytes_written);
            if remaining == 0 {
                self.log_capped = true;
            } else {
                let take = (self.tx_buf.len() as u64).min(remaining) as usize;
                if sink.write_all(&self.tx_buf[..take]).is_ok() {
                    self.bytes_written += take as u64;
                }
                let _ = sink.flush();
                if take < self.tx_buf.len() || self.bytes_written >= self.max_log_bytes {
                    self.log_capped = true;
                }
            }
        }
        self.tx_buf.clear();
    }

    fn update_irq(&mut self, irq_sink: &dyn IrqSink) {
        let level = (self.ris & self.imsc) != 0;
        if level != self.irq_level {
            self.irq_level = level;
            let _ = irq_sink.set_spi(INTID_PL011, level);
        }
    }
}

/// ARM PrimeCell PL011 UART device.
pub struct Pl011 {
    irq_sink: Arc<dyn IrqSink>,
    inner: Mutex<Pl011Inner>,
}

impl Pl011 {
    /// Create a PL011 UART writing guest TX output to an optional log file path capped at
    /// [`DEFAULT_CONSOLE_LOG_MAX_BYTES`] (16 MiB).
    pub fn new(irq_sink: Arc<dyn IrqSink>, console_log: Option<&Path>) -> io::Result<Self> {
        Self::new_with_cap(irq_sink, console_log, DEFAULT_CONSOLE_LOG_MAX_BYTES)
    }

    /// Create a PL011 UART writing guest TX output to an optional log file path capped at
    /// `max_log_bytes` bytes, opened with `0600` permissions and `O_NOFOLLOW | O_CLOEXEC`.
    pub fn new_with_cap(
        irq_sink: Arc<dyn IrqSink>,
        console_log: Option<&Path>,
        max_log_bytes: u64,
    ) -> io::Result<Self> {
        let sink: Option<Box<dyn Write + Send>> = match console_log {
            Some(path) => {
                let file: File = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                    .open(path)?;
                file.set_permissions(Permissions::from_mode(0o600))?;
                Some(Box::new(file))
            }
            None => None,
        };
        Ok(Self::with_writer_and_cap(irq_sink, sink, max_log_bytes))
    }

    /// Create a PL011 UART backed by an arbitrary [`Write`] sink (e.g. for tests).
    pub fn with_writer(irq_sink: Arc<dyn IrqSink>, writer: Option<Box<dyn Write + Send>>) -> Self {
        Self::with_writer_and_cap(irq_sink, writer, DEFAULT_CONSOLE_LOG_MAX_BYTES)
    }

    /// Create a PL011 UART backed by an arbitrary [`Write`] sink capped at `max_log_bytes`.
    pub fn with_writer_and_cap(
        irq_sink: Arc<dyn IrqSink>,
        writer: Option<Box<dyn Write + Send>>,
        max_log_bytes: u64,
    ) -> Self {
        Self { irq_sink, inner: Mutex::new(Pl011Inner::new(writer, max_log_bytes)) }
    }

    /// Inject host bytes into the guest RX FIFO and assert SPI 33 if `RXIM` is unmasked.
    pub fn inject_rx(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let mut st = self.inner.lock().unwrap();
        for &b in bytes {
            if st.rx_fifo.len() < RX_FIFO_CAP {
                st.rx_fifo.push_back(b);
            }
        }
        if !st.rx_fifo.is_empty() {
            st.ris |= INT_RX | INT_RT;
            st.update_irq(self.irq_sink.as_ref());
        }
    }

    /// Flush any buffered guest TX output to the underlying log sink.
    pub fn flush(&self) {
        let mut st = self.inner.lock().unwrap();
        st.flush_tx();
    }
}

impl Drop for Pl011 {
    fn drop(&mut self) {
        if let Ok(mut st) = self.inner.lock() {
            st.flush_tx();
        }
    }
}

impl MmioDevice for Pl011 {
    fn read(&self, offset: u64, _size: usize) -> u64 {
        let mut st = self.inner.lock().unwrap();
        let val: u32 = match offset {
            UARTDR => {
                let byte = st.rx_fifo.pop_front().unwrap_or(0);
                if st.rx_fifo.is_empty() {
                    st.ris &= !(INT_RX | INT_RT);
                    st.update_irq(self.irq_sink.as_ref());
                }
                u32::from(byte)
            }
            UARTRSR_ECR => st.rsr,
            UARTFR => st.flags(),
            UARTILPR => st.ilpr,
            UARTIBRD => st.ibrd,
            UARTFBRD => st.fbrd,
            UARTLCR_H => st.lcr_h,
            UARTCR => st.cr,
            UARTIFLS => st.ifls,
            UARTIMSC => st.imsc,
            UARTRIS => st.ris,
            UARTMIS => st.ris & st.imsc,
            UARTDMACR => st.dmacr,
            0xfe0..=0xffc if offset.is_multiple_of(4) => {
                let idx = ((offset - 0xfe0) >> 2) as usize;
                u32::from(PL011_IDS[idx])
            }
            _ => 0,
        };
        u64::from(val)
    }

    fn write(&self, offset: u64, _size: usize, value: u64) {
        let mut st = self.inner.lock().unwrap();
        let v = value as u32;
        match offset {
            UARTDR => {
                if !st.log_capped {
                    let byte = (v & 0xff) as u8;
                    st.tx_buf.push(byte);
                    if byte == b'\n' || st.tx_buf.len() >= TX_FLUSH_THRESHOLD {
                        st.flush_tx();
                    }
                }
                st.ris |= INT_TX;
                st.update_irq(self.irq_sink.as_ref());
            }
            UARTRSR_ECR => {
                st.rsr = 0;
            }
            UARTILPR => st.ilpr = v & 0xff,
            UARTIBRD => st.ibrd = v & 0xffff,
            UARTFBRD => st.fbrd = v & 0x3f,
            UARTLCR_H => {
                // Flushing RX FIFO when FEN transitions 1 -> 0 matches hardware.
                if (st.lcr_h & 0x10) != 0 && (v & 0x10) == 0 {
                    st.rx_fifo.clear();
                    st.ris &= !(INT_RX | INT_RT);
                }
                st.lcr_h = v & 0xff;
                st.update_irq(self.irq_sink.as_ref());
            }
            UARTCR => st.cr = v & 0xffff,
            UARTIFLS => st.ifls = v & 0x3f,
            UARTIMSC => {
                st.imsc = v & INT_MASK_ALL;
                st.update_irq(self.irq_sink.as_ref());
            }
            UARTICR => {
                st.ris &= !(v & INT_MASK_ALL);
                st.update_irq(self.irq_sink.as_ref());
            }
            UARTDMACR => st.dmacr = v & 0x7,
            _ => {}
        }
    }

    fn name(&self) -> &'static str {
        "pl011"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gic::{FakeIrqSink, IrqEvent};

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
        let content = std::fs::read_to_string(&log_path).unwrap();
        assert_eq!(content, "hello console\n");
    }

    #[test]
    fn t_console_1_pl011_caps_console_log_size_enforces_0600_and_rejects_symlink() {
        use std::os::unix::fs::{MetadataExt, symlink};

        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("console.log");
        let irq = Arc::new(FakeIrqSink::new());
        let cap: u64 = 4096;
        {
            let uart = Pl011::new_with_cap(irq.clone(), Some(&log_path), cap).unwrap();
            let mode = std::fs::symlink_metadata(&log_path).unwrap().mode() & 0o777;
            assert_eq!(mode, 0o600, "console.log must have 0600 mode");

            // Write 64 KiB (> cap) through UARTDR including newlines and full buffers.
            for i in 0..(cap * 16) {
                let b = if i % 64 == 63 { b'\n' } else { b'A' };
                uart.write(UARTDR, 1, u64::from(b));
            }
            uart.flush();
        }
        let len = std::fs::metadata(&log_path).unwrap().len();
        assert!(len <= cap, "console.log size {len} exceeded cap {cap}");
        assert_eq!(len, cap);

        // Symlink target must be rejected via O_NOFOLLOW.
        let real_file = dir.path().join("target.txt");
        std::fs::write(&real_file, b"untouched").unwrap();
        let link_path = dir.path().join("symlink.log");
        symlink(&real_file, &link_path).unwrap();
        assert!(Pl011::new(irq, Some(&link_path)).is_err(), "symlink console.log must be rejected");
        assert_eq!(std::fs::read(&real_file).unwrap(), b"untouched");
    }
}
