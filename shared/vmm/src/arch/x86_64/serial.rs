// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! COM1 16550A. TX drains synchronously into the queue of a capped log and a
//! nonblocking console queue. Only the log's thread waits for the disk, and only
//! the socket thread touches client sockets.

use self::log::ConsoleLog;
use super::layout::GSI_COM1;
use crate::devices::capped_log::CappedLog;
use crate::devices::log_writer::LogWriter;
use crate::devices::pl011::{DEFAULT_CONSOLE_LOG_MAX_BYTES, MAX_CLIENT_TX_BUF};
use crate::os::WakePipe;
use crate::pio::PioDevice;
use crate::traits::IrqChip;
use std::collections::VecDeque;
use std::io;
#[cfg(unix)]
use std::io::ErrorKind;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

mod log;
#[cfg(windows)]
mod pipe;
#[cfg(unix)]
mod socket;

#[cfg(windows)]
pub use pipe::{Com1SerialPipe, SERIAL_PIPE_ENDS};
#[cfg(unix)]
pub(crate) use socket::bind_socket_0600;
#[cfg(unix)]
pub use socket::{BoundCom1SerialSocket, Com1SerialSocket};

const RX_CAP: usize = 64;
const DLAB: u8 = 0x80;
const LOOPBACK: u8 = 0x10;
const IIR_NONE: u8 = 1;
const IIR_TX: u8 = 2;
const IIR_RX: u8 = 4;
const IIR_LINE: u8 = 6;
const IIR_TIMEOUT: u8 = 12;
const IIR_MODEM: u8 = 0;

struct Uart {
    divisor: [u8; 2],
    ier: u8,
    fcr: u8,
    lcr: u8,
    mcr: u8,
    msr: u8,
    scratch: u8,
    rx: VecDeque<u8>,
    /// A socket client has more to say than `rx` had room for.
    rx_blocked: bool,
    overrun: bool,
    rx_deadline: Option<Instant>,
    rx_timeout: bool,
    stopping: bool,
    thr_irq: bool,
    asserted: bool,
    /// Whether a system has taken over from the firmware since the last reset. What the firmware's console shows comes
    /// here too, a boot loader's menu among it.
    system_runs: bool,
    /// Whether a system has written something that can be seen. A guest that restarts has still said it.
    system_said: bool,
    log: Option<ConsoleLog>,
    socket: Option<Arc<SocketHub>>,
}

impl Uart {
    fn power_on_registers(&mut self) {
        self.divisor = [1, 0];
        self.ier = 0;
        self.fcr = 0;
        self.lcr = 0;
        self.mcr = 0;
        self.msr = 0xb0;
        self.scratch = 0;
        self.rx.clear();
        self.overrun = false;
        self.rx_deadline = None;
        self.rx_timeout = false;
        self.thr_irq = false;
        self.system_runs = false;
    }

    fn receive(&mut self, data: &[u8]) {
        let n = data.len().min(RX_CAP - self.rx.len());
        self.rx.extend(&data[..n]);
        self.overrun |= n < data.len();
    }

    fn trigger(&self) -> usize {
        if self.fcr & 1 != 0 { [1, 4, 8, 14][usize::from(self.fcr >> 6)] } else { 1 }
    }

    fn timeout_period(&self) -> Duration {
        // Four characters at 115200 / divisor baud. Count half-bits to
        // represent the 1.5 stop bits used with five-bit characters.
        let data = 5 + u64::from(self.lcr & 3);
        let parity = u64::from(self.lcr & 8 != 0);
        let stop = if self.lcr & 4 == 0 {
            2
        } else if data == 5 {
            3
        } else {
            4
        };
        let half_bits = 2 * (1 + data + parity) + stop;
        let divisor = u64::from(u16::from_le_bytes(self.divisor)).max(1);
        Duration::from_nanos((half_bits * 2 * divisor * 1_000_000_000).div_ceil(115_200))
    }

