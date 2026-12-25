// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Forwards whose sockets another process opened. A net helper in a container can listen on `127.0.0.1` too,
//! but Windows lets nobody outside of the container connect there. It asks whose container it is only when a
//! socket is bound, so one from outside works.

use super::sockets::{open_tcp_listener_at, shared_with, take_shared};
use super::{HostFwdTcpListener, HostFwdUdpSocket, PreboundHostFwds};
use crate::NetHostFwd;
use crate::fd::AsRawFd;
use std::collections::HashMap;
use std::io;
use std::net::Ipv4Addr;

/// Whether `port` can be listened on at `address` now, by listening there as a forward does.
pub fn can_listen(address: Ipv4Addr, port: u16) -> bool {
    open_tcp_listener_at(address, port).is_ok()
}

impl PreboundHostFwds {
    /// As [`Self::bind`], with the TCP forwards from `ports` listened for at `address`, where other devices may
    /// reach them. The others stay on `127.0.0.1`.
    pub(crate) fn bind_for_others(
        host_fwds: &[NetHostFwd],
        address: Ipv4Addr,
        ports: &[u16],
    ) -> io::Result<Self> {
        let mut all = Self { tcp: Vec::new(), udp: Vec::new(), bound_ports: Vec::new() };
        for fwd in host_fwds {
            if !fwd.udp && ports.contains(&fwd.host_port) {
                let (fd, port) = open_tcp_listener_at(address, fwd.host_port)?;
                all.tcp.push(HostFwdTcpListener { fd, guest_port: fwd.guest_port });
                all.bound_ports.push((port, false));
            } else {
                let here = Self::bind(std::slice::from_ref(fwd))?;
                all.tcp.extend(here.tcp);
                all.udp.extend(here.udp);
                all.bound_ports.extend(here.bound_ports);
            }
        }
        Ok(all)
    }

    /// What the process with this id takes the sockets with, in the forwards' order. Each is good for one
    /// socket, and only while this one still has its own.
    pub(crate) fn shared_with(&self, process: u32) -> io::Result<Vec<String>> {
        let (mut tcp, mut udp) = (self.tcp.iter(), self.udp.iter());
        self.bound_ports
            .iter()
            .map(|(_, is_udp)| {
                let fd = if *is_udp { udp.next().map(|u| &u.fd) } else { tcp.next().map(|t| &t.fd) };
                shared_with(fd.expect("each port has its socket").as_raw_fd(), process)
            })
            .collect()
    }

    /// The forwards over sockets that the process which opened them shared with this one. Their ports are
    /// known by then, so none may be 0.
    pub(crate) fn taken(host_fwds: &[NetHostFwd], sockets: &[String]) -> io::Result<Self> {
        if host_fwds.len() != sockets.len() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "not one socket for each forward"));
        }
        let mut taken = Self { tcp: Vec::new(), udp: Vec::new(), bound_ports: Vec::new() };
        for (fwd, socket) in host_fwds.iter().zip(sockets) {
            let (fd, guest_port) = (take_shared(socket)?, fwd.guest_port);
            taken.bound_ports.push((fwd.host_port, fwd.udp));
            if fwd.udp {
                taken.udp.push(HostFwdUdpSocket { fd, guest_port, sessions: HashMap::new() });
            } else {
                taken.tcp.push(HostFwdTcpListener { fd, guest_port });
            }
        }
        Ok(taken)
    }
}
