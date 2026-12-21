// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Synchronous pre-connected client for `guesthouse-kosm-helper usb-helper`.
//! Safe to call inside `guesthouse-vmm`'s strict `(deny default)` Seatbelt sandbox.

use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Mutex;

use super::proto::{UsbRequest, UsbResponse, read_frame, write_frame};
use super::{UsbControlReply, UsbDeviceSpeed, UsbTransferReply};

/// Thread-safe client communicating over one pre-connected `usb-sup.sock` stream.
pub struct UsbHelperClient {
    stream: Mutex<UnixStream>,
}

impl UsbHelperClient {
    /// Connect to `socket_path` (must be called BEFORE entering strict Seatbelt confinement).
    pub fn connect(socket_path: &Path) -> io::Result<Self> {
        let stream = UnixStream::connect(socket_path)?;
        // SAFETY: `stream` is a live Unix socket descriptor.
        unsafe {
            libc::fcntl(stream.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        }
        Ok(Self { stream: Mutex::new(stream) })
    }

    fn call(&self, req: &UsbRequest) -> Result<UsbResponse, String> {
        let payload = req.encode().map_err(|e| format!("encode usb request: {e}"))?;
        let mut stream = self.stream.lock().unwrap_or_else(|e| e.into_inner());
        write_frame(&mut *stream, &payload).map_err(|e| format!("usb-helper write failed: {e}"))?;
        let raw = read_frame(&mut *stream)
            .map_err(|e| format!("usb-helper read failed: {e}"))?
            .ok_or_else(|| "usb-helper closed connection".to_owned())?;
        UsbResponse::decode(&raw).map_err(|e| format!("decode usb response: {e}"))
    }

    pub fn open(
        &self,
        device_id: &str,
        vendor_id: u16,
        product_id: u16,
    ) -> Result<(u32, UsbDeviceSpeed), String> {
        match self.call(&UsbRequest::Open { device_id: device_id.to_owned(), vendor_id, product_id })? {
            UsbResponse::Opened { handle, speed } => Ok((handle, speed)),
            UsbResponse::Err(e) => Err(e),
            other => Err(format!("unexpected usb-helper reply to open: {other:?}")),
        }
    }

    pub fn close(&self, handle: u32) {
        let _ = self.call(&UsbRequest::Close { handle });
    }

    pub fn reset(&self, handle: u32) -> Result<(), String> {
        match self.call(&UsbRequest::Reset { handle })? {
            UsbResponse::Ok => Ok(()),
            UsbResponse::Err(e) => Err(e),
            other => Err(format!("unexpected usb-helper reply to reset: {other:?}")),
        }
    }

    pub fn control(&self, handle: u32, setup: [u8; 8], data_out: &[u8]) -> Result<UsbControlReply, String> {
        match self.call(&UsbRequest::Control { handle, setup, data_out: data_out.to_vec() })? {
            UsbResponse::Data(d) => Ok(UsbControlReply::DataIn(d)),
            UsbResponse::Ok => Ok(UsbControlReply::Ack),
            UsbResponse::Stall => Ok(UsbControlReply::Stall),
            UsbResponse::Err(e) => Err(e),
            other => Err(format!("unexpected usb-helper reply to control: {other:?}")),
        }
    }

    pub fn transfer(
        &self,
        handle: u32,
        ep_addr: u8,
        data_out: &[u8],
        max_in_len: usize,
    ) -> Result<UsbTransferReply, String> {
        match self.call(&UsbRequest::Transfer {
            handle,
            ep_addr,
            data_out: data_out.to_vec(),
            max_in_len: max_in_len.min(u32::MAX as usize) as u32,
        })? {
            UsbResponse::Data(d) => Ok(UsbTransferReply::Data(d)),
            UsbResponse::Nak => Ok(UsbTransferReply::Nak),
            UsbResponse::Stall => Ok(UsbTransferReply::Stall),
            UsbResponse::Err(e) => Err(e),
            other => Err(format!("unexpected usb-helper reply to transfer: {other:?}")),
        }
    }
}
