// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Unix socket framing, doorbell pipe helpers, and background RX loop for `pvg-fwd`.

use std::io::{self, ErrorKind, Read, Write};
use std::mem;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use super::{
    PVG_FWD_INTERRUPT, PVG_FWD_KOSM_HELPER_GONE, PVG_FWD_KOSM_HELPER_STATE_OFF, PVG_FWD_KOSM_VECTOR,
    PVG_FWD_MESSAGE_BYTES, PVG_FWD_REPLY, PvgFwdMessage,
};
use crate::mem::GuestMemory;
use crate::pci::msi::MsiState;
use crate::traits::IrqSink;

pub(super) fn verify_peer_euid(stream: &UnixStream) -> io::Result<()> {
    let mut euid: libc::uid_t = 0;
    let mut egid: libc::gid_t = 0;
    // SAFETY: `stream` is a connected AF_UNIX socket and `euid`/`egid` are writable locals.
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut euid, &mut egid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `geteuid` has no preconditions and never fails.
    let my_uid = unsafe { libc::geteuid() };
    if euid != my_uid {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            format!("pvg-fwd: peer uid {euid} does not match expected uid {my_uid}"),
        ));
    }
    Ok(())
}

pub(super) fn set_nosigpipe_socket(stream: &UnixStream) {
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

pub(super) fn send_msg_raw(
    stream: &UnixStream,
    msg: PvgFwdMessage,
    fd: Option<BorrowedFd<'_>>,
) -> io::Result<()> {
    let wire = msg.to_wire();
    if let Some(fd) = fd {
        // SAFETY: `CMSG_SPACE` is a pure size calculation on a constant.
        let room = unsafe { libc::CMSG_SPACE(mem::size_of::<libc::c_int>() as u32) } as usize;
        let mut control = [0u64; 8];
        debug_assert!(room <= mem::size_of_val(&control));

        let mut iov =
            libc::iovec { iov_base: wire.as_ptr().cast_mut().cast(), iov_len: PVG_FWD_MESSAGE_BYTES };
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

pub(super) fn recv_msg_exact(stream: &mut UnixStream) -> io::Result<PvgFwdMessage> {
    let mut buf = [0u8; PVG_FWD_MESSAGE_BYTES];
    stream.read_exact(&mut buf)?;
    Ok(PvgFwdMessage::from_wire(&buf))
}

pub(super) fn create_doorbell_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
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
pub(super) fn ring_doorbell_fd(fd: RawFd) {
    let byte = 1u8;
    // SAFETY: non-blocking 1-byte write to a valid pipe write end with F_SETNOSIGPIPE set.
    let _ = unsafe { libc::write(fd, (&raw const byte).cast(), 1) };
}

// ---------------------------------------------------------------------------
// Internal State Shared Between PCI Handlers & Background `pvg-fwd-rx` Thread
// ---------------------------------------------------------------------------

pub(super) struct ReplyState {
    pub(super) have_reply: bool,
    pub(super) reply: u64,
    pub(super) gone: bool,
}

pub(super) struct PvgFwdShared {
    pub(super) kosm: bool,
    pub(super) intx_intid: u32,
    pub(super) intx_disabled: AtomicBool,
    pub(super) lost_started: AtomicBool,
    pub(super) gone: AtomicBool,
    pub(super) shutting_down: AtomicBool,
    pub(super) kosm_set: AtomicBool,
    pub(super) devpage_gpa: AtomicU64,
    pub(super) msi: Arc<MsiState>,
    pub(super) irq_sink: Arc<dyn IrqSink>,
    pub(super) mem: Arc<GuestMemory>,
    pub(super) reply_lock: Mutex<ReplyState>,
    pub(super) reply_cv: Condvar,
}

impl PvgFwdShared {
    pub(super) fn mark_lost(&self) {
        let first = !self.lost_started.swap(true, Ordering::AcqRel);
        if first && !self.shutting_down.load(Ordering::Acquire) && self.kosm {
            let page = self.devpage_gpa.load(Ordering::Acquire);
            if page != 0 && self.kosm_set.load(Ordering::Acquire) {
                let _ = self
                    .mem
                    .write_u32_le(page.wrapping_add(PVG_FWD_KOSM_HELPER_STATE_OFF), PVG_FWD_KOSM_HELPER_GONE);
            }
            self.gone.store(true, Ordering::Release);
            self.raise_interrupt(PVG_FWD_KOSM_VECTOR);
        } else {
            self.gone.store(true, Ordering::Release);
        }
        let mut st = self.reply_lock.lock().unwrap();
        st.gone = true;
        self.reply_cv.notify_all();
    }

    #[inline]
    pub(super) fn raise_interrupt(&self, vector: u32) {
        if !self.msi.raise(vector, self.irq_sink.as_ref()) && !self.intx_disabled.load(Ordering::Acquire) {
            let _ = self.irq_sink.pulse_spi(self.intx_intid);
        }
    }
}

pub(super) fn create_rx_kqueue(rx_fd: RawFd, wake_fd: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: `kqueue()` allocates a new kernel event queue descriptor.
    let kq_raw = unsafe { libc::kqueue() };
    if kq_raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `kq_raw` is a newly created kqueue descriptor.
    let kq = unsafe { OwnedFd::from_raw_fd(kq_raw) };
    // SAFETY: newly created kqueue descriptor.
    if unsafe { libc::fcntl(kq.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let reg = [
        libc::kevent {
            ident: rx_fd as usize,
            filter: libc::EVFILT_READ,
            flags: libc::EV_ADD,
            fflags: 0,
            data: 0,
            udata: ptr::null_mut(),
        },
        libc::kevent {
            ident: wake_fd as usize,
            filter: libc::EVFILT_READ,
            flags: libc::EV_ADD,
            fflags: 0,
            data: 0,
            udata: ptr::null_mut(),
        },
    ];
    // SAFETY: `reg` contains 2 valid `kevent` registrations.
    if unsafe {
        libc::kevent(kq.as_raw_fd(), reg.as_ptr(), reg.len() as libc::c_int, ptr::null_mut(), 0, ptr::null())
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(kq)
}

pub(super) fn pvg_fwd_reader_loop(kq: OwnedFd, rx: UnixStream, wake_read: OwnedFd, shared: &PvgFwdShared) {
    const RX_BATCH_MSGS: usize = 16;
    let mut events =
        [libc::kevent { ident: 0, filter: 0, flags: 0, fflags: 0, data: 0, udata: ptr::null_mut() }; 4];
    let mut buf = [0u8; PVG_FWD_MESSAGE_BYTES * RX_BATCH_MSGS];
    let mut filled = 0usize;

    'outer: while !shared.shutting_down.load(Ordering::Acquire) {
        // SAFETY: `events` is writable; NULL timeout blocks until socket data or shutdown wake.
        let n = unsafe {
            libc::kevent(
                kq.as_raw_fd(),
                ptr::null(),
                0,
                events.as_mut_ptr(),
                events.len() as libc::c_int,
                ptr::null(),
            )
        };
        if n < 0 {
            if io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                continue;
            }
            break;
        }

        let mut woke = false;
        let mut rx_ready = false;
        for ev in &events[..n as usize] {
            let ident = ev.ident as RawFd;
            if ident == wake_read.as_raw_fd() {
                woke = true;
            } else if ident == rx.as_raw_fd() {
                rx_ready = true;
            }
        }

        if woke {
            let mut drain = [0u8; 32];
            // SAFETY: non-blocking drain of owned wake pipe read end.
            while unsafe { libc::read(wake_read.as_raw_fd(), drain.as_mut_ptr().cast(), drain.len()) } > 0 {}
            if shared.shutting_down.load(Ordering::Acquire) {
                break;
            }
        }

        if rx_ready {
            loop {
                // Drain up to `RX_BATCH_MSGS` 32-byte messages per `recv(MSG_DONTWAIT)` and
                // coalesce duplicate interrupt vectors within the same batch (`PERF-06`).
                // SAFETY: `buf[filled..]` is valid writable memory of length `buf.len() - filled`.
                let rc = unsafe {
                    libc::recv(
                        rx.as_raw_fd(),
                        buf[filled..].as_mut_ptr().cast(),
                        buf.len() - filled,
                        libc::MSG_DONTWAIT,
                    )
                };
                if rc > 0 {
                    filled += rc as usize;
                    let mut pos = 0usize;
                    let mut pending_irqs = 0u32;
                    while filled - pos >= PVG_FWD_MESSAGE_BYTES {
                        let frame: &[u8; PVG_FWD_MESSAGE_BYTES] =
                            buf[pos..pos + PVG_FWD_MESSAGE_BYTES].try_into().unwrap();
                        let msg = PvgFwdMessage::from_wire(frame);
                        pos += PVG_FWD_MESSAGE_BYTES;
                        match msg.kind {
                            PVG_FWD_REPLY => {
                                let mut rep = shared.reply_lock.lock().unwrap();
                                rep.reply = msg.b;
                                rep.have_reply = true;
                                shared.reply_cv.notify_all();
                            }
                            PVG_FWD_INTERRUPT if msg.arg < 32 => {
                                pending_irqs |= 1u32 << msg.arg;
                            }
                            _ => {}
                        }
                    }
                    if pos > 0 {
                        let rem = filled - pos;
                        if rem > 0 {
                            buf.copy_within(pos..filled, 0);
                        }
                        filled = rem;
                    }
                    while pending_irqs != 0 {
                        let vec = pending_irqs.trailing_zeros();
                        pending_irqs &= pending_irqs - 1;
                        shared.raise_interrupt(vec);
                    }
                } else if rc == 0 {
                    break 'outer;
                } else {
                    let err = io::Error::last_os_error();
                    match err.kind() {
                        ErrorKind::Interrupted => continue,
                        ErrorKind::WouldBlock => break,
                        _ => break 'outer,
                    }
                }
            }
        }
    }

    if !shared.shutting_down.load(Ordering::Acquire) {
        shared.mark_lost();
    }
}