    fn interrupt(&self) -> u8 {
        if self.ier & 4 != 0 && self.overrun {
            IIR_LINE
        } else if self.ier & 1 != 0 && self.rx.len() >= self.trigger() {
            IIR_RX
        } else if self.ier & 1 != 0 && self.rx_timeout {
            IIR_TIMEOUT
        } else if self.ier & 2 != 0 && self.thr_irq {
            IIR_TX
        } else if self.ier & 8 != 0 && self.msr & 15 != 0 {
            IIR_MODEM
        } else {
            IIR_NONE
        }
    }

    fn update_irq(&mut self, irq: &dyn IrqChip) {
        let level = self.interrupt() != IIR_NONE;
        if level != self.asserted && irq.set_irq_line(GSI_COM1, level).is_ok() {
            self.asserted = level;
        }
    }

    fn transmit(&mut self, byte: u8) {
        if self.mcr & LOOPBACK != 0 {
            self.receive(&[byte]);
            return;
        }
        self.system_said |= self.system_runs && byte.is_ascii_graphic();
        if let Some(log) = &mut self.log {
            log.put(byte);
        }
        if let Some(hub) = &self.socket {
            hub.send(byte);
        }
    }

    fn modem_control(&mut self, value: u8) {
        self.mcr = value & 0x1f;
        let inputs = if self.mcr & LOOPBACK != 0 {
            // RTS -> CTS, DTR -> DSR, OUT1 -> RI, OUT2 -> DCD.
            ((value & 2) << 3) | ((value & 1) << 5) | ((value & 12) << 4)
        } else {
            0xb0 // Attached terminal with CTS, DSR and carrier
        };
        let changed = (inputs ^ self.msr) >> 4;
        let trailing_ri = (self.msr & !inputs & 0x40) >> 4;
        self.msr = inputs | (self.msr & 15) | (changed & 0x0b) | trailing_ri;
    }

    fn read(&mut self, reg: u16) -> u8 {
        match reg {
            0 | 1 if self.lcr & DLAB != 0 => self.divisor[usize::from(reg)],
            0 => self.rx.pop_front().unwrap_or(0),
            1 => self.ier,
            2 => {
                let reason = self.interrupt();
                if reason == IIR_TX {
                    self.thr_irq = false;
                }
                reason | if self.fcr & 1 != 0 { 0xc0 } else { 0 }
            }
            3 => self.lcr,
            4 => self.mcr,
            5 => {
                let overrun = std::mem::take(&mut self.overrun);
                0x60 | (u8::from(overrun) << 1) | u8::from(!self.rx.is_empty())
            }
            6 => {
                let msr = self.msr;
                self.msr &= 0xf0;
                msr
            }
            7 => self.scratch,
            _ => 0xff,
        }
    }

    fn write(&mut self, reg: u16, value: u8, irq: &dyn IrqChip) {
        match reg {
            0 | 1 if self.lcr & DLAB != 0 => self.divisor[usize::from(reg)] = value,
            0 => {
                self.thr_irq = false;
                self.update_irq(irq); // New low-to-high edge when the transmitter drains.
                self.transmit(value);
                self.thr_irq = true;
            }
            1 => {
                if (self.ier ^ value) & 2 != 0 {
                    self.thr_irq = value & 2 != 0;
                }
                self.ier = value & 15;
            }
            2 => {
                if (self.fcr ^ value) & 1 != 0 || value & 2 != 0 {
                    self.rx.clear();
                    self.overrun = false;
                }
                if value & 4 != 0 {
                    self.thr_irq = true;
                }
                self.fcr = value & 0xc9;
            }
            3 => self.lcr = value,
            4 => self.modem_control(value),
            7 => self.scratch = value,
            _ => {}
        }
    }
}

pub struct Com1Serial {
    irq: Arc<dyn IrqChip>,
    uart: Arc<Mutex<Uart>>,
    timer: Mutex<Option<JoinHandle<()>>>,
}

