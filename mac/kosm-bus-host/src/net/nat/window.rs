// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Tells a guest of a little less room than smoltcp has, so that none of it is ever taken back.
//!
//! A window goes over the wire in steps, of 32 bytes for a buffer of 1 MiB, and smoltcp 0.14 rounds it down each
//! time. So with a buffer that is nearly full, the end that it announces moves back by up to a step less a byte. A
//! guest may have sent these bytes already. smoltcp then cuts them off, and the guest has to send them again after a
//! while. It also drops every ACK of the guest, as that comes from behind the window, with what it acknowledges and
//! the room it offers. For as long as the program on the host read nothing, the guest got nothing more either.
//!
//! The end that smoltcp goes by is always less than a step before the end of the buffer. So with one step less in
//! every announcement the guest stays before it, whatever smoltcp rounds later. This doesn't hold after a keep-alive
//! or a probe of a closed window: they announce the room of now, but smoltcp goes on with what it announced before.

use crate::net::dhcp_dns::{ETH_HLEN, ETH_P_IP, ETH_P_IPV6, IPPROTO_TCP};

/// Takes a step off the window in a frame that smoltcp sends, if it is a TCP segment that has one.
pub(super) fn keep_a_step_back(frame: &mut [u8]) {
    let Some((ethernet, ip)) = frame.split_at_mut_checked(ETH_HLEN) else { return };
    let header = match u16::from_be_bytes([ethernet[12], ethernet[13]]) {
        ETH_P_IP if ip.len() >= 20 && ip[9] == IPPROTO_TCP => usize::from(ip[0] & 0x0f) * 4,
        ETH_P_IPV6 if ip.len() >= 40 && ip[6] == IPPROTO_TCP => 40,
        _ => return,
    };
    let Some(tcp) = ip.get_mut(header..).filter(|tcp| tcp.len() >= 20) else { return };
    let Some(window) = u16::from_be_bytes([tcp[14], tcp[15]]).checked_sub(1) else { return };
    tcp[14..16].copy_from_slice(&window.to_be_bytes());
    // One less there is one more here (RFC 1624). A right sum is never 0xffff, as the addresses are in it. A guest
    // that gets none doesn't look at it.
    let sum = u16::from_be_bytes([tcp[16], tcp[17]]).wrapping_add(1);
    tcp[16..18].copy_from_slice(&sum.to_be_bytes());
}

#[cfg(test)]
#[path = "tests_window.rs"]
mod tests;
