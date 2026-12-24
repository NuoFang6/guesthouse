// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Datagrams to the guest from the process that started this helper, see [`crate::net::datagrams`]. The guest sees
//! each flow as a port of its gateway, and may answer there from the port that it was asked at, and from no other.

use super::udp_icmp::UDP_IDLE_TIMEOUT;
use super::{ConnectionInstant, NetEngine};
use crate::net::datagrams::{Datagram, MOST_DATA, MOST_FLOWS};
use crate::net::dhcp_dns::{GUEST_IPV4, GW_IPV4, GW_MAC, build_ipv4_udp_frame};
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, SyncSender};
use std::time::Duration;

/// Below those that the other forwards use, so that no port stands for two.
const FIRST_PORT: u16 = 32_768;
const LAST_PORT: u16 = 49_151;
/// Taken in one turn, so that nobody else has to wait for the rest.
const AT_ONCE: usize = 256;

struct Flow {
    id: u32,
    guest_port: u16,
    last: ConnectionInstant,
}

pub(super) struct Carried {
    for_guest: Receiver<Datagram>,
    from_guest: SyncSender<Datagram>,
    /// By the gateway's port that stands for each.
    flows: HashMap<u16, Flow>,
    next_port: u16,
}

impl Carried {
    /// The gateway's port for this flow. The one before it isn't used again soon, so an answer that comes late
    /// is nobody's.
    fn port_of(&mut self, id: u32, guest_port: u16) -> u16 {
        let now = ConnectionInstant::now();
        if let Some((port, flow)) =
            self.flows.iter_mut().find(|(_, flow)| flow.id == id && flow.guest_port == guest_port)
        {
            flow.last = now;
            return *port;
        }
        if self.flows.len() >= MOST_FLOWS
            && let Some(oldest) =
                self.flows.iter().max_by_key(|(_, flow)| flow.last.elapsed()).map(|(port, _)| *port)
        {
            self.flows.remove(&oldest);
        }
        // There are many more ports than flows.
        while self.flows.contains_key(&self.next_port) {
            self.next_port = after(self.next_port);
        }
        let port = self.next_port;
        self.next_port = after(port);
        self.flows.insert(port, Flow { id, guest_port, last: now });
        port
    }

    pub(super) fn forget_idle(&mut self) {
        self.flows.retain(|_, flow| flow.last.elapsed() < UDP_IDLE_TIMEOUT);
    }

    /// The guest was held for this long, in which it could answer nothing.
    pub(super) fn stood_still(&mut self, stood: Duration) {
        for flow in self.flows.values_mut() {
            flow.last += stood.min(flow.last.elapsed());
        }
    }

    pub(super) fn forget_all(&mut self) {
        self.flows.clear();
    }
}

fn after(port: u16) -> u16 {
    if port >= LAST_PORT { FIRST_PORT } else { port + 1 }
}

impl NetEngine {
    pub(in crate::net) fn carry(&mut self, for_guest: Receiver<Datagram>, from_guest: SyncSender<Datagram>) {
        self.carried = Some(Carried { for_guest, from_guest, flows: HashMap::new(), next_port: FIRST_PORT });
    }

    /// Hands the guest what has come for it. Doorbell 0 is rung for each that comes.
    pub(super) fn deliver_carried(&mut self) {
        let Some(mut carried) = self.carried.take() else { return };
        let mut taken = 0;
        while taken < AT_ONCE
            && let Ok(Datagram { flow, port, data }) = carried.for_guest.try_recv()
        {
            taken += 1;
            if port == 0 {
                carried.flows.retain(|_, open| open.id != flow);
                continue;
            }
            let from = carried.port_of(flow, port);
            self.ip_id = self.ip_id.wrapping_add(1);
            if let Some(frame) = build_ipv4_udp_frame(
                GW_MAC,
                self.guest_mac,
                GW_IPV4,
                GUEST_IPV4,
                from,
                port,
                self.ip_id,
                &data,
            ) {
                self.dev.tx_sink.send_frame(&frame);
            }
        }
        if taken == AT_ONCE
            && let Some(doorbell) = &self.doorbells[0]
        {
            doorbell.kick();
        }
        self.carried = Some(carried);
    }

    /// Whether this datagram of the guest's, to its gateway, is an answer to one of the flows.
    pub(super) fn is_carried_answer(&mut self, guest_port: u16, to: u16, data: &[u8]) -> bool {
        let Some(carried) = &mut self.carried else { return false };
        let Some(flow) = carried.flows.get_mut(&to).filter(|flow| flow.guest_port == guest_port) else {
            return false;
        };
        flow.last = ConnectionInstant::now();
        if data.len() <= MOST_DATA {
            // Lost if the other process is behind.
            let _ = carried.from_guest.try_send(Datagram {
                flow: flow.id,
                port: guest_port,
                data: data.to_vec(),
            });
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::awake;
    use super::super::tests_v6::Nat;
    use super::*;
    use std::sync::mpsc::sync_channel;

    #[test]
    fn a_held_guest_keeps_the_ports_that_stand_for_its_flows() {
        let long = UDP_IDLE_TIMEOUT * 2;
        for held in [true, false] {
            let mut nat = Nat::new(true);
            let (to_guest, for_guest) = sync_channel(4);
            let (from_guest, _answers) = sync_channel(4);
            nat.engine.carry(for_guest, from_guest);
            to_guest.send(Datagram { flow: 1, port: 5000, data: vec![1] }).unwrap();
            nat.engine.deliver_carried();
            let left = |nat: &Nat| nat.engine.carried.as_ref().unwrap().flows.len();
            assert_eq!(left(&nat), 1);
            nat.hold(held);
            awake::go_on(long);
            if held {
                nat.engine.reap_expired_dgrams();
                assert_eq!(left(&nat), 1);
            }
            nat.hold(false);
            nat.engine.reap_expired_dgrams();
            assert_eq!(left(&nat), usize::from(held));
        }
    }

    /// By the clock that stands still while the PC sleeps, as with all else that the NAT keeps for the guest.
    #[test]
    fn a_flow_that_nobody_uses_is_forgotten_only_while_the_pc_is_awake() {
        let mut nat = Nat::new(true);
        let (to_guest, for_guest) = sync_channel(4);
        let (from_guest, _answers) = sync_channel(4);
        nat.engine.carry(for_guest, from_guest);
        let say = |nat: &mut Nat, flow| {
            to_guest.send(Datagram { flow, port: 5000, data: vec![1] }).unwrap();
            nat.engine.deliver_carried();
        };
        let left = |nat: &mut Nat| {
            nat.engine.reap_expired_dgrams();
            let mut left: Vec<_> =
                nat.engine.carried.as_ref().unwrap().flows.values().map(|flow| flow.id).collect();
            left.sort_unstable();
            left
        };
        say(&mut nat, 1);
        say(&mut nat, 2);
        let nearly = UDP_IDLE_TIMEOUT - Duration::from_secs(30);
        awake::go_on(nearly);
        assert_eq!(left(&mut nat), [1, 2]);
        say(&mut nat, 2);
        awake::go_on(Duration::from_secs(30));
        assert_eq!(left(&mut nat), [2], "the other one was used meanwhile");
        awake::go_on(nearly);
        assert_eq!(left(&mut nat), []);
    }
}
