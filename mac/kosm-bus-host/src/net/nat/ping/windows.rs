// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The guest's pings of other machines, on Windows, where only an administrator may open an ICMP socket.
//! `iphlpapi` sends an echo request for anyone, and sets an event when the answer has come or the time is
//! up. So each request is an entry of its own here, with the event as its descriptor.

use super::NetEngine;
use super::tags::{TAG_ICMP_PING, make_tag};
use crate::fd::{AsRawFd, OwnedFd};
use crate::net::dhcp_dns::{GW_MAC, build_ipv4_icmp_frame};
use crate::shm::new_event;
use std::io;
use std::net::Ipv4Addr;
use std::ptr::null;
use std::time::{Duration, Instant};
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
/// Each has an event, and the poller has 63 for everything. More than these are not sent.
const MOST_IN_FLIGHT: usize = 16;
/// How long Windows may take to give up a request whose answer nobody wants any more.
const CANCEL_PATIENCE_MS: u32 = 1000;

pub(super) struct IcmpPingEntry {
    pub(super) id: usize,
    /// Set when the request is over.
    pub(super) fd: OwnedFd,
    echo: Echo,
    pub(super) guest_ip: Ipv4Addr,
    pub(super) target_ip: Ipv4Addr,
    pub(super) orig_ident: u16,
    sequence: [u8; 2],
    pub(super) last_used: Instant,
}

/// A request Windows works on. It writes to `reply` until the event is set.
struct Echo {
    icmp: isize,
    event: isize,
    request: Vec<u8>,
    /// In words of 8 bytes, as what is written there has pointers in it.
    reply: Vec<u64>,
}

impl Echo {
    fn send(target: Ipv4Addr, data: &[u8], event: HANDLE) -> io::Result<Self> {
        let request_len =
            u16::try_from(data.len()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // What the documentation asks for: a reply with its data, an ICMP error, and the status block.
        let room = size_of::<ICMP_ECHO_REPLY>() + data.len() + ICMP_HEADER + size_of::<IO_STATUS_BLOCK>();
        // SAFETY: it takes nothing.
        let icmp = unsafe { IcmpCreateFile() };
        if icmp == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let mut echo = Self {
            icmp: icmp as isize,
            event: event as isize,
            request: data.to_vec(),
            reply: vec![0; room.div_ceil(size_of::<u64>())],
        };
        // SAFETY: both buffers have the lengths given, and stay where they are until the event is set, see
        // `drop`. There are no options.
        let answers = unsafe {
            IcmpSendEcho2(
                icmp,
                event,
                None,
                null(),
                u32::from_ne_bytes(target.octets()),
                echo.request.as_ptr().cast(),
                request_len,
                null(),
                echo.reply.as_mut_ptr().cast(),
                size_of_val(echo.reply.as_slice()) as u32,
                PATIENCE.as_millis() as u32,
            )
        };
        let err = io::Error::last_os_error();
        if answers == 0 && err.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
            // It isn't under way, so there is nothing to wait for.
            echo.event = 0;
            return Err(err);
        }
        Ok(echo)
    }

    fn over(&self, patience_ms: u32) -> bool {
        // SAFETY: the entry's event, which is open for as long as this is.
        self.event == 0 || unsafe { WaitForSingleObject(self.event as HANDLE, patience_ms) } == WAIT_OBJECT_0
    }

    /// The data of the answer, if one has come from `target`.
    fn answer(&mut self, target: Ipv4Addr) -> Option<&[u8]> {
        if !self.over(0) {
            return None;
        }
        let bytes = size_of_val(self.reply.as_slice());
        let start = self.reply.as_mut_ptr();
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

impl Drop for Echo {
    fn drop(&mut self) {
        // SAFETY: our own handle. Closing it makes Windows give up a request that is still under way.
        unsafe { IcmpCloseHandle(self.icmp as HANDLE) };
        if !self.over(CANCEL_PATIENCE_MS) {
            // Better lost than written to when it is something else.
            std::mem::forget(std::mem::take(&mut self.reply));
            std::mem::forget(std::mem::take(&mut self.request));
        }
    }
}

impl NetEngine {
    pub(super) fn forward_guest_icmp_v4(&mut self, src_ip: Ipv4Addr, dst_ip: Ipv4Addr, icmp_pkt: &[u8]) {
        let Some((header, data)) = icmp_pkt.split_at_checked(ICMP_HEADER) else { return };
        if self.icmp_by_id.len() >= MOST_IN_FLIGHT
            || self.total_nat_sockets() >= self.budget.total_sockets
            || self.reach.interface().is_some()
        {
            return;
        }
        let Ok(event) = new_event().map(OwnedFd::Handle) else { return };
        let id = self.alloc_id();
        let Ok(echo) = Echo::send(dst_ip, data, event.as_raw_fd().handle()) else { return };
        let entry = IcmpPingEntry {
            id,
            fd: event,
            echo,
            guest_ip: src_ip,
            target_ip: dst_ip,
            orig_ident: u16::from_be_bytes([header[4], header[5]]),
            sequence: [header[6], header[7]],
            last_used: Instant::now(),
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
