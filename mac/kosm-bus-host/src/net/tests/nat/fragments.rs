// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Pieces of an IPv4 packet that the guest cut up.

use super::*;

const MORE_TO_COME: u16 = 0x2000;

fn piece(from_mac: EthernetAddress, place: u16, data: &[u8]) -> Vec<u8> {
    // The builder's UDP header makes way for the piece's own first eight bytes.
    let mut frame = build_ipv4_udp_frame(from_mac, GW_MAC, GUEST_IPV4, GW_IPV4, 0, 0, 7, &data[8..]).unwrap();
    let (ip, piece) = frame[ETH_HLEN..].split_at_mut(20);
    piece.copy_from_slice(data);
    ip[6..8].copy_from_slice(&place.to_be_bytes());
    ip[10..12].fill(0);
    let checksum = internet_checksum(ip);
    ip[10..12].copy_from_slice(&checksum.to_be_bytes());
    frame
}

/// The first piece's datagram isn't whole, and where the others would have their ports is what the guest
/// sends. It arrives once, whole, and where the first piece says.
#[test]
fn a_piece_of_a_datagram_is_not_taken_for_a_whole_one() {
    let dir = TempDir::new("fragments");
    let cfg = NetConfig { host_loopback: true, ..NetConfig::default() };
    let mac = EthernetAddress(cfg.mac);
    let svc = NetService::start(dir.path(), &cfg, Arc::new(HostCallbacks::default())).unwrap();
    let mut shm = GuestShm::map(svc.shm_fd());
    let [meant, other] = [(); 2].map(|()| {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        server.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        server
    });
    let port = |server: &UdpSocket| server.local_addr().unwrap().port().to_be_bytes();

    let mut datagram = vec![0u8; 8 + 1600];
    datagram[..2].copy_from_slice(&5000u16.to_be_bytes());
    datagram[2..4].copy_from_slice(&port(&meant));
    let len = datagram.len() as u16;
    datagram[4..6].copy_from_slice(&len.to_be_bytes());
    // What the second piece starts with would do as a header for the other server.
    let cut = 1480;
    datagram[cut..cut + 2].copy_from_slice(&5000u16.to_be_bytes());
    datagram[cut + 2..cut + 4].copy_from_slice(&port(&other));
    datagram[cut + 4..cut + 6].copy_from_slice(&100u16.to_be_bytes());
    let (first, second) = datagram.split_at(cut);
    assert!(shm.send_tx(&svc, 0, &piece(mac, MORE_TO_COME, first), 0, 0));
    assert!(shm.send_tx(&svc, 0, &piece(mac, cut as u16 / 8, second), 0, 0));

    let mut data = [0u8; 2048];
    let (len, _) = meant.recv_from(&mut data).expect("the datagram");
    assert!(data[..len] == datagram[8..], "{len} bytes that the guest never sent like that");
    for server in [&meant, &other] {
        let to = server.local_addr().unwrap().port();
        let whole = build_ipv4_udp_frame(mac, GW_MAC, GUEST_IPV4, GW_IPV4, 5000, to, 8, b"whole").unwrap();
        assert!(shm.send_tx(&svc, 0, &whole, 0, 0));
        let (len, _) = server.recv_from(&mut data).expect("a datagram");
        assert!(&data[..len] == b"whole", "{len} bytes that the guest never sent like that");
    }
}
