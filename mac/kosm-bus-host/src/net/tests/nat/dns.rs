// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A guest's questions for names.

use super::super::security::build_dns_query;
use super::*;
use crate::net::dhcp_dns::{DNS_IPV4, DNS_PORT};

/// Without an answer the guest would wait and ask again, for each name.
#[test]
fn a_question_that_nobody_can_be_asked_fails_at_once() {
    let dir = TempDir::new("no_dns");
    let cfg = NetConfig::default();
    let callbacks = Arc::new(HostCallbacks::default());
    let svc =
        NetService::start_with_test_overrides(dir.path(), &cfg, callbacks, vec![], Some(vec![])).unwrap();
    let mut shm = GuestShm::map(svc.shm_fd());
    // The second one says that its sender knows more than the first DNS, which isn't said back.
    for (id, extended) in [(0xabcd, false), (0x1234, true)] {
        let query = build_dns_query(id, &[b"example", b"com"], extended);
        let mac = EthernetAddress(cfg.mac);
        let frame = build_ipv4_udp_frame(mac, GW_MAC, GUEST_IPV4, DNS_IPV4, 51000, DNS_PORT, 1, &query);
        assert!(shm.send_tx(&svc, 0, &frame.unwrap(), 0, 0));
        let (_, frame, _) = shm.recv_rx_timeout(&svc, Duration::from_secs(5)).expect("an answer");
        let udp = &frame[ETH_HLEN + 20..];
        assert_eq!((&udp[..2], &udp[2..4]), (&DNS_PORT.to_be_bytes()[..], &51000u16.to_be_bytes()[..]));
        // A response to a question, which it was to ask others about and could have, and which failed.
        let header = [id.to_be_bytes(), [0x81, 0x82], [0, 1], [0, 0], [0, 0], [0, 0]].concat();
        let question = &build_dns_query(id, &[b"example", b"com"], false)[12..];
        assert_eq!(udp[8..], [&header, question].concat());
    }
}
