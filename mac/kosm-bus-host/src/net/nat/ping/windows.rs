// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The guest's pings of other machines, on Windows, where only an administrator may open an ICMP socket.
//! `iphlpapi` sends an echo request for anyone, and sets an event when the answer has come or the time is
//! up. So each request is an entry of its own here, with the event as its descriptor.
//!
//! Windows can't be asked to give a request up, and writes to its buffers until it is over. One whose answer
//! nobody wants any more, after a reset for example, is kept with the others in [`GivenUp`] until then.

use super::tags::{TAG_ICMP_PING, make_tag};
use super::{ConnectionInstant, NetEngine};
use crate::fd::{AsRawFd, OwnedFd};
use crate::net::dhcp_dns::{GW_MAC, build_ipv4_icmp_frame};
use crate::shm::new_event;
use std::io;
use std::net::Ipv4Addr;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::null;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use windows_sys::Win32::Foundation::{ERROR_IO_PENDING, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    ICMP_ECHO_REPLY, IP_SUCCESS, IcmpCloseHandle, IcmpCreateFile, IcmpParseReplies, IcmpSendEcho2,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Threading::WaitForSingleObject;

const ECHO_REPLY: u8 = 0;
const ICMP_HEADER: usize = 8;
/// How long an answer is waited for.
const PATIENCE: Duration = Duration::from_secs(5);
/// How many requests of one guest Windows may work on, those given up included. More are not sent. Each has
/// memory for two packets and an event, of which the poller takes 63 for everything.
const MOST_IN_FLIGHT: usize = 16;

pub(super) struct IcmpPingEntry {
    pub(super) id: usize,
    /// Set when the request is over.
    pub(super) fd: OwnedFd,
    echo: Echo,
    pub(super) guest_ip: Ipv4Addr,
    pub(super) target_ip: Ipv4Addr,
    pub(super) orig_ident: u16,
    sequence: [u8; 2],
    pub(super) last_used: ConnectionInstant,
}

/// A request Windows works on. It writes to `reply` until the event is set, so this may only be dropped
/// after that.
struct Request {
    icmp: isize,
    event: OwnedHandle,
    data: Vec<u8>,
    /// In words of 8 bytes, as what is written there has pointers in it.
    reply: Vec<u64>,
}

impl Request {
    /// One that isn't sent yet, with an event of its own.
    fn new(data: &[u8]) -> io::Result<Self> {
        // What the documentation asks for: a reply with its data, an ICMP error, and the status block.
        let room = size_of::<ICMP_ECHO_REPLY>() + data.len() + ICMP_HEADER + size_of::<IO_STATUS_BLOCK>();
        let event = new_event()?;
        // SAFETY: it takes nothing.
        let icmp = unsafe { IcmpCreateFile() };
        if icmp == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let (icmp, reply) = (icmp as isize, vec![0; room.div_ceil(size_of::<u64>())]);
        Ok(Self { icmp, event, data: data.to_vec(), reply })
    }

    fn over(&self) -> bool {
        // SAFETY: no memory is passed, and the event is open for as long as this is.
        unsafe { WaitForSingleObject(self.event.as_raw_handle().cast(), 0) == WAIT_OBJECT_0 }
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        // SAFETY: our own handle, which nothing uses after this. It doesn't wait, as the request is over or
        // was never sent.
        unsafe { IcmpCloseHandle(self.icmp as HANDLE) };
    }
}

/// The requests of a guest that are under way and that nobody waits for any more.
#[derive(Default)]
pub(super) struct GivenUp(Mutex<Vec<Request>>);

impl GivenUp {
    /// Those that are still not over. The others are freed.
    fn left(&self) -> MutexGuard<'_, Vec<Request>> {
        let mut requests = self.0.lock().unwrap_or_else(|e| e.into_inner());
        requests.retain(|request| !request.over());
        requests
    }
}

impl Drop for GivenUp {
    fn drop(&mut self) {
        // The NAT ends, and in a helper the process does. These few are left to Windows, so that nobody
        // waits for them.
        self.left().drain(..).for_each(std::mem::forget);
    }
}

/// A request whose answer is wanted.
struct Echo {
    /// `None` only while this is dropped.
    request: Option<Request>,
    given_up: Arc<GivenUp>,
}

impl Drop for Echo {
    fn drop(&mut self) {
        self.given_up.left().extend(self.request.take().filter(|request| !request.over()));
    }
}

