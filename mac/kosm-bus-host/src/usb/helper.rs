// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Out-of-process `usb-helper` Unix-socket server (`0600`, `getpeereid` same-UID check).

use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, ErrorKind};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use super::proto::{UsbRequest, UsbResponse, read_frame, write_frame};
use super::{UsbControlReply, UsbHostBackend, UsbTransferReply};

/// Configuration for [`UsbHelperServer`].
pub struct UsbHelperConfig {
    pub socket_path: PathBuf,
    pub backend: Arc<dyn UsbHostBackend>,
}

/// Stop handle invoked by `SignalRelay` on `SIGTERM`/`SIGINT`/parent death.
#[derive(Clone)]
pub struct UsbHelperStop {
    stop: Arc<AtomicBool>,
    wake_fd: Arc<OwnedFd>,
}

impl UsbHelperStop {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        let b = [1u8];
        // SAFETY: non-blocking write to wake poll().
        unsafe {
            libc::write(self.wake_fd.as_raw_fd(), b.as_ptr().cast(), 1);
        }
    }
}

/// Pre-bound `usb-helper` listener ready to run.
pub struct BoundUsbHelper {
    socket_path: PathBuf,
    listener: UnixListener,
    wake_read: OwnedFd,
    wake_write: Arc<OwnedFd>,
    stop: Arc<AtomicBool>,
    backend: Arc<dyn UsbHostBackend>,
}

