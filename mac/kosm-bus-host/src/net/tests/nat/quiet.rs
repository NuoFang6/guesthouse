// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the NAT does while its guest does nothing.

use super::*;

/// `127.0.0.1` answers pings on every PC, and a ping of it never leaves this one.
#[cfg(windows)]
#[test]
fn a_ping_goes_out_without_elevation_and_the_answer_comes_back() {
    use crate::net::dhcp_dns::build_ipv4_icmp_frame;
    let dir = TempDir::new("ping");
    let ping = |host_loopback: bool| {
        let cfg = NetConfig { host_loopback, ..NetConfig::default() };
        let svc = NetService::start(dir.path(), &cfg, Arc::new(HostCallbacks::default())).unwrap();
        let mut shm = GuestShm::map(svc.shm_fd());
        let mac = EthernetAddress(cfg.mac);
        let mut request = vec![8, 0, 0, 0, 0x12, 0x34, 0, 7];
        request.extend((0..1000u32).map(|n| n as u8));
        let checksum = internet_checksum(&request);
        request[2..4].copy_from_slice(&checksum.to_be_bytes());
        let frame = build_ipv4_icmp_frame(mac, GW_MAC, GUEST_IPV4, Ipv4Addr::LOCALHOST, 1, 0, &request);
        assert!(shm.send_tx(&svc, 0, &frame.unwrap(), 0, 0));
        let patience = Duration::from_millis(if host_loopback { 5000 } else { 200 });
        (request, shm.recv_rx_timeout(&svc, patience).map(|(_, frame, _)| frame))
    };
    let (request, answer) = ping(true);
    let answer = answer.expect("an answer");
    assert_eq!(answer[ETH_HLEN + 12..ETH_HLEN + 16], Ipv4Addr::LOCALHOST.octets());
    assert_eq!(answer[ETH_HLEN + 16..ETH_HLEN + 20], GUEST_IPV4.octets());
    let icmp = &answer[ETH_HLEN + 20..];
    assert_eq!((icmp[0], icmp[1]), (0, 0));
    assert_eq!(icmp[4..], request[4..], "the number, the count and the data");
    assert_eq!(internet_checksum(icmp), 0);
    assert_eq!(ping(false).1, None, "and none of the host unless that is allowed");
}