impl Echo {
    fn send(target: Ipv4Addr, data: &[u8], given_up: &Arc<GivenUp>) -> io::Result<Self> {
        let len = u16::try_from(data.len()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let mut request = Request::new(data)?;
        // SAFETY: both buffers have the lengths given, and stay where they are until the event is set, see
        // `Request`. There are no options.
        let answers = unsafe {
            IcmpSendEcho2(
                request.icmp as HANDLE,
                request.event.as_raw_handle().cast(),
                None,
                null(),
                u32::from_ne_bytes(target.octets()),
                request.data.as_ptr().cast(),
                len,
                null(),
                request.reply.as_mut_ptr().cast(),
                size_of_val(request.reply.as_slice()) as u32,
                PATIENCE.as_millis() as u32,
            )
        };
        let err = io::Error::last_os_error();
        if answers != 0 || err.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
            // It isn't under way, so there is nothing to wait for.
            return Err(err);
        }
        Ok(Self { request: Some(request), given_up: Arc::clone(given_up) })
    }

    /// The data of the answer, if one has come from `target`.
    fn answer(&mut self, target: Ipv4Addr) -> Option<&[u8]> {
        let request = self.request.as_mut().filter(|request| request.over())?;
        let bytes = size_of_val(request.reply.as_slice());
        let start = request.reply.as_mut_ptr();
        // SAFETY: the request is over, so the buffer is this thread's alone.
        if unsafe { IcmpParseReplies(start.cast(), bytes as u32) } == 0 {
            return None;
        }
        // SAFETY: the buffer begins with a reply when there is one, and is aligned for it.
        let reply = unsafe { start.cast::<ICMP_ECHO_REPLY>().read() };
        if reply.Status != IP_SUCCESS || reply.Address.to_ne_bytes() != target.octets() {
            return None;
        }
        let at = (reply.Data as usize).checked_sub(start as usize)?;
        let len = usize::from(reply.DataSize);
        if at.checked_add(len)? > bytes {
            return None;
        }
        // SAFETY: inside of the buffer, as was just checked.
        Some(unsafe { std::slice::from_raw_parts(start.cast::<u8>().add(at), len) })
    }
}

impl NetEngine {
    pub(super) fn forward_guest_icmp_v4(&mut self, src_ip: Ipv4Addr, dst_ip: Ipv4Addr, icmp_pkt: &[u8]) {
        let Some((header, data)) = icmp_pkt.split_at_checked(ICMP_HEADER) else { return };
        if self.icmp_by_id.len() + self.pings_given_up.left().len() >= MOST_IN_FLIGHT
            || self.total_nat_sockets() >= self.budget.total_sockets
            || self.reach.interface().is_some()
        {
            return;
        }
        let id = self.alloc_id();
        let Ok(echo) = Echo::send(dst_ip, data, &self.pings_given_up) else { return };
        // A handle of the poller's own, as the request may keep its event for longer.
        let Some(Ok(event)) = echo.request.as_ref().map(|request| request.event.try_clone()) else { return };
        let entry = IcmpPingEntry {
            id,
            fd: OwnedFd::Handle(event),
            echo,
            guest_ip: src_ip,
            target_ip: dst_ip,
            orig_ident: u16::from_be_bytes([header[4], header[5]]),
            sequence: [header[6], header[7]],
            last_used: ConnectionInstant::now(),
        };
        if self.kq.add_read(entry.fd.as_raw_fd(), make_tag(TAG_ICMP_PING, id)).is_ok() {
            self.icmp_by_id.insert(id, entry);
        }
    }

    pub(super) fn read_icmp_ping(&mut self, id: usize) {
        let Some(mut entry) = self.icmp_by_id.remove(&id) else { return };
        self.kq.delete_read(entry.fd.as_raw_fd());
        let Some(data) = entry.echo.answer(entry.target_ip) else { return };

        let mut reply = vec![0; ICMP_HEADER];
        reply[0] = ECHO_REPLY;
        reply[4..6].copy_from_slice(&entry.orig_ident.to_be_bytes());
        reply[6..8].copy_from_slice(&entry.sequence);
        reply.extend_from_slice(data);
        self.ip_id = self.ip_id.wrapping_add(1);
        if let Some(frame) = build_ipv4_icmp_frame(
            GW_MAC,
            self.guest_mac,
            entry.target_ip,
            entry.guest_ip,
            self.ip_id,
            0,
            &reply,
        ) {
            self.dev.tx_sink.send_frame(&frame);
        }
    }
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