impl BoundUsbHelper {
    pub fn bind(cfg: UsbHelperConfig) -> io::Result<Self> {
        if let Some(parent) = cfg.socket_path.parent()
            && !parent.as_os_str().is_empty()
            && !parent.exists()
        {
            DirBuilder::new().recursive(true).mode(0o700).create(parent)?;
        }
        let _ = fs::remove_file(&cfg.socket_path);
        let listener = UnixListener::bind(&cfg.socket_path)?;
        fs::set_permissions(&cfg.socket_path, Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        // SAFETY: `listener` is a live socket descriptor.
        unsafe {
            libc::fcntl(listener.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        }
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: valid 2-int array.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            let _ = fs::remove_file(&cfg.socket_path);
            return Err(io::Error::last_os_error());
        }
        // SAFETY: descriptors returned by `pipe()`.
        let wake_read = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let wake_write = Arc::new(unsafe { OwnedFd::from_raw_fd(fds[1]) });
        for fd in [wake_read.as_raw_fd(), wake_write.as_raw_fd()] {
            unsafe {
                let fl = libc::fcntl(fd, libc::F_GETFL);
                libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }
        Ok(Self {
            socket_path: cfg.socket_path,
            listener,
            wake_read,
            wake_write,
            stop: Arc::new(AtomicBool::new(false)),
            backend: cfg.backend,
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn stop_handle(&self) -> UsbHelperStop {
        UsbHelperStop { stop: Arc::clone(&self.stop), wake_fd: Arc::clone(&self.wake_write) }
    }

    pub fn run(self) -> io::Result<()> {
        let sock = self.socket_path.clone();
        let res = run_loop(self.listener, self.wake_read, self.stop, self.backend);
        let _ = fs::remove_file(&sock);
        res
    }
}

/// Spawnable background `UsbHelperServer` (used by tests).
pub struct UsbHelperServer {
    stop: UsbHelperStop,
    thread: Option<JoinHandle<io::Result<()>>>,
}

impl UsbHelperServer {
    pub fn start(cfg: UsbHelperConfig) -> io::Result<Self> {
        let bound = BoundUsbHelper::bind(cfg)?;
        let stop = bound.stop_handle();
        let thread = thread::Builder::new().name("usb-helper-srv".into()).spawn(move || bound.run())?;
        Ok(Self { stop, thread: Some(thread) })
    }

    pub fn shutdown(&mut self) {
        self.stop.stop();
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for UsbHelperServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn verify_peer_same_uid(stream: &UnixStream) -> bool {
    let mut euid: libc::uid_t = 0;
    let mut egid: libc::gid_t = 0;
    // SAFETY: `stream` is a live Unix socket descriptor.
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut euid, &mut egid) } != 0 {
        return false;
    }
    // SAFETY: `geteuid` has no preconditions.
    euid == unsafe { libc::geteuid() }
}

fn run_loop(
    listener: UnixListener,
    wake_read: OwnedFd,
    stop: Arc<AtomicBool>,
    backend: Arc<dyn UsbHostBackend>,
) -> io::Result<()> {
    while !stop.load(Ordering::Acquire) {
        let mut fds = [
            libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: wake_read.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: `fds` has 2 valid entries.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(io::Error::last_os_error());
        }
        if stop.load(Ordering::Acquire) || (fds[1].revents & libc::POLLIN) != 0 {
            break;
        }
        if (fds[0].revents & libc::POLLIN) == 0 {
            continue;
        }
        let stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e),
        };
        if !verify_peer_same_uid(&stream) {
            continue;
        }
        let _ = stream.set_nonblocking(false);
        serve_client(stream, &wake_read, &stop, backend.as_ref());
    }
    Ok(())
}

fn serve_client(
    mut stream: UnixStream,
    wake_read: &OwnedFd,
    stop: &AtomicBool,
    backend: &dyn UsbHostBackend,
) {
    let mut open_handles = Vec::<u32>::new();
    while !stop.load(Ordering::Acquire) {
        let mut fds = [
            libc::pollfd { fd: stream.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: wake_read.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: `fds` holds 2 valid descriptors; timeout -1 sleeps until client data or shutdown.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if stop.load(Ordering::Acquire) || (fds[1].revents & libc::POLLIN) != 0 {
            break;
        }
        if (fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) == 0 {
            continue;
        }
        let Some(raw) = read_frame(&mut stream).unwrap_or_default() else {
            break;
        };
        let req = match UsbRequest::decode(&raw) {
            Ok(r) => r,
            Err(e) => {
                let _ = UsbResponse::Err(e.to_string()).encode().and_then(|b| write_frame(&mut stream, &b));
                break;
            }
        };
        let resp = match req {
            UsbRequest::Open { device_id, vendor_id, product_id } => {
                match backend.open(&device_id, vendor_id, product_id) {
                    Ok((handle, speed)) => {
                        open_handles.push(handle);
                        UsbResponse::Opened { handle, speed }
                    }
                    Err(e) => UsbResponse::Err(e),
                }
            }
            UsbRequest::Close { handle } => {
                backend.close(handle);
                open_handles.retain(|&h| h != handle);
                UsbResponse::Ok
            }
            UsbRequest::Reset { handle } => match backend.reset(handle) {
                Ok(()) => UsbResponse::Ok,
                Err(e) => UsbResponse::Err(e),
            },
            UsbRequest::Control { handle, setup, data_out } => {
                match backend.control(handle, setup, &data_out) {
                    Ok(UsbControlReply::DataIn(d)) => UsbResponse::Data(d),
                    Ok(UsbControlReply::Ack) => UsbResponse::Ok,
                    Ok(UsbControlReply::Stall) => UsbResponse::Stall,
                    Err(e) => UsbResponse::Err(e),
                }
            }
            UsbRequest::Transfer { handle, ep_addr, data_out, max_in_len } => {
                match backend.transfer(handle, ep_addr, &data_out, max_in_len as usize) {
                    Ok(UsbTransferReply::Data(d)) => UsbResponse::Data(d),
                    Ok(UsbTransferReply::Nak) => UsbResponse::Nak,
                    Ok(UsbTransferReply::Stall) => UsbResponse::Stall,
                    Err(e) => UsbResponse::Err(e),
                }
            }
        };
        if resp.encode().and_then(|b| write_frame(&mut stream, &b)).is_err() {
            break;
        }
    }
    for handle in open_handles {
        backend.close(handle);
    }
}
