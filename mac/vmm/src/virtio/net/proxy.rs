// SPDX-License-Identifier: GPL-2.0-or-later
//! Outbound UDP/DNS NAT, outbound TCP proxying, and inbound `hostfwd` TCP listeners for `NetStack`.

use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, UdpSocket};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use smoltcp::socket::tcp::{self, Socket as TcpSocket, State as TcpState};
use smoltcp::wire::{IpAddress, IpListenEndpoint, Ipv4Address};

use super::stack::{MAX_TCP_CONNS, NetStack, TcpProxy, UdpFlow};
use super::sys::{ConnectStatus, check_connect_status, connect_nonblocking_ipv4};
use super::{DNS_IP, GATEWAY_IP, GUEST_IP};

const TCP_BUF_SIZE: usize = 65_536;
const UDP_NAT_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const DNS_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_UDP_FLOWS: usize = 256;

impl NetStack {
    pub(super) fn handle_udp_outbound(
        &mut self,
        guest_port: u16,
        dst_ip: Ipv4Address,
        dst_port: u16,
        payload: &[u8],
        is_dns: bool,
    ) {
        let key = (guest_port, dst_ip, dst_port);
        if !self.udp_flows.contains_key(&key) {
            if self.udp_flows.len() >= MAX_UDP_FLOWS {
                self.reap_idle_udp();
                if self.udp_flows.len() >= MAX_UDP_FLOWS {
                    return;
                }
            }
            let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)) else {
                return;
            };
            if sock.set_nonblocking(true).is_err() {
                return;
            }
            self.kq.add(sock.as_raw_fd(), libc::EVFILT_READ, 0);
            self.udp_flows.insert(
                key,
                UdpFlow {
                    sock,
                    guest_port,
                    remote_ip: dst_ip,
                    remote_port: dst_port,
                    is_dns,
                    last_active: Instant::now(),
                },
            );
        }

        if let Some(flow) = self.udp_flows.get_mut(&key) {
            flow.last_active = Instant::now();
            let target = if is_dns {
                SocketAddr::V4(self.dns_server)
            } else {
                let o = dst_ip.octets();
                SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(o[0], o[1], o[2], o[3]), dst_port))
            };
            let _ = flow.sock.send_to(payload, target);
        }
    }

    pub(super) fn poll_udp_reads(&mut self) {
        let mut buf = vec![0u8; usize::from(self.cfg.mtu).max(2048)];
        let mut replies: Vec<(Ipv4Address, u16, u16, Vec<u8>)> = Vec::new();
        for flow in self.udp_flows.values_mut() {
            loop {
                match flow.sock.recv_from(&mut buf) {
                    Ok((n, _from)) => {
                        flow.last_active = Instant::now();
                        let src_ip = if flow.is_dns { DNS_IP } else { flow.remote_ip };
                        replies.push((src_ip, flow.remote_port, flow.guest_port, buf[..n].to_vec()));
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
        }
        let dst_mac = self.guest_mac;
        for (src_ip, src_port, dst_port, payload) in replies {
            self.emit_udp_frame(dst_mac, src_ip, src_port, GUEST_IP, dst_port, &payload);
        }
    }

    pub(super) fn reap_idle_udp(&mut self) {
        let now = Instant::now();
        let kq_raw = self.kq.raw();
        self.udp_flows.retain(|_, flow| {
            let limit = if flow.is_dns { DNS_IDLE_TIMEOUT } else { UDP_NAT_IDLE_TIMEOUT };
            let alive = now.saturating_duration_since(flow.last_active) < limit;
            if !alive {
                let ev = libc::kevent {
                    ident: flow.sock.as_raw_fd() as usize,
                    filter: libc::EVFILT_READ,
                    flags: libc::EV_DELETE,
                    fflags: 0,
                    data: 0,
                    udata: core::ptr::null_mut(),
                };
                unsafe {
                    libc::kevent(kq_raw, &ev, 1, core::ptr::null_mut(), 0, core::ptr::null());
                }
            }
            alive
        });
    }

    pub(super) fn open_outbound_tcp(&mut self, dst_ip: Ipv4Address, dport: u16) {
        let o = dst_ip.octets();
        let Ok((stream, connecting)) = connect_nonblocking_ipv4(Ipv4Addr::new(o[0], o[1], o[2], o[3]), dport)
        else {
            return;
        };
        let host_fd = stream.as_raw_fd();
        let mut sock = TcpSocket::new(
            tcp::SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
            tcp::SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
        );
        if sock.listen(IpListenEndpoint { addr: Some(IpAddress::Ipv4(dst_ip)), port: dport }).is_err() {
            return;
        }
        let handle = self.sockets.add(sock);
        self.kq.add(host_fd, libc::EVFILT_READ, 0);
        if connecting {
            self.kq.add(host_fd, libc::EVFILT_WRITE, 0);
        }
        self.tcp_proxies.push(TcpProxy {
            handle,
            host: stream,
            host_fd,
            connecting,
            host_eof: false,
            guest_eof: false,
            read_interest: true,
            write_interest: connecting,
        });
    }

    pub(super) fn accept_hostfwds(&mut self) {
        let mut accepted: Vec<(TcpStream, u16)> = Vec::new();
        for l in &self.listeners {
            loop {
                match l.listener.accept() {
                    Ok((stream, _peer)) => {
                        let _ = stream.set_nonblocking(true);
                        let _ = stream.set_nodelay(true);
                        accepted.push((stream, l.guest_port));
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
        }

        for (stream, guest_port) in accepted {
            if self.tcp_proxies.len() >= MAX_TCP_CONNS {
                continue;
            }
            let local_port = self.alloc_ephemeral_port();
            let mut sock = TcpSocket::new(
                tcp::SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
                tcp::SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
            );
            if sock.connect(self.iface.context(), (GUEST_IP, guest_port), (GATEWAY_IP, local_port)).is_err() {
                continue;
            }
            let host_fd = stream.as_raw_fd();
            let handle = self.sockets.add(sock);
            self.kq.add(host_fd, libc::EVFILT_READ, 0);
            self.tcp_proxies.push(TcpProxy {
                handle,
                host: stream,
                host_fd,
                connecting: false,
                host_eof: false,
                guest_eof: false,
                read_interest: true,
                write_interest: false,
            });
        }
    }

    pub(super) fn pump_tcp_proxies(&mut self) {
        let mut tmp = [0u8; 16_384];
        let mut remove_indices = Vec::new();

        for (idx, proxy) in self.tcp_proxies.iter_mut().enumerate() {
            if proxy.connecting {
                match check_connect_status(proxy.host_fd) {
                    ConnectStatus::Pending => continue,
                    ConnectStatus::Connected => {
                        proxy.connecting = false;
                        if proxy.write_interest {
                            self.kq.del(proxy.host_fd, libc::EVFILT_WRITE);
                            proxy.write_interest = false;
                        }
                    }
                    ConnectStatus::Failed => {
                        self.sockets.get_mut::<TcpSocket>(proxy.handle).abort();
                        remove_indices.push(idx);
                        continue;
                    }
                }
            }

            let sock = self.sockets.get_mut::<TcpSocket>(proxy.handle);
            let state = sock.state();

            // 1. Guest -> Host (`smoltcp` recv -> BSD `TcpStream::write`).
            let mut want_write = false;
            while sock.can_recv() {
                let mut wrote_any = false;
                let mut host_err = false;
                let _ = sock.recv(|data| {
                    if data.is_empty() {
                        return (0, ());
                    }
                    match proxy.host.write(data) {
                        Ok(0) => {
                            host_err = true;
                            (0, ())
                        }
                        Ok(n) => {
                            wrote_any = true;
                            (n, ())
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            want_write = true;
                            (0, ())
                        }
                        Err(_) => {
                            host_err = true;
                            (0, ())
                        }
                    }
                });
                if host_err {
                    sock.abort();
                    break;
                }
                if !wrote_any {
                    break;
                }
            }
            if want_write && !proxy.write_interest {
                self.kq.add(proxy.host_fd, libc::EVFILT_WRITE, 0);
                proxy.write_interest = true;
            } else if !want_write && proxy.write_interest {
                self.kq.del(proxy.host_fd, libc::EVFILT_WRITE);
                proxy.write_interest = false;
            }

            // Guest half-closed (FIN received).
            if !proxy.guest_eof
                && matches!(
                    state,
                    TcpState::CloseWait
                        | TcpState::LastAck
                        | TcpState::Closing
                        | TcpState::TimeWait
                        | TcpState::Closed
                )
            {
                proxy.guest_eof = true;
                let _ = proxy.host.shutdown(std::net::Shutdown::Write);
            }

            // 2. Host -> Guest (BSD `TcpStream::read` -> `smoltcp` send).
            if !proxy.host_eof && sock.can_send() {
                loop {
                    let space = sock.send_capacity().saturating_sub(sock.send_queue());
                    if space == 0 {
                        break;
                    }
                    let want = space.min(tmp.len());
                    match proxy.host.read(&mut tmp[..want]) {
                        Ok(0) => {
                            proxy.host_eof = true;
                            if proxy.read_interest {
                                self.kq.del(proxy.host_fd, libc::EVFILT_READ);
                                proxy.read_interest = false;
                            }
                            sock.close();
                            break;
                        }
                        Ok(n) => {
                            let _ = sock.send_slice(&tmp[..n]);
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                        Err(_) => {
                            proxy.host_eof = true;
                            if proxy.read_interest {
                                self.kq.del(proxy.host_fd, libc::EVFILT_READ);
                                proxy.read_interest = false;
                            }
                            sock.abort();
                            break;
                        }
                    }
                }
            }

            // Pause EVFILT_READ while smoltcp's send buffer is full so kevent does not busy-spin.
            if !proxy.host_eof {
                let want_read = sock.can_send() && sock.send_queue() < sock.send_capacity();
                if want_read && !proxy.read_interest {
                    self.kq.add(proxy.host_fd, libc::EVFILT_READ, 0);
                    proxy.read_interest = true;
                } else if !want_read && proxy.read_interest {
                    self.kq.del(proxy.host_fd, libc::EVFILT_READ);
                    proxy.read_interest = false;
                }
            }

            let final_state = sock.state();
            if final_state == TcpState::Closed {
                remove_indices.push(idx);
            }
        }

        for idx in remove_indices.into_iter().rev() {
            let proxy = self.tcp_proxies.swap_remove(idx);
            if proxy.read_interest {
                self.kq.del(proxy.host_fd, libc::EVFILT_READ);
            }
            if proxy.write_interest {
                self.kq.del(proxy.host_fd, libc::EVFILT_WRITE);
            }
            self.sockets.remove(proxy.handle);
        }
    }
}
