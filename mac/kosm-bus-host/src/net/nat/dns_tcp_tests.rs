// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The server has answered before the guest reads any of it.

use super::super::tests_v6::Nat;
use super::{DnsTcpFilter, MAX_DNS_TCP_FRAME_BUF};
use crate::net::dhcp_dns::{DNS_IPV6_ULA, DNS_PORT, ETH_HLEN};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

const TCP: usize = ETH_HLEN + 40;
const WAIT: Duration = Duration::from_secs(10);
const ANSWER: u16 = 3500;

#[test]
fn the_guest_gets_every_answer_even_when_the_server_closes_first() {
    answers_before_close(|server| server.shutdown(std::net::Shutdown::Write).unwrap());
}

#[cfg(unix)]
#[test]
fn the_guest_keeps_the_answers_before_a_reset() {
    use std::os::fd::AsRawFd;
    answers_before_close(|server| {
        let now = libc::linger { l_onoff: 1, l_linger: 0 };
        // SAFETY: the socket is open and the option has the size passed with it.
        let result = unsafe {
            libc::setsockopt(
                server.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_LINGER,
                (&raw const now).cast(),
                size_of_val(&now) as _,
            )
        };
        assert_eq!(result, 0);
    });
}

/// The guest takes nothing while more answers wait than all queues hold. The rest stays with the server's
/// connection, and the NAT sleeps until the guest makes room.
#[test]
fn a_guest_that_takes_no_answers_costs_nothing_and_loses_none() {
    // Of 56 KiB, 32 KiB fit in the two queues and one answer in the input buffer.
    let mut asked = Asked::new(16);
    asked.server_answers();
    asked.server_goes();
    let started = std::time::Instant::now();
    while asked.filter().s2c_in.len() < MAX_DNS_TCP_FRAME_BUF {
        assert!(started.elapsed() < WAIT, "the input buffer did not fill");
        asked.read();
    }
    let mut events = [crate::os_poll::Event::default(); 4];
    let woken = asked.nat.engine.kq.wait(&mut events, Some(Duration::from_millis(200))).unwrap();
    assert_eq!(woken, 0, "the NAT is woken for answers that it has no room for");
    asked.takes_every_answer();
}

fn answers_before_close(end: impl FnOnce(&TcpStream)) {
    // Nine answers fit in the two 16 KiB queues. The tenth has to wait in the input buffer.
    let mut asked = Asked::new(10);
    asked.server_answers();

    // Wait until even the last answer has reached us. A reset could otherwise discard it on the way.
    let started = std::time::Instant::now();
    loop {
        assert!(started.elapsed() < WAIT, "the last answer did not arrive");
        asked.read();
        let filter = asked.filter();
        if filter.pending_tx_ids.len() == 1 && filter.s2c_in.len() == 2 + usize::from(ANSWER) {
            break;
        }
    }
    end(asked.server.as_ref().unwrap());
    asked.server_goes();
    asked.read();
    asked.takes_every_answer();
}

/// A guest that has asked and taken nothing yet, and the server that it asked.
struct Asked {
    nat: Nat,
    id: usize,
    server: Option<TcpStream>,
    answers: Vec<u8>,
    /// The guest's next packet, which acknowledges what it has.
    ack: Vec<u8>,
    /// The number of the byte that the guest waits for.
    next: u32,
}

