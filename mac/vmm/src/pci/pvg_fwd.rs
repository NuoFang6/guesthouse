// SPDX-License-Identifier: GPL-2.0-or-later
//! Native Rust `pvg-fwd` PCIe graphics & Kosmodrom transport device (`00:10.0`) speaking the
//! exact 32-byte wire protocol of `guesthouse-pvg-host`, `pvg.ko`, and `kosmfb.rom`.

use std::io::{self, Read, Write};
use std::mem;
use std::net::Shutdown;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::layout::{HOST_PAGE_SIZE, INTID_PCIE_INTA, IPA_BITS};
use crate::mem::GuestMemory;
use crate::pci::bus::{BarDef, BarKind, PCI_COMMAND_INTX_DISABLE, PciBdf, PciDevice};
use crate::pci::msi::{MSI_CAP_SIZE, MsiState};
use crate::traits::{IrqSink, Stage2Mapper};

// ---------------------------------------------------------------------------
// PCI Identity, Capability Offsets, and BAR Layout (matching hw/display/pvg-fwd.c)
// ---------------------------------------------------------------------------

/// Default Apple PVG PCI vendor/device IDs (`kosm_only = false`).
pub const PVG_FWD_VENDOR_ID: u16 = 0x106b;
pub const PVG_FWD_DEVICE_ID: u16 = 0xeeee;

/// Kosmodrom-only PCI vendor/device IDs (`kosm_only = true`, matching `kosmfb.h` and `pvg.ko`).
pub const PVG_FWD_KOSM_VENDOR_ID: u16 = 0x1af4;
pub const PVG_FWD_KOSM_DEVICE_ID: u16 = 0x10f1;

/// PCI Class `0x038000` (`PCI_CLASS_DISPLAY_OTHER`).
const PCI_CLASS_DISPLAY_OTHER: u32 = 0x03_80_00;
const PCI_STATUS_CAP_LIST: u16 = 1 << 4;
const MSI_CAP_OFFSET: u16 = 0x40;

pub const PVG_FWD_BAR_DEVICE: u8 = 0;
pub const PVG_FWD_BAR_MAPPER: u8 = 2;
pub const PVG_FWD_BAR_HOSTMEM: u8 = 2;
pub const PVG_FWD_BAR_KOSM: u8 = 4;

pub const PVG_FWD_VECTORS: u32 = 2;
pub const PVG_FWD_KOSM_VECTORS: u32 = 4;
pub const PVG_FWD_KOSM_VECTOR: u32 = 2;

const PVG_FWD_MOST_BAR_BYTES: u64 = 16 * 1024 * 1024;
pub const PVG_FWD_KOSM_PAGE: u64 = 16 * 1024;
pub const PVG_FWD_KOSM_BAR_SIZE: u64 = 2 * PVG_FWD_KOSM_PAGE;

pub const PVG_FWD_HOSTMEM_MIN: u64 = 256 * 1024 * 1024;
pub const PVG_FWD_HOSTMEM_MAX: u64 = 16 * 1024 * 1024 * 1024;
pub const PVG_FWD_HOSTMEM_DISCARD_MAX: u64 = 64 * 1024 * 1024;

// READY.c capability flags.
pub const PVG_FWD_KOSM_READY_BIT: u64 = 1;
pub const PVG_FWD_KOSM_ONLY_BIT: u64 = 2;
pub const PVG_FWD_KOSM_HOSTMEM_BIT: u64 = 4;

// BAR 4 Page 1 Kosmodrom register offsets (relative to Page 1 base 0x4000).
pub const PVG_FWD_KOSM_ID: u64 = 0x00;
pub const PVG_FWD_KOSM_KBLOCK: u64 = 0x08;
pub const PVG_FWD_KOSM_KBLOCK_SIZE: u64 = 0x10;
pub const PVG_FWD_KOSM_DEVPAGE: u64 = 0x18;
pub const PVG_FWD_KOSM_SETUP: u64 = 0x20;
pub const PVG_FWD_KOSM_STATUS: u64 = 0x28;
pub const PVG_FWD_KOSM_HOSTMEM_SIZE: u64 = 0x30;
pub const PVG_FWD_KOSM_DISCARD_OFF: u64 = 0x38;
pub const PVG_FWD_KOSM_DISCARD_LEN: u64 = 0x40;
const PVG_FWD_KOSM_REGS: usize = 0x48 / 8;

pub const PVG_FWD_KOSM_ID_VALUE: u32 = 0x424b_4b52; // "RKKB"
pub const PVG_FWD_KOSM_STATUS_READY: u32 = 1;
pub const PVG_FWD_KOSM_STATUS_SET: u32 = 2;
pub const PVG_FWD_KOSM_STATUS_GONE: u32 = 4;
const PVG_FWD_KOSM_HELPER_STATE_OFF: u64 = 12;
const PVG_FWD_KOSM_HELPER_GONE: u32 = 2;

// BAR 4 Page 1 Early Framebuffer registers (0x4100..0x4120 in BAR 4, matching kosmfb.h).
pub const PVG_FWD_KOSM_FB: u64 = 0x100;
pub const PVG_FWD_KOSM_FB_ON: u64 = 0x100;
pub const PVG_FWD_KOSM_FB_COUNT: u64 = 0x104;
pub const PVG_FWD_KOSM_FB_SELECT: u64 = 0x108;
pub const PVG_FWD_KOSM_FB_SIZE: u64 = 0x10c;
pub const PVG_FWD_KOSM_FB_PAGE: u64 = 0x110;
pub const PVG_FWD_KOSM_FB_LENGTH: u64 = 0x114;
pub const PVG_FWD_KOSM_FB_DEPTH: u64 = 0x118;
pub const PVG_FWD_KOSM_FB_MODE: u64 = 0x11c;
pub const PVG_FWD_KOSM_FB_END: u64 = 0x120;
pub const PVG_FWD_KOSM_FB_NONE: u32 = 0xffff_ffff;

// ---------------------------------------------------------------------------
// Wire Protocol (`PvgFwdMessage`, 32 bytes little-endian)
// ---------------------------------------------------------------------------

pub const PVG_FWD_PROTOCOL: u32 = 1;
pub const PVG_FWD_MESSAGE_BYTES: usize = 32;

// Messages sent to `guesthouse-pvg-host`.
pub const PVG_FWD_HELLO: u32 = 1;
pub const PVG_FWD_RANGE: u32 = 2;
pub const PVG_FWD_READ: u32 = 3;
pub const PVG_FWD_WRITE: u32 = 4;
pub const PVG_FWD_RESET: u32 = 5;
pub const PVG_FWD_DOORBELL: u32 = 6;
pub const PVG_FWD_SETUP_KOSM: u32 = 7;
pub const PVG_FWD_CLOCK: u32 = 8;
pub const PVG_FWD_EARLY_FB: u32 = 9;
pub const PVG_FWD_HOSTMEM: u32 = 10;
pub const PVG_FWD_HOSTMEM_GPA: u32 = 11;

// Messages received from `guesthouse-pvg-host`.
pub const PVG_FWD_REPLY: u32 = 0x80;
pub const PVG_FWD_INTERRUPT: u32 = 0x81;
pub const PVG_FWD_READY: u32 = 0x82;

/// Callback returning the current wrapping vtimer offset (`host_counter - guest_cntvct`).
pub type ClockOffsetFn = Arc<dyn Fn() -> u64 + Send + Sync>;

/// Fixed 32-byte wire frame exchanged with `guesthouse-pvg-host` over `host.sock`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct PvgFwdMessage {
    pub kind: u32,
    pub arg: u32,
    pub a: u64,
    pub b: u64,
    pub c: u64,
}

impl PvgFwdMessage {
    #[inline]
    pub fn to_wire(self) -> [u8; PVG_FWD_MESSAGE_BYTES] {
        let mut buf = [0u8; PVG_FWD_MESSAGE_BYTES];
        buf[0..4].copy_from_slice(&self.kind.to_le_bytes());
        buf[4..8].copy_from_slice(&self.arg.to_le_bytes());
        buf[8..16].copy_from_slice(&self.a.to_le_bytes());
        buf[16..24].copy_from_slice(&self.b.to_le_bytes());
        buf[24..32].copy_from_slice(&self.c.to_le_bytes());
        buf
    }

    #[inline]
    pub fn from_wire(buf: &[u8; PVG_FWD_MESSAGE_BYTES]) -> Self {
        Self {
            kind: u32::from_le_bytes(buf[0..4].try_into().unwrap()),
            arg: u32::from_le_bytes(buf[4..8].try_into().unwrap()),
            a: u64::from_le_bytes(buf[8..16].try_into().unwrap()),
            b: u64::from_le_bytes(buf[16..24].try_into().unwrap()),
            c: u64::from_le_bytes(buf[24..32].try_into().unwrap()),
        }
    }
}

