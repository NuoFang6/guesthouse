// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The server has answered everything and gone away before the guest reads any of it.

use super::super::tests_v6::Nat;
use crate::net::dhcp_dns::{DNS_IPV6_ULA, DNS_PORT, ETH_HLEN};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

const TCP: usize = ETH_HLEN + 40;
const WAIT: Duration = Duration::from_secs(10);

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

fn answers_before_close(end: impl FnOnce(&TcpStream)) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut nat = Nat::new(false);
    nat.engine.apply_test_overrides(vec![], Some(vec![listener.local_addr().unwrap()]));
    let id = nat.engine.next_id;
    let mut ack = nat.tcp_pkt(DNS_IPV6_ULA, DNS_PORT, 40_000, 0, 0x02);
    let reply = nat.answers().pop().unwrap();
    let mut next = u32::from_be_bytes(reply[TCP + 4..TCP + 8].try_into().unwrap()).wrapping_add(1);
    ack[TCP + 4..TCP + 8].copy_from_slice(&1u32.to_be_bytes());
    ack[TCP + 8..TCP + 12].copy_from_slice(&next.to_be_bytes());
    ack[TCP + 13] = 0x10;
    ack[TCP + 14..TCP + 16].copy_from_slice(&32768u16.to_be_bytes());

    // Nine answers fit in the two 16 KiB queues. The tenth has to wait in the input buffer.
    const ANSWER: u16 = 3500;
    let mut questions = Vec::new();
    let mut answers = Vec::new();
    for number in 1u16..=10 {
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
    server.write_all(&answers).unwrap();

    // Wait until even the last answer has reached us. A reset could otherwise discard it on the way.
    let read = |nat: &mut Nat| {
        let mut events = [crate::os_poll::Event::default(); 4];
        assert_ne!(nat.engine.kq.wait(&mut events, Some(WAIT)).unwrap(), 0);
        nat.engine.handle_tcp_host_event(id, false);
        nat.engine.pump_ready_tcp_conns();
    };
    let started = std::time::Instant::now();
    loop {
        assert!(started.elapsed() < WAIT, "the last answer did not arrive");
        read(&mut nat);
        let filter = nat.engine.tcp_conns[&id].dns_filter.as_ref().unwrap();
        if filter.pending_tx_ids.len() == 1 && filter.s2c_in.len() == 2 + usize::from(ANSWER) {
            break;
        }
    }
    end(&server);
    drop(server);
    read(&mut nat);

    // Now the guest takes everything it gets.
    ack[TCP + 4..TCP + 8].copy_from_slice(&(1 + questions.len() as u32).to_be_bytes());
    got.clear();
    for _ in 0..64 {
        for frame in nat.answers() {
            let tcp = &frame[TCP..];
            assert_eq!(tcp[13] & 4, 0, "the guest got a reset after {} bytes", got.len());
            let data = &tcp[usize::from(tcp[12] >> 4) * 4..];
            if u32::from_be_bytes(tcp[4..8].try_into().unwrap()) == next {
                got.extend(data);
                next = next.wrapping_add(data.len() as u32);
            }
            if tcp[13] & 1 != 0 {
                assert_eq!(got.len(), answers.len(), "the guest saw FIN before the last answer");
                assert_eq!(got, answers);
                return;
            }
        }
        ack[TCP + 8..TCP + 12].copy_from_slice(&next.to_be_bytes());
        nat.engine.process_guest_frame(&ack);
        let e = &mut nat.engine;
        e.iface.poll(e.smol_now(), &mut e.dev, &mut e.sockets);
        e.pump_ready_tcp_conns();
    }
    panic!("the guest never saw FIN");
}