impl Asked {
    fn new(questions_asked: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut nat = Nat::new(false);
        nat.engine.apply_test_overrides(vec![], Some(vec![listener.local_addr().unwrap()]));
        let id = nat.engine.next_id;
        let mut ack = nat.tcp_pkt(DNS_IPV6_ULA, DNS_PORT, 40_000, 0, 0x02);
        let reply = nat.answers().pop().unwrap();
        let next = u32::from_be_bytes(reply[TCP + 4..TCP + 8].try_into().unwrap()).wrapping_add(1);
        ack[TCP + 4..TCP + 8].copy_from_slice(&1u32.to_be_bytes());
        ack[TCP + 8..TCP + 12].copy_from_slice(&next.to_be_bytes());
        ack[TCP + 13] = 0x10;
        ack[TCP + 14..TCP + 16].copy_from_slice(&32768u16.to_be_bytes());

        let mut questions = Vec::new();
        let mut answers = Vec::new();
        for number in 1..=questions_asked {
            let mut query = number.to_be_bytes().to_vec();
            query.extend_from_slice(b"\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x01a\x00\x00\x01\x00\x01");
            questions.extend((query.len() as u16).to_be_bytes());
            questions.extend(&query);
            query[2] |= 0x80;
            query.resize(usize::from(ANSWER), 0);
            answers.extend(ANSWER.to_be_bytes());
            answers.extend(query);
        }
        let mut ask = ack.clone();
        ask.extend(&questions);
        ask[ETH_HLEN + 4..ETH_HLEN + 6].copy_from_slice(&(20 + questions.len() as u16).to_be_bytes());
        nat.engine.process_guest_frame(&ask);
        nat.answers();
        nat.engine.pump_ready_tcp_conns();
        assert!(nat.engine.tcp_conns[&id].host_fd.is_some());
        let (mut server, _) = listener.accept().unwrap();
        nat.engine.handle_tcp_host_event(id, true);
        nat.engine.pump_ready_tcp_conns();
        server.set_read_timeout(Some(WAIT)).unwrap();
        let mut got = vec![0; questions.len()];
        server.read_exact(&mut got).unwrap();
        assert_eq!(got, questions);
        server.set_write_timeout(Some(WAIT)).unwrap();
        ack[TCP + 4..TCP + 8].copy_from_slice(&(1 + questions.len() as u32).to_be_bytes());
        Self { nat, id, server: Some(server), answers, ack, next }
    }

    fn filter(&self) -> &DnsTcpFilter {
        self.nat.engine.tcp_conns[&self.id].dns_filter.as_ref().unwrap()
    }

    fn server_answers(&mut self) {
        self.server.as_mut().unwrap().write_all(&self.answers).unwrap();
    }

    fn server_goes(&mut self) {
        self.server = None;
    }

    /// Waits until the NAT is woken for the server, and lets it read.
    fn read(&mut self) {
        assert!(self.reads_within(WAIT), "nothing came from the server");
    }

    fn reads_within(&mut self, patience: Duration) -> bool {
        let mut events = [crate::os_poll::Event::default(); 4];
        let woken = self.nat.engine.kq.wait(&mut events, Some(patience)).unwrap() != 0;
        if woken {
            self.nat.engine.handle_tcp_host_event(self.id, false);
            self.nat.engine.pump_ready_tcp_conns();
        }
        woken
    }

    /// The guest takes everything it gets, up to the end.
    fn takes_every_answer(mut self) {
        let mut got: Vec<u8> = Vec::new();
        for _ in 0..128 {
            for frame in self.nat.answers() {
                let tcp = &frame[TCP..];
                assert_eq!(tcp[13] & 4, 0, "the guest got a reset after {} bytes", got.len());
                let data = &tcp[usize::from(tcp[12] >> 4) * 4..];
                if u32::from_be_bytes(tcp[4..8].try_into().unwrap()) == self.next {
                    got.extend(data);
                    self.next = self.next.wrapping_add(data.len() as u32);
                }
                if tcp[13] & 1 != 0 {
                    assert_eq!(got.len(), self.answers.len(), "the guest saw FIN before the last answer");
                    assert_eq!(got, self.answers);
                    return;
                }
            }
            self.ack[TCP + 8..TCP + 12].copy_from_slice(&self.next.to_be_bytes());
            self.nat.engine.process_guest_frame(&self.ack);
            let e = &mut self.nat.engine;
            e.iface.poll(e.smol_now(), &mut e.dev, &mut e.sockets);
            e.pump_ready_tcp_conns();
            // What had no room before is still with the server's connection.
            self.reads_within(Duration::ZERO);
        }
        panic!("the guest never saw FIN after {} bytes", got.len());
    }
}