// Below the FIFO threshold an IRQ must arrive even when the guest is halted
// and no socket is attached. Park indefinitely whenever no timeout is armed.
fn rx_timer(uart: Arc<Mutex<Uart>>, irq: Arc<dyn IrqChip>) {
    loop {
        let mut st = uart.lock().unwrap();
        if st.stopping {
            return;
        }
        if let Some(deadline) = st.rx_deadline {
            let delay = deadline.saturating_duration_since(Instant::now());
            if !delay.is_zero() {
                drop(st);
                thread::park_timeout(delay);
                continue;
            }
            st.rx_deadline = None;
            st.rx_timeout = true;
            st.update_irq(&*irq);
        }
        drop(st);
        thread::park();
    }
}

impl Com1Serial {
    pub fn new(irq: Arc<dyn IrqChip>, console_log: Option<&Path>) -> io::Result<Self> {
        Self::new_with_cap(irq, console_log, DEFAULT_CONSOLE_LOG_MAX_BYTES)
    }

    pub fn new_with_cap(
        irq: Arc<dyn IrqChip>,
        console_log: Option<&Path>,
        max_log_bytes: u64,
    ) -> io::Result<Self> {
        let serial = Self::new_unstarted_with_cap(irq, console_log, max_log_bytes)?;
        serial.start_threads()?;
        Ok(serial)
    }

    /// Create a COM1 UART opening `console_log` without spawning the `com1-rx` and `console-log`
    /// background threads yet (so single-threaded Linux confinement can be entered before spawning threads).
    pub fn new_unstarted(irq: Arc<dyn IrqChip>, console_log: Option<&Path>) -> io::Result<Self> {
        Self::new_unstarted_with_cap(irq, console_log, DEFAULT_CONSOLE_LOG_MAX_BYTES)
    }

    /// Like [`Self::new_unstarted`] with an explicit console-log byte cap.
    pub fn new_unstarted_with_cap(
        irq: Arc<dyn IrqChip>,
        console_log: Option<&Path>,
        max_log_bytes: u64,
    ) -> io::Result<Self> {
        let log = console_log.map(|path| CappedLog::start(path, max_log_bytes)).transpose()?;
        let uart = Arc::new(Mutex::new(Uart {
            divisor: [1, 0],
            ier: 0,
            fcr: 0,
            lcr: 0,
            mcr: 0,
            msr: 0xb0,
            scratch: 0,
            rx: VecDeque::with_capacity(RX_CAP),
            rx_blocked: false,
            overrun: false,
            rx_deadline: None,
            rx_timeout: false,
            stopping: false,
            thr_irq: false,
            asserted: false,
            system_runs: false,
            system_said: false,
            log: log.map(|log| ConsoleLog::new(LogWriter::new(log))),
            socket: None,
        }));
        Ok(Self { irq, uart, timer: Mutex::new(None) })
    }

    /// Spawn the thread that writes the log and the quiescent `com1-rx` FIFO timeout thread if they have
    /// not been started yet.
    pub fn start_threads(&self) -> io::Result<()> {
        let log = self.log_writer();
        if let Some(log) = log {
            log.start()?;
        }
        let mut slot = self.timer.lock().unwrap();
        if slot.is_some() {
            return Ok(());
        }
        let timer_uart = self.uart.clone();
        let timer_irq = self.irq.clone();
        let timer =
            thread::Builder::new().name("com1-rx".into()).spawn(move || rx_timer(timer_uart, timer_irq))?;
        *slot = Some(timer);
        Ok(())
    }

    /// How much a socket client may send. After an answer of 0 the socket's thread is woken once the
    /// guest has read half of the buffer.
    fn rx_room(&self) -> usize {
        let mut st = self.uart.lock().unwrap();
        let room = RX_CAP - st.rx.len();
        // Only the guest's read takes it back: with room again, another client may still wait for that.
        st.rx_blocked |= room == 0;
        room
    }

