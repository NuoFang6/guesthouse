// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Forwards whose sockets another process opened. A net helper in a container can listen on `127.0.0.1` too,
//! but Windows lets nobody outside of the container connect there. It asks whose container it is only when a
//! socket is bound, so one from outside works.

use super::sockets::{shared_with, take_shared};
use super::{HostFwdTcpListener, HostFwdUdpSocket, PreboundHostFwds};
use crate::NetHostFwd;
use crate::fd::AsRawFd;
use std::collections::HashMap;
use std::io;

impl PreboundHostFwds {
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