/// Configuration for constructing a [`PvgFwdPci`] device.
#[derive(Clone, Debug)]
pub struct PvgFwdConfig {
    /// PCI Bus/Device/Function address (defaults to `00:10.0`).
    pub bdf: PciBdf,
    /// Path to `guesthouse-pvg-host`'s Unix socket (`<run_dir>/host.sock`).
    pub socket_path: PathBuf,
    /// When `true`, exposes Kosmodrom alone (`1af4:10f1`, BAR 4 + optional BAR 2 hostmem + early FB).
    pub kosm_only: bool,
    /// Optional BAR 2 host-backed shared memory size in bytes (`0` or power of 2 in `256 MiB..=16 GiB`).
    pub hostmem_size: u64,
    /// Optional path to PCI Option ROM (`kosmfb.rom`) exposed via Expansion ROM BAR `0x30`.
    pub rom_path: Option<PathBuf>,
    /// Optional pre-loaded Option ROM bytes (takes precedence over `rom_path` if set).
    pub rom_bytes: Option<Vec<u8>>,
    /// Maximum time to wait with retry/backoff while `guesthouse-pvg-host` binds `socket_path`.
    pub connect_timeout: Duration,
    /// Maximum HVF IPA width in bits (hostmem BAR 2 requires `>= 40`).
    pub max_ipa_bits: u32,
}

impl PvgFwdConfig {
    /// Default Kosmodrom-only configuration at `00:10.0` pointing at `socket_path`.
    pub fn kosm_only(socket_path: PathBuf) -> Self {
        Self {
            bdf: PciBdf::new(0, 0x10, 0),
            socket_path,
            kosm_only: true,
            hostmem_size: 0,
            rom_path: None,
            rom_bytes: None,
            connect_timeout: Duration::from_secs(5),
            max_ipa_bits: IPA_BITS,
        }
    }
}

// ---------------------------------------------------------------------------
// Unix Socket & Doorbell Pipe Primitives
// ---------------------------------------------------------------------------

fn set_nosigpipe_socket(stream: &UnixStream) {
    #[cfg(target_os = "macos")]
    {
        let on: libc::c_int = 1;
        // SAFETY: valid socket fd and initialized `c_int` option value.
        unsafe {
            libc::setsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&raw const on).cast(),
                mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = stream;
}

fn send_msg_raw(stream: &UnixStream, msg: PvgFwdMessage, fd: Option<BorrowedFd<'_>>) -> io::Result<()> {
    let wire = msg.to_wire();
    if let Some(fd) = fd {
        // SAFETY: `CMSG_SPACE` is a pure size calculation on a constant.
        let room = unsafe { libc::CMSG_SPACE(mem::size_of::<libc::c_int>() as u32) } as usize;
        let mut control = [0u64; 8];
        debug_assert!(room <= mem::size_of_val(&control));

        let mut iov = libc::iovec {
            iov_base: wire.as_ptr().cast_mut().cast(),
            iov_len: PVG_FWD_MESSAGE_BYTES,
        };
        // SAFETY: zero-initialized `msghdr` populated with valid iov and control buffer below.
        let mut header: libc::msghdr = unsafe { mem::zeroed() };
        header.msg_iov = &raw mut iov;
        header.msg_iovlen = 1;
        header.msg_control = control.as_mut_ptr().cast();
        header.msg_controllen = room as _;

        // SAFETY: `control` is 8-byte aligned with room >= CMSG_SPACE(sizeof(c_int)).
        unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&raw const header);
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(mem::size_of::<libc::c_int>() as u32) as _;
            ptr::write_unaligned(libc::CMSG_DATA(cmsg).cast::<libc::c_int>(), fd.as_raw_fd());
        }

        let sent = loop {
            // SAFETY: `header` references live `wire` and `control` buffers for the duration of the call.
            let n = unsafe { libc::sendmsg(stream.as_raw_fd(), &raw const header, 0) };
            if n >= 0 {
                break n as usize;
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        };
        if sent == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "sendmsg wrote 0 bytes"));
        }
        if sent < PVG_FWD_MESSAGE_BYTES {
            (&*stream).write_all(&wire[sent..])?;
        }
        Ok(())
    } else {
        (&*stream).write_all(&wire)
    }
}

fn recv_msg_exact(stream: &mut UnixStream) -> io::Result<PvgFwdMessage> {
    let mut buf = [0u8; PVG_FWD_MESSAGE_BYTES];
    stream.read_exact(&mut buf)?;
    Ok(PvgFwdMessage::from_wire(&buf))
}