    fn update(&self, st: &mut Uart, old_len: usize) {
        if st.rx_blocked && st.rx.len() <= RX_CAP / 2 {
            st.rx_blocked = false;
            if let Some(hub) = &st.socket {
                hub.wake.wake();
            }
        }
        let old_deadline = st.rx_deadline;
        if st.ier & 1 == 0 || !(1..st.trigger()).contains(&st.rx.len()) {
            st.rx_deadline = None;
            st.rx_timeout = false;
        } else if st.rx.len() != old_len || (!st.rx_timeout && st.rx_deadline.is_none()) {
            st.rx_timeout = false;
            st.rx_deadline = Some(Instant::now() + st.timeout_period());
        }
        if old_deadline != st.rx_deadline
            && let Some(timer) = self.timer.lock().unwrap().as_ref()
        {
            timer.thread().unpark();
        }
        st.update_irq(&*self.irq);
    }

    pub fn inject_rx(&self, bytes: &[u8]) {
        let mut st = self.uart.lock().unwrap();
        if st.mcr & LOOPBACK == 0 {
            let old_len = st.rx.len();
            st.receive(bytes);
            self.update(&mut st, old_len);
        }
    }

    /// The guest's system has taken over from the firmware, which writes nothing more until the guest restarts.
    pub fn system_has_started(&self) {
        self.uart.lock().unwrap().system_runs = true;
    }

    /// Whether the guest's system has written something that can be seen, since the VMM started. Nothing does it
    /// before [`Self::system_has_started`].
    pub fn system_said(&self) -> bool {
        self.uart.lock().unwrap().system_said
    }

    pub fn rx_pending(&self) -> usize {
        self.uart.lock().unwrap().rx.len()
    }

    /// Leaves each line out of the console log from where it has `text`, which is on one line. Attached clients
    /// still get all of it. With no text, nothing is left out.
    pub fn leave_out_of_log(&self, text: &str) {
        if let Some(log) = self.uart.lock().unwrap().log.as_mut() {
            log.leave_out(text.as_bytes());
        }
    }

    /// To wait for it without the UART's lock, as a processor may want that meanwhile.
    fn log_writer(&self) -> Option<Arc<LogWriter<CappedLog>>> {
        self.uart.lock().unwrap().log.as_ref().map(ConsoleLog::writer)
    }

    pub fn flush(&self) {
        if self.log_writer().is_some_and(|log| !log.flush()) {
            eprintln!("guesthouse-vmm: the end of the console log could not be written");
        }
    }
}

impl Drop for Com1Serial {
    fn drop(&mut self) {
        self.uart.lock().unwrap().stopping = true;
        if let Some(timer) = self.timer.lock().unwrap().take() {
            timer.thread().unpark();
            let _ = timer.join();
        }
    }
}

impl PioDevice for Com1Serial {
    fn pio_read(&self, offset: u16, size: usize) -> u32 {
        if size != 1 {
            return u32::MAX;
        }
        let mut st = self.uart.lock().unwrap();
        let old_len = st.rx.len();
        let byte = st.read(offset);
        self.update(&mut st, old_len);
        u32::from(byte)
    }

    fn pio_write(&self, offset: u16, size: usize, value: u32) {
        if size != 1 {
            return;
        }
        let mut st = self.uart.lock().unwrap();
        let old_len = st.rx.len();
        st.write(offset, value as u8, &*self.irq);
        self.update(&mut st, old_len);
    }

    // The console log and attached clients belong to the host and stay.
    fn reset(&self) {
        let mut st = self.uart.lock().unwrap();
        let old_len = st.rx.len();
        st.power_on_registers();
        if let Some(log) = &mut st.log {
            log.guest_reset();
        }
        // Also wakes a client that waits for the old guest to make room.
        self.update(&mut st, old_len);
    }

    fn name(&self) -> &'static str {
        "com1"
    }
}

struct SocketHub {
    clients: AtomicUsize,
    stopped: AtomicBool,
    pending: Mutex<VecDeque<u8>>,
    wake: WakePipe,
}

impl SocketHub {
    fn send(&self, byte: u8) {
        if self.clients.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut pending = self.pending.lock().unwrap();
        if pending.len() == MAX_CLIENT_TX_BUF {
            pending.pop_front();
        }
        pending.push_back(byte);
        self.wake.wake();
    }
}
