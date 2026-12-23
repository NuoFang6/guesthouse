// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Where the camera's pictures come from: a Unix socket of the run folder.

use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, ErrorKind, Read};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use super::CAMERA_FRAME_BYTES;
use crate::pci::xhci::XhciPci;
use crate::pci::xhci::regs::{PORT_CAMERA, SPEED_HIGH};

/// Quiescent pre-bound `<run_dir>/camera.sock` server feeding `UsbUvcCamera` on xHCI Port 3.
pub struct CameraSocketServer {
    socket_path: PathBuf,
    stop: Arc<AtomicBool>,
    wake_write: OwnedFd,
    thread: Option<JoinHandle<()>>,
}

impl CameraSocketServer {
    /// Bind `socket_path` (`0600`, `O_CLOEXEC`) and spawn the quiescent accept/frame thread.
    pub fn start(socket_path: PathBuf, xhci: Arc<XhciPci>) -> io::Result<Self> {
        if let Some(parent) = socket_path.parent()
            && !parent.as_os_str().is_empty()
            && !parent.exists()
        {
            DirBuilder::new().recursive(true).mode(0o700).create(parent)?;
        }
        let _ = fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path)?;
        fs::set_permissions(&socket_path, Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        // SAFETY: `listener` is a live socket descriptor.
        unsafe {
            libc::fcntl(listener.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        }

        let (wake_read, wake_write) = crate::os::create_nonblocking_pipe().inspect_err(|_| {
            let _ = fs::remove_file(&socket_path);
        })?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("xhci-camera".into())
            .spawn(move || serve_camera(listener, wake_read, stop_t, xhci))
            .inspect_err(|_| {
                let _ = fs::remove_file(&socket_path);
            })?;

        Ok(Self { socket_path, stop, wake_write, thread: Some(thread) })
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        crate::os::wake_raw_fd(self.wake_write.as_raw_fd());
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.socket_path);
    }
}

impl Drop for CameraSocketServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn serve_camera(listener: UnixListener, wake_read: OwnedFd, stop: Arc<AtomicBool>, xhci: Arc<XhciPci>) {
    while !stop.load(Ordering::Acquire) {
        let mut fds = [
            libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: wake_read.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: `fds` is valid for 2 entries; timeout -1 sleeps until activity.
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
        if (fds[0].revents & libc::POLLIN) == 0 {
            continue;
        }
        let stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == ErrorKind::WouldBlock => continue,
            Err(_) => break,
        };
        if crate::os::verify_peer_euid(stream.as_raw_fd()).is_err() {
            continue;
        }
        if stream.set_nonblocking(true).is_err() {
            continue;
        }
        xhci.set_port_connected(PORT_CAMERA as u8, Some(SPEED_HIGH));
        read_camera_frames(stream, &wake_read, &stop, &xhci);
        xhci.clear_camera_stream();
        xhci.set_port_connected(PORT_CAMERA as u8, None);
    }
}

fn read_camera_frames(mut stream: UnixStream, wake_read: &OwnedFd, stop: &AtomicBool, xhci: &Arc<XhciPci>) {
    let mut frame = vec![0u8; CAMERA_FRAME_BYTES];
    let mut filled = 0usize;
    while !stop.load(Ordering::Acquire) {
        let mut fds = [
            libc::pollfd { fd: stream.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: wake_read.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: `fds` is valid for 2 entries.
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
        loop {
            match stream.read(&mut frame[filled..]) {
                Ok(0) => return,
                Ok(n) => {
                    filled += n;
                    if filled == CAMERA_FRAME_BYTES {
                        xhci.push_camera_frame(std::mem::replace(&mut frame, vec![0u8; CAMERA_FRAME_BYTES]));
                        filled = 0;
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => return,
            }
        }
    }
}