fn create_doorbell_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` is a valid 2-element output buffer for `pipe`.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `pipe` succeeded and returned two newly opened file descriptors.
    let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    // SAFETY: as above.
    let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };

    for raw in [read_fd.as_raw_fd(), write_fd.as_raw_fd()] {
        // SAFETY: setting FD_CLOEXEC and O_NONBLOCK on our newly created pipe descriptors.
        unsafe {
            if libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) != 0 {
                return Err(io::Error::last_os_error());
            }
            let flags = libc::fcntl(raw, libc::F_GETFL, 0);
            if flags < 0 || libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: Darwin `F_SETNOSIGPIPE` prevents SIGPIPE if `pvg-host` closes the read end.
        unsafe {
            let _ = libc::fcntl(write_fd.as_raw_fd(), libc::F_SETNOSIGPIPE, 1 as libc::c_int);
        }
    }
    Ok((read_fd, write_fd))
}

#[inline]
fn ring_doorbell_fd(fd: RawFd) {
    let byte = 1u8;
    // SAFETY: non-blocking 1-byte write to a valid pipe write end with F_SETNOSIGPIPE set.
    let _ = unsafe { libc::write(fd, (&raw const byte).cast(), 1) };
}

// ---------------------------------------------------------------------------
// Internal State Shared Between PCI Handlers & Background `pvg-fwd-rx` Thread
// ---------------------------------------------------------------------------

struct ReplyState {
    have_reply: bool,
    reply: u64,
    gone: bool,
}

struct PvgFwdShared {
    kosm: bool,
    intx_intid: u32,
    intx_disabled: AtomicBool,
    gone: AtomicBool,
    shutting_down: AtomicBool,
    kosm_set: AtomicBool,
    devpage_gpa: AtomicU64,
    msi: Arc<MsiState>,
    irq_sink: Arc<dyn IrqSink>,
    mem: Arc<GuestMemory>,
    reply_lock: Mutex<ReplyState>,
    reply_cv: Condvar,
}

impl PvgFwdShared {
    fn mark_lost(&self) {
        let first = !self.gone.swap(true, Ordering::AcqRel);
        if first && !self.shutting_down.load(Ordering::Acquire) && self.kosm {
            let page = self.devpage_gpa.load(Ordering::Acquire);
            if page != 0 && self.kosm_set.load(Ordering::Acquire) {
                let _ = self
                    .mem
                    .write_u32_le(page.wrapping_add(PVG_FWD_KOSM_HELPER_STATE_OFF), PVG_FWD_KOSM_HELPER_GONE);
            }
            self.raise_interrupt(PVG_FWD_KOSM_VECTOR);
        }
        let mut st = self.reply_lock.lock().unwrap();
        st.gone = true;
        self.reply_cv.notify_all();
    }

    #[inline]
    fn raise_interrupt(&self, vector: u32) {
        if !self.msi.raise(vector, self.irq_sink.as_ref())
            && !self.intx_disabled.load(Ordering::Acquire)
        {
            let _ = self.irq_sink.pulse_spi(self.intx_intid);
        }
    }
}

struct PvgFwdRegs {
    kosm_reg: [u64; PVG_FWD_KOSM_REGS],
    kosm_status: u32,
    fb_mode: u32,
    fb_on: u32,
    fb_select: u32,
    fb_page: u32,
    fb_length: u32,
    fb_depth: u32,
    fb_shown: bool,
    hostmem_gpa: u64,
    mapped_bar2_ipa: Option<u64>,
}

/// Native Rust `pvg-fwd` PCIe device (`00:10.0`) bridging guest Kosmodrom / PVG registers,
/// BAR 2 shared hostmem, early UEFI GOP framebuffer, and `kosmfb.rom` to `guesthouse-pvg-host`.
pub struct PvgFwdPci {
    bdf: PciBdf,
    kosm_only: bool,
    header: [u8; 64],
    bars: Vec<BarDef>,
    rom: Vec<u8>,
    rom_size: u32,
    tx: Mutex<UnixStream>,
    rpc_lock: Mutex<()>,
    doorbell_write: Option<OwnedFd>,
    hostmem: Option<GuestMemory>,
    hostmem_size: u64,
    stage2: Arc<dyn Stage2Mapper>,
    clock_offset: ClockOffsetFn,
    regs: Mutex<PvgFwdRegs>,
    shared: Arc<PvgFwdShared>,
    reader: Mutex<Option<JoinHandle<()>>>,
    defer_socket_close: AtomicBool,
}

impl PvgFwdPci {
    /// Connect to `guesthouse-pvg-host` at `config.socket_path` (with short retry/backoff while
    /// the helper starts up) and complete the initial `HELLO` / `RANGE` / `READY` / `DOORBELL` /
    /// `HOSTMEM` / `CLOCK` handshake.
    pub fn connect(
        config: PvgFwdConfig,
        mem: Arc<GuestMemory>,
        irq_sink: Arc<dyn IrqSink>,
        stage2: Arc<dyn Stage2Mapper>,
        clock_offset: ClockOffsetFn,
    ) -> io::Result<Self> {
        let start = Instant::now();
        let stream = loop {
            match UnixStream::connect(&config.socket_path) {
                Ok(s) => break s,
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) && start.elapsed() < config.connect_timeout =>
                {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(err) => return Err(err),
            }
        };
        Self::from_stream(stream, config, mem, irq_sink, stage2, clock_offset)
    }

    /// Perform the `pvg-fwd` protocol handshake over an already-connected [`UnixStream`]
    /// (also used by unit tests with `UnixStream::pair()`).
    pub fn from_stream(
        mut stream: UnixStream,
        config: PvgFwdConfig,
        mem: Arc<GuestMemory>,
        irq_sink: Arc<dyn IrqSink>,
        stage2: Arc<dyn Stage2Mapper>,
        clock_offset: ClockOffsetFn,
    ) -> io::Result<Self> {
        let mut hostmem_size = config.hostmem_size;
        if hostmem_size != 0 {
            if !config.kosm_only {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "pvg-fwd: hostmem_size requires kosm_only",
                ));
            }
            if !hostmem_size.is_power_of_two()
                || !(PVG_FWD_HOSTMEM_MIN..=PVG_FWD_HOSTMEM_MAX).contains(&hostmem_size)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "pvg-fwd: hostmem_size 0x{hostmem_size:x} must be a power of 2 in 256 MiB..=16 GiB"
                    ),
                ));
            }
        }

        let rom = match (&config.rom_bytes, &config.rom_path) {
            (Some(bytes), _) => bytes.clone(),
            (None, Some(path)) => std::fs::read(path)?,
            (None, None) => Vec::new(),
        };
        let rom_size = if rom.is_empty() {
            0
        } else {
            let rounded = rom.len().max(4096).next_power_of_two();
            u32::try_from(rounded).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "pvg-fwd: Option ROM too large")
            })?
        };

        set_nosigpipe_socket(&stream);

        // 1. HELLO (protocol 1, 1 guest RAM range).
        send_msg_raw(
            &stream,
            PvgFwdMessage {
                kind: PVG_FWD_HELLO,
                arg: PVG_FWD_PROTOCOL,
                a: 1,
                b: 0,
                c: 0,
            },
            None,
        )?;

        // 2. RANGE (Guest RAM GPA, size, file offset 0 + SCM_RIGHTS fd).
        send_msg_raw(
            &stream,
            PvgFwdMessage {
                kind: PVG_FWD_RANGE,
                arg: 0,
                a: mem.base_ipa(),
                b: mem.size() as u64,
                c: 0,
            },
            Some(mem.fd()),
        )?;

        // 3. Receive READY from `guesthouse-pvg-host`.
        let ready = recv_msg_exact(&mut stream)?;
        if ready.kind != PVG_FWD_READY {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("pvg-fwd: expected READY (0x82), got 0x{:x}", ready.kind),
            ));
        }

        let mut fb_mode = 0u32;
        if (ready.c & PVG_FWD_KOSM_ONLY_BIT) != 0 {
            if !config.kosm_only || (ready.c & PVG_FWD_KOSM_READY_BIT) == 0 || ready.b != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "pvg-fwd: graphics process offers Kosmodrom alone, incompatible with device config",
                ));
            }
            let width = (ready.a & 0xffff_ffff) as u32;
            let height = (ready.a >> 32) as u32;
            if width > 0 && height > 0 && width <= 16384 && height <= 16384 {
                fb_mode = (height << 16) | width;
            }
        } else {
            if config.kosm_only {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "pvg-fwd: kosm_only=true, but graphics process was not started with --kosm-only",
                ));
            }
            if !ready.a.is_power_of_two()
                || ready.a < 4096
                || ready.a > PVG_FWD_MOST_BAR_BYTES
                || !ready.b.is_power_of_two()
                || ready.b < 4096
                || ready.b > PVG_FWD_MOST_BAR_BYTES
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("pvg-fwd: invalid READY BAR sizes (0x{:x}, 0x{:x})", ready.a, ready.b),
                ));
            }
        }

        // Gate BAR 2 hostmem against READY flag and host HVF IPA width (patch 0029).
        if hostmem_size != 0 {
            if (ready.c & PVG_FWD_KOSM_HOSTMEM_BIT) == 0 {
                eprintln!("pvg-fwd: disabling hostmem_size (graphics process does not support hostmem)");
                hostmem_size = 0;
            } else if config.max_ipa_bits < 40 {
                eprintln!(
                    "pvg-fwd: disabling hostmem_size (host HVF max IPA size {} < 40 bits)",
                    config.max_ipa_bits
                );
                hostmem_size = 0;
            }
        }

        let mut bars = Vec::with_capacity(3);
        if !config.kosm_only {
            bars.push(BarDef { index: PVG_FWD_BAR_DEVICE, size: ready.a, kind: BarKind::Mem32 });
            bars.push(BarDef { index: PVG_FWD_BAR_MAPPER, size: ready.b, kind: BarKind::Mem32 });
        }

        let mut kosm = false;
        let mut kosm_status = 0u32;
        let mut vectors = PVG_FWD_VECTORS;
        let mut doorbell_write = None;
        let mut hostmem = None;

        if (ready.c & PVG_FWD_KOSM_READY_BIT) != 0 {
            // 4. Send DOORBELL pipe read end to `guesthouse-pvg-host`.
            let (db_read, db_write) = create_doorbell_pipe()?;
            send_msg_raw(
                &stream,
                PvgFwdMessage { kind: PVG_FWD_DOORBELL, ..Default::default() },
                Some(std::os::fd::AsFd::as_fd(&db_read)),
            )?;
            drop(db_read);
            doorbell_write = Some(db_write);

            // 5. Optionally allocate BAR 2 shared hostmem and send HOSTMEM fd.
            if hostmem_size != 0 {
                let hm_size = usize::try_from(hostmem_size).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "pvg-fwd: hostmem_size overflows usize")
                })?;
                let hm = GuestMemory::new_shm(0, hm_size)?;
                send_msg_raw(
                    &stream,
                    PvgFwdMessage { kind: PVG_FWD_HOSTMEM, a: hostmem_size, ..Default::default() },
                    Some(hm.fd()),
                )?;
                bars.push(BarDef {
                    index: PVG_FWD_BAR_HOSTMEM,
                    size: hostmem_size,
                    kind: BarKind::Mem64 { prefetchable: true },
                });
                hostmem = Some(hm);
            }

            // 6. Send initial CLOCK offset at startup.
            let initial_clock = clock_offset();
            send_msg_raw(
                &stream,
                PvgFwdMessage { kind: PVG_FWD_CLOCK, a: initial_clock, ..Default::default() },
                None,
            )?;

            bars.push(BarDef {
                index: PVG_FWD_BAR_KOSM,
                size: PVG_FWD_KOSM_BAR_SIZE,
                kind: BarKind::Mem64 { prefetchable: false },
            });
            kosm = true;
            kosm_status = PVG_FWD_KOSM_STATUS_READY;
            vectors = PVG_FWD_KOSM_VECTORS;
        }

        // Standard PCI Type 0 header.
        let (vendor_id, device_id) = if config.kosm_only {
            (PVG_FWD_KOSM_VENDOR_ID, PVG_FWD_KOSM_DEVICE_ID)
        } else {
            (PVG_FWD_VENDOR_ID, PVG_FWD_DEVICE_ID)
        };
        let intx_intid = INTID_PCIE_INTA + (u32::from(config.bdf.dev) % 4);
        let mut header = [0u8; 64];
        header[0x00..0x02].copy_from_slice(&vendor_id.to_le_bytes());
        header[0x02..0x04].copy_from_slice(&device_id.to_le_bytes());
        header[0x06..0x08].copy_from_slice(&PCI_STATUS_CAP_LIST.to_le_bytes());
        header[0x08] = 0x00; // rev
        header[0x09] = (PCI_CLASS_DISPLAY_OTHER & 0xff) as u8;
        header[0x0a] = ((PCI_CLASS_DISPLAY_OTHER >> 8) & 0xff) as u8;
        header[0x0b] = ((PCI_CLASS_DISPLAY_OTHER >> 16) & 0xff) as u8;
        header[0x0e] = 0x00; // header type 0 (PciBus sets bit 7 when 00:10.1 is attached)
        header[0x34] = MSI_CAP_OFFSET as u8;
        header[0x3c] = intx_intid as u8;
        header[0x3d] = 0x01; // INTA#

        let msi = Arc::new(MsiState::new(vectors));
        let shared = Arc::new(PvgFwdShared {
            kosm,
            intx_intid,
            intx_disabled: AtomicBool::new(false),
            gone: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            kosm_set: AtomicBool::new(false),
            devpage_gpa: AtomicU64::new(0),
            msi,
            irq_sink,
            mem,
            reply_lock: Mutex::new(ReplyState { have_reply: false, reply: 0, gone: false }),
            reply_cv: Condvar::new(),
        });

        let mut rx_stream = stream.try_clone()?;
        let rx_shared = Arc::clone(&shared);
        let reader = thread::Builder::new()
            .name("pvg-fwd-rx".to_string())
            .spawn(move || pvg_fwd_reader_loop(&mut rx_stream, &rx_shared))?;

        Ok(Self {
            bdf: config.bdf,
            kosm_only: config.kosm_only,
            header,
            bars,
            rom,
            rom_size,
            tx: Mutex::new(stream),
            rpc_lock: Mutex::new(()),
            doorbell_write,
            hostmem,
            hostmem_size,
            stage2,
            clock_offset,
            regs: Mutex::new(PvgFwdRegs {
                kosm_reg: [0; PVG_FWD_KOSM_REGS],
                kosm_status,
                fb_mode,
                fb_on: 0,
                fb_select: 0,
                fb_page: 0,
                fb_length: 0,
                fb_depth: 0,
                fb_shown: false,
                hostmem_gpa: 0,
                mapped_bar2_ipa: None,
            }),
            shared,
            reader: Mutex::new(Some(reader)),
            defer_socket_close: AtomicBool::new(false),
        })
    }

    /// Notify `pvg-fwd` of VM pause/resume transitions (`0033-pvg-fwd-clock-resume.patch`).
    ///
    /// When resuming a configured Kosmodrom device, resends `PVG_FWD_CLOCK` with the updated
    /// `vtimer_offset` so helper GPU timestamp calibration stays locked to guest virtual time.
    pub fn vm_state_change(&self, running: bool) {
        if !running || !self.shared.kosm || self.shared.gone.load(Ordering::Acquire) {
            return;
        }
        if self.shared.kosm_set.load(Ordering::Acquire) {
            self.send_clock();
        }
    }

    /// Whether the peer `guesthouse-pvg-host` connection has closed.
    pub fn is_gone(&self) -> bool {
        self.shared.gone.load(Ordering::Acquire)
    }

    /// Active BAR 2 hostmem aperture size in bytes (`0` if disabled).
    pub const fn hostmem_size(&self) -> u64 {
        self.hostmem_size
    }

    /// Whether Kosmodrom transport (BAR 4 + doorbell + 4 MSI vectors) is active.
    pub fn has_kosm(&self) -> bool {
        self.shared.kosm
    }

    fn send_async(&self, msg: PvgFwdMessage) -> bool {
        if self.shared.gone.load(Ordering::Acquire) {
            return false;
        }
        let res = {
            let guard = self.tx.lock().unwrap();
            send_msg_raw(&guard, msg, None)
        };
        if res.is_err() {
            self.shared.mark_lost();
            return false;
        }
        true
    }

    fn call(&self, msg: PvgFwdMessage) -> u64 {
        let _rpc = self.rpc_lock.lock().unwrap();
        if self.shared.gone.load(Ordering::Acquire) {
            return 0;
        }
        {
            let mut rep = self.shared.reply_lock.lock().unwrap();
            if rep.gone {
                return 0;
            }
            rep.have_reply = false;
        }
        if !self.send_async(msg) {
            return 0;
        }
        let mut rep = self.shared.reply_lock.lock().unwrap();
        while !rep.have_reply && !rep.gone {
            rep = self.shared.reply_cv.wait(rep).unwrap();
        }
        if rep.have_reply {
            let val = rep.reply;
            rep.have_reply = false;
            val
        } else {
            0
        }
    }

    fn send_clock(&self) -> bool {
        let offset = (self.clock_offset)();
        self.send_async(PvgFwdMessage { kind: PVG_FWD_CLOCK, a: offset, ..Default::default() })
    }

    fn send_hostmem_gpa(&self, gpa: u64) -> bool {
        if self.hostmem_size == 0 {
            return true;
        }
        self.send_async(PvgFwdMessage {
            kind: PVG_FWD_HOSTMEM_GPA,
            a: gpa,
            b: self.hostmem_size,
            c: 0,
            arg: 0,
        })
    }

    fn hostmem_discard(&self, off: u64, len: u64) {
        let Some(ref hm) = self.hostmem else {
            return;
        };
        let align = HOST_PAGE_SIZE as u64;
        if len == 0 || len > PVG_FWD_HOSTMEM_DISCARD_MAX {
            return;
        }
        if (off & (align - 1)) != 0 || (len & (align - 1)) != 0 {
            return;
        }
        if off > self.hostmem_size || len > self.hostmem_size - off {
            return;
        }
        let _ = hm.discard_range(off, len as usize);
    }

    fn kosm_fb_read(&self, reg_off: u64) -> u32 {
        let regs = self.regs.lock().unwrap();
        match reg_off {
            PVG_FWD_KOSM_FB_ON => regs.fb_on,
            PVG_FWD_KOSM_FB_COUNT => u32::from(regs.fb_on != 0 && regs.fb_mode != 0),
            PVG_FWD_KOSM_FB_SELECT => regs.fb_select,
            PVG_FWD_KOSM_FB_SIZE => {
                if regs.fb_on != 0 && regs.fb_mode != 0 && regs.fb_select == 0 {
                    regs.fb_mode
                } else {
                    PVG_FWD_KOSM_FB_NONE
                }
            }
            PVG_FWD_KOSM_FB_PAGE => regs.fb_page,
            PVG_FWD_KOSM_FB_LENGTH => regs.fb_length,
            PVG_FWD_KOSM_FB_DEPTH => regs.fb_depth,
            _ => 0,
        }
    }

    fn kosm_fb_write(&self, reg_off: u64, value: u32) {
        let send_msg = {
            let mut regs = self.regs.lock().unwrap();
            let mut tell: Option<(bool, u32)> = None;
            match reg_off {
                PVG_FWD_KOSM_FB_ON => {
                    regs.fb_on = value & 1;
                    if regs.fb_on == 0 {
                        regs.fb_select = 0;
                        regs.fb_page = 0;
                        regs.fb_length = 0;
                        regs.fb_depth = 0;
                        tell = Some((false, 0));
                    }
                }
                PVG_FWD_KOSM_FB_SELECT => regs.fb_select = value,
                PVG_FWD_KOSM_FB_PAGE => regs.fb_page = value,
                PVG_FWD_KOSM_FB_LENGTH => regs.fb_length = value,
                PVG_FWD_KOSM_FB_DEPTH => regs.fb_depth = value,
                PVG_FWD_KOSM_FB_MODE => {
                    let bytes = u64::from(value & 0xffff) * u64::from(value >> 16) * 4;
                    if regs.fb_on != 0
                        && regs.fb_mode != 0
                        && value == regs.fb_mode
                        && regs.fb_page != 0
                        && regs.fb_depth == 32
                        && bytes <= u64::from(regs.fb_length)
                    {
                        tell = Some((true, value));
                    } else {
                        tell = Some((false, 0));
                    }
                }
                _ => {}
            }

            tell.and_then(|(shown, mode)| {
                if !shown && !regs.fb_shown {
                    return None;
                }
                regs.fb_shown = shown;
                if shown {
                    Some(PvgFwdMessage {
                        kind: PVG_FWD_EARLY_FB,
                        arg: 0,
                        a: u64::from(regs.fb_page) << 14,
                        b: u64::from(mode & 0xffff) | (u64::from(mode >> 16) << 32),
                        c: u64::from(regs.fb_length),
                    })
                } else {
                    Some(PvgFwdMessage { kind: PVG_FWD_EARLY_FB, ..Default::default() })
                }
            })
        };

        if let Some(msg) = send_msg {
            let _ = self.send_async(msg);
        }
    }

    fn kosm_reg_read(&self, reg_off: u64, size: usize) -> u64 {
        if self.kosm_only && (PVG_FWD_KOSM_FB..PVG_FWD_KOSM_FB_END).contains(&reg_off) {
            return u64::from(self.kosm_fb_read(reg_off & !3));
        }
        let regs = self.regs.lock().unwrap();
        let mut value = match reg_off & !7 {
            PVG_FWD_KOSM_ID => u64::from(PVG_FWD_KOSM_ID_VALUE),
            PVG_FWD_KOSM_STATUS => {
                let gone_bit = if self.shared.gone.load(Ordering::Acquire) {
                    PVG_FWD_KOSM_STATUS_GONE
                } else {
                    0
                };
                u64::from(regs.kosm_status | gone_bit)
            }
            PVG_FWD_KOSM_KBLOCK
            | PVG_FWD_KOSM_KBLOCK_SIZE
            | PVG_FWD_KOSM_DEVPAGE
            | PVG_FWD_KOSM_DISCARD_OFF => regs.kosm_reg[(reg_off / 8) as usize],
            PVG_FWD_KOSM_HOSTMEM_SIZE => self.hostmem_size,
            _ => 0,
        };
        if size == 4 {
            value = (value >> ((reg_off & 4) * 8)) & 0xffff_ffff;
        }
        value
    }

    fn kosm_reg_write(&self, reg_off: u64, size: usize, value: u64) {
        if self.kosm_only && (PVG_FWD_KOSM_FB..PVG_FWD_KOSM_FB_END).contains(&reg_off) {
            self.kosm_fb_write(reg_off & !3, value as u32);
            return;
        }
        let reg = reg_off & !7;
        match reg {
            PVG_FWD_KOSM_KBLOCK
            | PVG_FWD_KOSM_KBLOCK_SIZE
            | PVG_FWD_KOSM_DEVPAGE
            | PVG_FWD_KOSM_DISCARD_OFF => {
                let mut regs = self.regs.lock().unwrap();
                let slot = &mut regs.kosm_reg[(reg / 8) as usize];
                update_reg64(slot, reg_off, size, value);
            }
            PVG_FWD_KOSM_DISCARD_LEN => {
                let discard_args = {
                    let mut regs = self.regs.lock().unwrap();
                    let slot = &mut regs.kosm_reg[(reg / 8) as usize];
                    update_reg64(slot, reg_off, size, value);
                    let trigger = size == 8 || (reg_off & 4) != 0;
                    if trigger {
                        let off = regs.kosm_reg[(PVG_FWD_KOSM_DISCARD_OFF / 8) as usize];
                        let len = regs.kosm_reg[(PVG_FWD_KOSM_DISCARD_LEN / 8) as usize];
                        Some((off, len))
                    } else {
                        None
                    }
                };
                if let Some((off, len)) = discard_args {
                    self.hostmem_discard(off, len);
                }
            }
            PVG_FWD_KOSM_SETUP => {
                if self.shared.gone.load(Ordering::Acquire) {
                    return;
                }
                let (kblock, devpage, kblock_size, hm_gpa) = {
                    let regs = self.regs.lock().unwrap();
                    (
                        regs.kosm_reg[(PVG_FWD_KOSM_KBLOCK / 8) as usize],
                        regs.kosm_reg[(PVG_FWD_KOSM_DEVPAGE / 8) as usize],
                        regs.kosm_reg[(PVG_FWD_KOSM_KBLOCK_SIZE / 8) as usize],
                        regs.hostmem_gpa,
                    )
                };
                if !self.send_clock() {
                    return;
                }
                if !self.send_hostmem_gpa(hm_gpa) {
                    return;
                }
                let setup_msg = PvgFwdMessage {
                    kind: PVG_FWD_SETUP_KOSM,
                    arg: 0,
                    a: kblock,
                    b: devpage,
                    c: kblock_size,
                };
                if !self.send_async(setup_msg) {
                    return;
                }
                {
                    let mut regs = self.regs.lock().unwrap();
                    regs.kosm_status |= PVG_FWD_KOSM_STATUS_SET;
                }
                self.shared.devpage_gpa.store(devpage, Ordering::Release);
                self.shared.kosm_set.store(true, Ordering::Release);
            }
            _ => {}
        }
    }

    fn unmap_bar2_locked(&self, mapped: &mut Option<u64>) {
        if let (Some(old_ipa), Some(hm)) = (mapped.take(), &self.hostmem) {
            let _ = self.stage2.unmap(old_ipa, hm.size());
        }
    }

    /// Unmap BAR 2 hostmem while the HVF VM is still live and return a cloned handle to
    /// `host.sock` so `guesthouse-vmm` can keep the socket open until process exit (matching
    /// QEMU teardown so `guesthouse-pvg-host` does not exit before `guesthouse-vmm` finishes
    /// `hv_vm_destroy()`).
    pub fn defer_socket_close_for_exit(&self) -> Option<UnixStream> {
        self.shared.shutting_down.store(true, Ordering::Release);
        self.defer_socket_close.store(true, Ordering::Release);
        if let Ok(mut regs) = self.regs.lock() {
            self.unmap_bar2_locked(&mut regs.mapped_bar2_ipa);
        }
        self.tx.lock().ok().and_then(|s| s.try_clone().ok())
    }
}

impl Drop for PvgFwdPci {
    fn drop(&mut self) {
        self.shared.shutting_down.store(true, Ordering::Release);
        if let Ok(mut regs) = self.regs.lock() {
            self.unmap_bar2_locked(&mut regs.mapped_bar2_ipa);
        }
        if self.defer_socket_close.load(Ordering::Acquire) {
            self.shared.mark_lost();
            return;
        }
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.shutdown(Shutdown::Both);
        }
        self.shared.mark_lost();
        if let Ok(mut guard) = self.reader.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

impl PciDevice for PvgFwdPci {
    fn bdf(&self) -> PciBdf {
        self.bdf
    }

    fn config_read(&self, offset: u16, size: usize) -> u64 {
        if offset < 64 {
            crate::pci::read_le_bytes(&self.header, usize::from(offset), size)
        } else if (MSI_CAP_OFFSET..MSI_CAP_OFFSET + MSI_CAP_SIZE).contains(&offset) {
            self.shared.msi.cap_read(offset - MSI_CAP_OFFSET, size, 0)
        } else {
            0
        }
    }

    fn config_write(&self, offset: u16, size: usize, val: u64) {
        if (MSI_CAP_OFFSET..MSI_CAP_OFFSET + MSI_CAP_SIZE).contains(&offset) {
            self.shared
                .msi
                .cap_write(offset - MSI_CAP_OFFSET, size, val, self.shared.irq_sink.as_ref());
        }
    }

    fn bar_defs(&self) -> &[BarDef] {
        &self.bars
    }

    fn bar_read(&self, bar: u8, offset: u64, size: usize) -> u64 {
        if bar == PVG_FWD_BAR_KOSM && self.shared.kosm {
            if offset < PVG_FWD_KOSM_PAGE {
                0
            } else if offset < PVG_FWD_KOSM_BAR_SIZE {
                self.kosm_reg_read(offset - PVG_FWD_KOSM_PAGE, size)
            } else {
                0
            }
        } else if !self.kosm_only && (bar == PVG_FWD_BAR_DEVICE || bar == PVG_FWD_BAR_MAPPER) {
            let access = u32::from(bar) | ((size as u32) << 8);
            self.call(PvgFwdMessage {
                kind: PVG_FWD_READ,
                arg: access,
                a: offset,
                b: 0,
                c: 0,
            })
        } else {
            0
        }
    }

    fn bar_write(&self, bar: u8, offset: u64, size: usize, val: u64) {
        if bar == PVG_FWD_BAR_KOSM && self.shared.kosm {
            if offset < PVG_FWD_KOSM_PAGE {
                // Page 0 doorbell: lock-free non-blocking write to pipe; never waits on helper.
                if let Some(ref db) = self.doorbell_write {
                    ring_doorbell_fd(db.as_raw_fd());
                }
            } else if offset < PVG_FWD_KOSM_BAR_SIZE {
                self.kosm_reg_write(offset - PVG_FWD_KOSM_PAGE, size, val);
            }
        } else if !self.kosm_only && (bar == PVG_FWD_BAR_DEVICE || bar == PVG_FWD_BAR_MAPPER) {
            let access = u32::from(bar) | ((size as u32) << 8);
            let _ = self.call(PvgFwdMessage {
                kind: PVG_FWD_WRITE,
                arg: access,
                a: offset,
                b: val,
                c: 0,
            });
        }
    }

    fn on_bar_mapped(&self, bar: u8, ipa: u64) {
        if !self.kosm_only || bar != PVG_FWD_BAR_HOSTMEM {
            return;
        }
        let Some(ref hm) = self.hostmem else {
            return;
        };
        let changed = {
            let mut regs = self.regs.lock().unwrap();
            self.unmap_bar2_locked(&mut regs.mapped_bar2_ipa);
            if let Err(err) = self.stage2.map(hm.host_ptr(), ipa, hm.size(), true) {
                eprintln!("pvg-fwd: failed to map BAR 2 hostmem at 0x{ipa:x}: {err}");
                return;
            }
            regs.mapped_bar2_ipa = Some(ipa);
            let prev = regs.hostmem_gpa;
            regs.hostmem_gpa = ipa;
            prev != ipa
        };
        if changed {
            let _ = self.send_hostmem_gpa(ipa);
        }
    }

    fn on_bar_unmapped(&self, bar: u8, _old_ipa: u64) {
        if !self.kosm_only || bar != PVG_FWD_BAR_HOSTMEM || self.hostmem.is_none() {
            return;
        }
        let changed = {
            let mut regs = self.regs.lock().unwrap();
            self.unmap_bar2_locked(&mut regs.mapped_bar2_ipa);
            let prev = regs.hostmem_gpa;
            regs.hostmem_gpa = 0;
            prev != 0
        };
        if changed {
            let _ = self.send_hostmem_gpa(0);
        }
    }

    fn on_command_changed(&self, command: u16) {
        self.shared
            .intx_disabled
            .store((command & PCI_COMMAND_INTX_DISABLE) != 0, Ordering::Release);
    }

    fn rom_size(&self) -> u32 {
        self.rom_size
    }

    fn rom_read(&self, offset: u64, size: usize) -> u64 {
        crate::pci::read_le_bytes(&self.rom, offset as usize, size)
    }

    fn reset(&self) {
        let _ = self.call(PvgFwdMessage { kind: PVG_FWD_RESET, ..Default::default() });
        if let Some(ref hm) = self.hostmem {
            let _ = hm.discard_range(0, hm.size());
        }
        {
            let mut regs = self.regs.lock().unwrap();
            regs.hostmem_gpa = 0;
            regs.kosm_reg = [0; PVG_FWD_KOSM_REGS];
            regs.kosm_status &= PVG_FWD_KOSM_STATUS_READY;
            regs.fb_on = 0;
            regs.fb_select = 0;
            regs.fb_page = 0;
            regs.fb_length = 0;
            regs.fb_depth = 0;
            regs.fb_shown = false;
        }
        self.shared.kosm_set.store(false, Ordering::Release);
        self.shared.devpage_gpa.store(0, Ordering::Release);
        self.shared.msi.reset();
    }
}

#[inline]
fn update_reg64(slot: &mut u64, reg_off: u64, size: usize, value: u64) {
    if size == 8 {
        *slot = value;
    } else if (reg_off & 4) != 0 {
        *slot = (*slot & 0x0000_0000_ffff_ffff) | ((value & 0xffff_ffff) << 32);
    } else {
        *slot = (*slot & 0xffff_ffff_0000_0000) | (value & 0xffff_ffff);
    }
}

fn pvg_fwd_reader_loop(rx: &mut UnixStream, shared: &PvgFwdShared) {
    while let Ok(msg) = recv_msg_exact(rx) {
        match msg.kind {
            PVG_FWD_REPLY => {
                let mut rep = shared.reply_lock.lock().unwrap();
                rep.reply = msg.b;
                rep.have_reply = true;
                shared.reply_cv.notify_all();
            }
            PVG_FWD_INTERRUPT if msg.arg < 32 => {
                shared.raise_interrupt(msg.arg);
            }
            _ => {}
        }
    }
    shared.mark_lost();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gic::{FakeIrqSink, IrqEvent};
    use crate::layout::{GICM_DOORBELL_IPA, MSI_INTID_BASE, PCIE_MMIO32_BASE, PCIE_MMIO64_BASE, RAM_BASE};
    use crate::mem::FakeStage2Mapper;
    use crate::pci::bus::{PCI_COMMAND_MEMORY, PciBus};
    use crate::pci::ecam::PciEcamDevice;

    /// Receive one 32-byte wire frame plus optional `SCM_RIGHTS` FD (identical to `pvg-host`).
    fn recv_msg_with_fd(stream: &mut UnixStream) -> io::Result<(PvgFwdMessage, Option<OwnedFd>)> {
        let mut buf = [0u8; PVG_FWD_MESSAGE_BYTES];
        let mut control = [0u64; 8];
        let mut iov = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: PVG_FWD_MESSAGE_BYTES };
        // SAFETY: zero-initialized msghdr populated with live buffers.
        let mut hdr: libc::msghdr = unsafe { mem::zeroed() };
        hdr.msg_iov = &raw mut iov;
        hdr.msg_iovlen = 1;
        hdr.msg_control = control.as_mut_ptr().cast();
        hdr.msg_controllen = mem::size_of_val(&control) as _;

        let got = loop {
            // SAFETY: valid socket fd and live buffers.
            let n = unsafe { libc::recvmsg(stream.as_raw_fd(), &raw mut hdr, 0) };
            if n >= 0 {
                break n as usize;
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        };
        if got == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        let mut fd = None;
        // SAFETY: kernel populated control buffer bounded by msg_controllen.
        let mut cmsg = unsafe { libc::CMSG_FIRSTHDR(&raw const hdr) };
        while !cmsg.is_null() {
            // SAFETY: valid cmsg pointer inside control buffer.
            let (lvl, ty, len) = unsafe { ((*cmsg).cmsg_level, (*cmsg).cmsg_type, (*cmsg).cmsg_len as usize) };
            // SAFETY: pure size calculation.
            let min_len = unsafe { libc::CMSG_LEN(mem::size_of::<libc::c_int>() as u32) } as usize;
            if lvl == libc::SOL_SOCKET && ty == libc::SCM_RIGHTS && len >= min_len {
                // SAFETY: reading received fd from SCM_RIGHTS payload.
                let raw = unsafe { ptr::read_unaligned(libc::CMSG_DATA(cmsg).cast::<libc::c_int>()) };
                // SAFETY: newly received descriptor owned exclusively by us.
                fd = fd.or(Some(unsafe { OwnedFd::from_raw_fd(raw) }));
            }
            // SAFETY: walking control buffer.
            cmsg = unsafe { libc::CMSG_NXTHDR(&raw const hdr, cmsg) };
        }
        if got < PVG_FWD_MESSAGE_BYTES {
            stream.read_exact(&mut buf[got..])?;
        }
        Ok((PvgFwdMessage::from_wire(&buf), fd))
    }

    #[test]
    fn pvg_fwd_kosm_only_full_wire_protocol_hostmem_clock_early_fb_msi_and_rom() {
        let ram_size = 8 * HOST_PAGE_SIZE; // 128 KiB
        let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, ram_size).unwrap());
        // Write a canary pattern in Guest RAM to verify SCM_RIGHTS shared FD parity!
        mem.write_u64_le(RAM_BASE + 0x100, 0x1122_3344_5566_7788).unwrap();

        let irq = Arc::new(FakeIrqSink::new());
        let stage2 = Arc::new(FakeStage2Mapper::new());
        let clock_val = Arc::new(AtomicU64::new(0x0000_1234_5678_9abc));
        let clock_cb_val = Arc::clone(&clock_val);

        let (vmm_sock, mut host_sock) = UnixStream::pair().unwrap();

        // Build a synthetic `kosmfb.rom` Option ROM image.
        let mut rom_bytes = vec![0u8; 512];
        rom_bytes[0] = 0x55;
        rom_bytes[1] = 0xaa;
        rom_bytes[0x20..0x26].copy_from_slice(b"KOSMFB");

        let mut cfg = PvgFwdConfig::kosm_only(PathBuf::from("/unused"));
        cfg.hostmem_size = PVG_FWD_HOSTMEM_MIN; // 256 MiB lazy anonymous POSIX SHM
        cfg.rom_bytes = Some(rom_bytes);

        // Spawn mock `guesthouse-pvg-host` handshake & message recorder.
        let host_thread = thread::spawn(move || {
            // 1. Expect HELLO.
            let (hello, fd) = recv_msg_with_fd(&mut host_sock).unwrap();
            assert_eq!(hello.kind, PVG_FWD_HELLO);
            assert_eq!(hello.arg, PVG_FWD_PROTOCOL);
            assert_eq!(hello.a, 1);
            assert!(fd.is_none());

            // 2. Expect RANGE with Guest RAM SCM_RIGHTS fd; mmap & verify canary byte parity!
            let (range, ram_fd) = recv_msg_with_fd(&mut host_sock).unwrap();
            assert_eq!(range.kind, PVG_FWD_RANGE);
            assert_eq!(range.a, RAM_BASE);
            assert_eq!(range.b, ram_size as u64);
            assert_eq!(range.c, 0);
            let ram_fd = ram_fd.expect("RANGE must attach Guest RAM fd");
            // SAFETY: mapping received Guest RAM fd for byte-parity verification.
            let mapped = unsafe {
                libc::mmap(
                    ptr::null_mut(),
                    ram_size,
                    libc::PROT_READ,
                    libc::MAP_SHARED,
                    ram_fd.as_raw_fd(),
                    0,
                )
            };
            assert_ne!(mapped, libc::MAP_FAILED);
            // SAFETY: offset 0x100 is within mapped ram_size.
            let canary = unsafe { ptr::read_unaligned(mapped.cast::<u8>().add(0x100).cast::<u64>()) };
            assert_eq!(u64::from_le(canary), 0x1122_3344_5566_7788);
            // SAFETY: unmapping the test mapping.
            unsafe { libc::munmap(mapped, ram_size) };

            // 3. Send READY (kosm_only + kosm + hostmem, 1280x800 early FB mode).
            let ready = PvgFwdMessage {
                kind: PVG_FWD_READY,
                arg: 0,
                a: 1280u64 | (800u64 << 32),
                b: 0,
                c: PVG_FWD_KOSM_READY_BIT | PVG_FWD_KOSM_ONLY_BIT | PVG_FWD_KOSM_HOSTMEM_BIT,
            };
            send_msg_raw(&host_sock, ready, None).unwrap();

            // 4. Expect DOORBELL with pipe read fd.
            let (db_msg, db_fd) = recv_msg_with_fd(&mut host_sock).unwrap();
            assert_eq!(db_msg.kind, PVG_FWD_DOORBELL);
            let db_fd = db_fd.expect("DOORBELL must attach pipe read fd");

            // 5. Expect HOSTMEM with 256 MiB SHM fd.
            let (hm_msg, hm_fd) = recv_msg_with_fd(&mut host_sock).unwrap();
            assert_eq!(hm_msg.kind, PVG_FWD_HOSTMEM);
            assert_eq!(hm_msg.a, PVG_FWD_HOSTMEM_MIN);
            let hm_fd = hm_fd.expect("HOSTMEM must attach shm fd");

            // 6. Expect initial CLOCK message.
            let (clk0, _) = recv_msg_with_fd(&mut host_sock).unwrap();
            assert_eq!(clk0.kind, PVG_FWD_CLOCK);
            assert_eq!(clk0.a, 0x0000_1234_5678_9abc);

            (host_sock, db_fd, hm_fd)
        });

        let dev = Arc::new(
            PvgFwdPci::from_stream(
                vmm_sock,
                cfg,
                mem.clone(),
                irq.clone(),
                stage2.clone(),
                Arc::new(move || clock_cb_val.load(Ordering::Acquire)),
            )
            .unwrap(),
        );
        let (mut host_sock, db_fd, _hm_fd) = host_thread.join().unwrap();

        // Register on PciBus and verify PCI identity & Option ROM & BARs.
        let bus = Arc::new(PciBus::new());
        let bdf = PciBdf::new(0, 0x10, 0);
        bus.add_device(dev.clone()).unwrap();
        let ecam = bus.ecam_device();
        let mmio32 = bus.mmio32_device();
        let mmio64 = bus.mmio64_device();

        // PCI Vendor/Device = 1af4:10f1, Class = 03:80:00.
        assert_eq!(ecam.read(PciEcamDevice::encode_offset(bdf, 0x00), 4), 0x10f1_1af4);
        assert_eq!(ecam.read(PciEcamDevice::encode_offset(bdf, 0x08), 4) >> 8, 0x038000);

        // Enable MEMORY decoding -> BAR 2 hostmem mapped in Stage-2 + HOSTMEM_GPA sent!
        ecam.write(PciEcamDevice::encode_offset(bdf, 0x04), 2, u64::from(PCI_COMMAND_MEMORY));
        let bar2_ipa = bus.mapped_bar_ipa(bdf, PVG_FWD_BAR_HOSTMEM).expect("BAR 2 mapped");
        let bar4_ipa = bus.mapped_bar_ipa(bdf, PVG_FWD_BAR_KOSM).expect("BAR 4 mapped");
        assert_eq!(stage2.mappings().len(), 1);
        assert_eq!(stage2.mappings()[0].1, bar2_ipa);
        assert_eq!(stage2.mappings()[0].2, PVG_FWD_HOSTMEM_MIN as usize);

        let (hm_gpa_msg, _) = recv_msg_with_fd(&mut host_sock).unwrap();
        assert_eq!(hm_gpa_msg.kind, PVG_FWD_HOSTMEM_GPA);
        assert_eq!(hm_gpa_msg.a, bar2_ipa);
        assert_eq!(hm_gpa_msg.b, PVG_FWD_HOSTMEM_MIN);

        // Enable Option ROM BAR 0x30 and verify `kosmfb.rom` readback!
        let rom_base = (ecam.read(PciEcamDevice::encode_offset(bdf, 0x30), 4) as u32) & !1;
        ecam.write(PciEcamDevice::encode_offset(bdf, 0x30), 4, u64::from(rom_base | 1));
        let rom_rel = u64::from(rom_base) - PCIE_MMIO32_BASE;
        assert_eq!(mmio32.read(rom_rel, 2), 0xaa55);
        assert_eq!(mmio32.read(rom_rel + 0x20, 4), u64::from(u32::from_le_bytes(*b"KOSM")));

        // Helper to read/write BAR 4 (allocated in MMIO32 since non-prefetchable).
        let bar4_read = |off: u64, sz: usize| {
            if bar4_ipa >= PCIE_MMIO64_BASE {
                mmio64.read(bar4_ipa - PCIE_MMIO64_BASE + off, sz)
            } else {
                mmio32.read(bar4_ipa - PCIE_MMIO32_BASE + off, sz)
            }
        };
        let bar4_write = |off: u64, sz: usize, val: u64| {
            if bar4_ipa >= PCIE_MMIO64_BASE {
                mmio64.write(bar4_ipa - PCIE_MMIO64_BASE + off, sz, val);
            } else {
                mmio32.write(bar4_ipa - PCIE_MMIO32_BASE + off, sz, val);
            }
        };

        // Verify Kosmodrom ID, STATUS, HOSTMEM_SIZE registers in BAR 4 Page 1.
        assert_eq!(bar4_read(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_ID, 4), u64::from(PVG_FWD_KOSM_ID_VALUE));
        assert_eq!(bar4_read(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_STATUS, 4), u64::from(PVG_FWD_KOSM_STATUS_READY));
        assert_eq!(bar4_read(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_HOSTMEM_SIZE, 8), PVG_FWD_HOSTMEM_MIN);

        // Ring BAR 4 Page 0 doorbell -> verify byte arrives on pipe read fd immediately!
        bar4_write(0, 4, 1);
        let mut db_byte = [0u8; 4];
        // SAFETY: reading from valid non-blocking pipe read end.
        let db_n = unsafe { libc::read(db_fd.as_raw_fd(), db_byte.as_mut_ptr().cast(), db_byte.len()) };
        assert_eq!(db_n, 1);

        // Exercise Early Framebuffer (kosmfb GOP) registers at BAR 4 + 0x4100..0x4120.
        bar4_write(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_FB_ON, 4, 1);
        assert_eq!(bar4_read(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_FB_COUNT, 4), 1);
        bar4_write(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_FB_SELECT, 4, 0);
        let mode_word = bar4_read(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_FB_SIZE, 4) as u32;
        assert_eq!(mode_word, (800 << 16) | 1280);
        bar4_write(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_FB_PAGE, 4, RAM_BASE >> 14);
        bar4_write(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_FB_LENGTH, 4, 1280 * 800 * 4);
        bar4_write(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_FB_DEPTH, 4, 32);
        bar4_write(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_FB_MODE, 4, u64::from(mode_word));

        let (fb_msg, _) = recv_msg_with_fd(&mut host_sock).unwrap();
        assert_eq!(fb_msg.kind, PVG_FWD_EARLY_FB);
        assert_eq!(fb_msg.a, RAM_BASE);
        assert_eq!(fb_msg.b, 1280u64 | (800u64 << 32));
        assert_eq!(fb_msg.c, 1280 * 800 * 4);

        // Exercise BAR 2 Hostmem discard via DISCARD_OFF / DISCARD_LEN (32-bit split & 64-bit).
        bar4_write(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_DISCARD_OFF, 8, HOST_PAGE_SIZE as u64);
        assert_eq!(bar4_read(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_DISCARD_OFF, 8), HOST_PAGE_SIZE as u64);
        bar4_write(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_DISCARD_LEN, 8, (2 * HOST_PAGE_SIZE) as u64);

        // Write KBLOCK / KBLOCK_SIZE / DEVPAGE / SETUP -> sends CLOCK, HOSTMEM_GPA, SETUP_KOSM!
        let kblock_gpa = RAM_BASE + 0x4000;
        let devpage_gpa = RAM_BASE + 0x8000;
        bar4_write(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_KBLOCK, 8, kblock_gpa);
        bar4_write(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_KBLOCK_SIZE, 8, 0x10000);
        bar4_write(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_DEVPAGE, 8, devpage_gpa);
        bar4_write(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_SETUP, 4, 1);

        let (clk1, _) = recv_msg_with_fd(&mut host_sock).unwrap();
        assert_eq!(clk1.kind, PVG_FWD_CLOCK);
        assert_eq!(clk1.a, 0x0000_1234_5678_9abc);
        let (gpa1, _) = recv_msg_with_fd(&mut host_sock).unwrap();
        assert_eq!(gpa1.kind, PVG_FWD_HOSTMEM_GPA);
        assert_eq!(gpa1.a, bar2_ipa);
        let (setup_msg, _) = recv_msg_with_fd(&mut host_sock).unwrap();
        assert_eq!(setup_msg.kind, PVG_FWD_SETUP_KOSM);
        assert_eq!(setup_msg.a, kblock_gpa);
        assert_eq!(setup_msg.b, devpage_gpa);
        assert_eq!(setup_msg.c, 0x10000);
        assert_eq!(
            bar4_read(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_STATUS, 4),
            u64::from(PVG_FWD_KOSM_STATUS_READY | PVG_FWD_KOSM_STATUS_SET)
        );

        // Patch 0033: VM stop/cont resends PVG_FWD_CLOCK with updated vtimer_offset!
        clock_val.store(0x0000_9999_8888_7777, Ordering::Release);
        dev.vm_state_change(false); // stop does not send
        dev.vm_state_change(true); // resume sends new CLOCK offset!
        let (clk_resume, _) = recv_msg_with_fd(&mut host_sock).unwrap();
        assert_eq!(clk_resume.kind, PVG_FWD_CLOCK);
        assert_eq!(clk_resume.a, 0x0000_9999_8888_7777);

        // Configure PCI MSI (4 vectors, MME = 2) and send PVG_FWD_INTERRUPT vector 2 from helper!
        ecam.write(PciEcamDevice::encode_offset(bdf, MSI_CAP_OFFSET + 0x04), 4, GICM_DOORBELL_IPA);
        ecam.write(PciEcamDevice::encode_offset(bdf, MSI_CAP_OFFSET + 0x08), 4, 0);
        ecam.write(PciEcamDevice::encode_offset(bdf, MSI_CAP_OFFSET + 0x0c), 2, u64::from(MSI_INTID_BASE));
        ecam.write(
            PciEcamDevice::encode_offset(bdf, MSI_CAP_OFFSET + 0x02),
            2,
            0x0021, // MSI Enable (1) | MME=2 (4 vectors)
        );

        send_msg_raw(
            &host_sock,
            PvgFwdMessage { kind: PVG_FWD_INTERRUPT, arg: PVG_FWD_KOSM_VECTOR, ..Default::default() },
            None,
        )
        .unwrap();

        // Wait briefly for `pvg-fwd-rx` thread to deliver lock-free MSI vector 2.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut events = Vec::new();
        while Instant::now() < deadline {
            events = irq.take_events();
            if !events.is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            events,
            vec![IrqEvent::Msi {
                address: GICM_DOORBELL_IPA,
                intid: MSI_INTID_BASE + PVG_FWD_KOSM_VECTOR,
            }]
        );

        // Closing helper socket sets GONE status, writes HELPER_GONE into devpage+12, and raises vector 2!
        drop(host_sock);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !dev.is_gone() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(dev.is_gone());
        assert_eq!(mem.read_u32_le(devpage_gpa + PVG_FWD_KOSM_HELPER_STATE_OFF), Some(PVG_FWD_KOSM_HELPER_GONE));
        assert_ne!(
            bar4_read(PVG_FWD_KOSM_PAGE + PVG_FWD_KOSM_STATUS, 4) & u64::from(PVG_FWD_KOSM_STATUS_GONE),
            0
        );

        // Reset unmaps BAR 2 from Stage-2 cleanly.
        bus.reset_all();
        assert!(stage2.mappings().is_empty());
    }

    #[test]
    fn pvg_fwd_full_mode_synchronous_bar0_mmio_and_reset_roundtrip() {
        let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, 4 * HOST_PAGE_SIZE).unwrap());
        let irq = Arc::new(FakeIrqSink::new());
        let stage2 = Arc::new(FakeStage2Mapper::new());
        let (vmm_sock, mut host_sock) = UnixStream::pair().unwrap();

        let cfg = PvgFwdConfig {
            bdf: PciBdf::new(0, 0x10, 0),
            socket_path: PathBuf::from("/unused"),
            kosm_only: false,
            hostmem_size: 0,
            rom_path: None,
            rom_bytes: None,
            connect_timeout: Duration::from_secs(1),
            max_ipa_bits: 40,
        };

        let host_thread = thread::spawn(move || {
            let (hello, _) = recv_msg_with_fd(&mut host_sock).unwrap();
            assert_eq!(hello.kind, PVG_FWD_HELLO);
            let (range, ram_fd) = recv_msg_with_fd(&mut host_sock).unwrap();
            assert_eq!(range.kind, PVG_FWD_RANGE);
            assert!(ram_fd.is_some());

            // READY with 64 KiB BAR 0 and 16 KiB BAR 2, no Kosmodrom.
            send_msg_raw(
                &host_sock,
                PvgFwdMessage { kind: PVG_FWD_READY, arg: 0, a: 0x1_0000, b: 0x4000, c: 0 },
                None,
            )
            .unwrap();

            // Serve one BAR 0 read, one BAR 0 write, and one RESET synchronously.
            let (rd, _) = recv_msg_with_fd(&mut host_sock).unwrap();
            assert_eq!(rd.kind, PVG_FWD_READ);
            assert_eq!(rd.arg, u32::from(PVG_FWD_BAR_DEVICE) | (4 << 8));
            assert_eq!(rd.a, 0x1200);
            send_msg_raw(
                &host_sock,
                PvgFwdMessage { kind: PVG_FWD_REPLY, b: 0xcafe_babe, ..Default::default() },
                None,
            )
            .unwrap();

            let (wr, _) = recv_msg_with_fd(&mut host_sock).unwrap();
            assert_eq!(wr.kind, PVG_FWD_WRITE);
            assert_eq!(wr.arg, u32::from(PVG_FWD_BAR_DEVICE) | (4 << 8));
            assert_eq!(wr.a, 0x1204);
            assert_eq!(wr.b, 0x42);
            send_msg_raw(
                &host_sock,
                PvgFwdMessage { kind: PVG_FWD_REPLY, b: 0, ..Default::default() },
                None,
            )
            .unwrap();

            let (rst, _) = recv_msg_with_fd(&mut host_sock).unwrap();
            assert_eq!(rst.kind, PVG_FWD_RESET);
            send_msg_raw(
                &host_sock,
                PvgFwdMessage { kind: PVG_FWD_REPLY, b: 0, ..Default::default() },
                None,
            )
            .unwrap();
        });

        let dev = Arc::new(
            PvgFwdPci::from_stream(vmm_sock, cfg, mem, irq, stage2, Arc::new(|| 0)).unwrap(),
        );
        let bus = Arc::new(PciBus::new());
        let bdf = PciBdf::new(0, 0x10, 0);
        bus.add_device(dev).unwrap();
        let ecam = bus.ecam_device();
        let mmio32 = bus.mmio32_device();

        // Non-kosm-only PCI ID = 106b:eeee.
        assert_eq!(ecam.read(PciEcamDevice::encode_offset(bdf, 0x00), 4), 0xeeee_106b);
        ecam.write(PciEcamDevice::encode_offset(bdf, 0x04), 2, u64::from(PCI_COMMAND_MEMORY));
        let bar0_rel = bus.mapped_bar_ipa(bdf, PVG_FWD_BAR_DEVICE).unwrap() - PCIE_MMIO32_BASE;

        assert_eq!(mmio32.read(bar0_rel + 0x1200, 4), 0xcafe_babe);
        mmio32.write(bar0_rel + 0x1204, 4, 0x42);

        bus.reset_all();
        host_thread.join().unwrap();
    }

    #[test]
    fn pvg_fwd_connect_retries_until_socket_appears_loads_rom_file_and_falls_back_to_intx() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let sock_path = dir.path().join("host.sock");
        let rom_path = dir.path().join("kosmfb.rom");
        let mut rom_data = vec![0u8; 4096];
        rom_data[0] = 0x55;
        rom_data[1] = 0xaa;
        rom_data[0x10..0x18].copy_from_slice(&0x0123_4567_89ab_cdefu64.to_le_bytes());
        std::fs::write(&rom_path, &rom_data).unwrap();

        let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, 4 * HOST_PAGE_SIZE).unwrap());
        let irq = Arc::new(FakeIrqSink::new());
        let stage2 = Arc::new(FakeStage2Mapper::new());

        let bind_path = sock_path.clone();
        let server = thread::spawn(move || {
            // Delay binding slightly to exercise `PvgFwdPci::connect` retry/backoff.
            thread::sleep(Duration::from_millis(50));
            let listener = std::os::unix::net::UnixListener::bind(&bind_path).unwrap();
            let (mut stream, _) = listener.accept().unwrap();

            let (hello, _) = recv_msg_with_fd(&mut stream).unwrap();
            assert_eq!(hello.kind, PVG_FWD_HELLO);
            let (range, ram_fd) = recv_msg_with_fd(&mut stream).unwrap();
            assert_eq!(range.kind, PVG_FWD_RANGE);
            assert!(ram_fd.is_some());

            send_msg_raw(
                &stream,
                PvgFwdMessage {
                    kind: PVG_FWD_READY,
                    arg: 0,
                    a: 0,
                    b: 0,
                    c: PVG_FWD_KOSM_READY_BIT | PVG_FWD_KOSM_ONLY_BIT,
                },
                None,
            )
            .unwrap();

            let (db, db_fd) = recv_msg_with_fd(&mut stream).unwrap();
            assert_eq!(db.kind, PVG_FWD_DOORBELL);
            assert!(db_fd.is_some());
            let (clk, _) = recv_msg_with_fd(&mut stream).unwrap();
            assert_eq!(clk.kind, PVG_FWD_CLOCK);

            // Send an interrupt while MSI is disabled -> device must fall back to legacy INTx!
            send_msg_raw(
                &stream,
                PvgFwdMessage { kind: PVG_FWD_INTERRUPT, arg: PVG_FWD_KOSM_VECTOR, ..Default::default() },
                None,
            )
            .unwrap();

            // Keep socket alive until VMM drops the device.
            let _ = recv_msg_with_fd(&mut stream);
        });

        let mut cfg = PvgFwdConfig::kosm_only(sock_path);
        cfg.rom_path = Some(rom_path);
        cfg.connect_timeout = Duration::from_secs(2);

        let dev = Arc::new(
            PvgFwdPci::connect(cfg, mem, irq.clone(), stage2, Arc::new(|| 0)).unwrap(),
        );
        assert_eq!(dev.rom_size(), 4096);
        assert_eq!(dev.rom_read(0, 2), 0xaa55);
        assert_eq!(dev.rom_read(0x10, 8), 0x0123_4567_89ab_cdef);

        // Expect legacy INTx SPI pulse on INTID_PCIE_INTA + (0x10 % 4) = 36.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut events = Vec::new();
        while Instant::now() < deadline {
            events = irq.take_events();
            if !events.is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            events,
            vec![
                IrqEvent::Spi { intid: INTID_PCIE_INTA, level: true },
                IrqEvent::Spi { intid: INTID_PCIE_INTA, level: false },
            ]
        );

        drop(dev);
        server.join().unwrap();
    }
}
