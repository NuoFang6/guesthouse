// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the egress policy asks of Windows: this PC's addresses and its name servers. Nothing here sends
//! anything or needs elevation.

use super::{DNS_PORT, HostIpSnapshot, add_dns_server, directed_broadcast_v4, subnet_router_anycast_v6};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_FRIENDLY_NAME, GAA_FLAG_SKIP_MULTICAST,
    GAA_FLAG_SKIP_UNICAST, GetAdaptersAddresses, GetAnycastIpAddressTable, GetBestInterfaceEx, GetIfTable2,
    GetIpInterfaceEntry, GetUnicastIpAddressTable, IP_ADAPTER_ADDRESSES_LH, MIB_ANYCASTIPADDRESS_TABLE,
    MIB_IF_ROW2, MIB_IF_TABLE2, MIB_IPINTERFACE_ROW, MIB_UNICASTIPADDRESS_TABLE,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, IN_ADDR, IN_ADDR_0, SOCKADDR_IN, SOCKADDR_IN6, SOCKADDR_INET,
    SOCKET_ADDRESS,
};
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
};
use windows_sys::core::GUID;

/// Windows gives these to an adapter that has no IPv6 name server. Nobody has them.
const NO_DNS_SERVERS: Ipv6Addr = Ipv6Addr::new(0xfec0, 0, 0, 0xffff, 0, 0, 0, 0);

/// Handles count for no limit of their own on Windows.
pub(in crate::net) fn current_nofile_limit() -> usize {
    usize::MAX
}

/// A table that the IP helper allocated.
struct Table<T>(*mut T);

impl<T> Drop for Table<T> {
    fn drop(&mut self) {
        // SAFETY: the call that made the table gave it to us to free, once.
        unsafe { FreeMibTable(self.0.cast()) };
    }
}

fn ip_of(address: &SOCKADDR_INET) -> Option<IpAddr> {
    // SAFETY: the family is at the same place in both, and says which of them Windows wrote. Every value of
    // their numbers is valid.
    unsafe {
        match address.si_family {
            AF_INET => Some(Ipv4Addr::from(address.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes()).into()),
            AF_INET6 => Some(Ipv6Addr::from(address.Ipv6.sin6_addr.u.Byte).into()),
            _ => None,
        }
    }
}

/// Every address this PC has, also one that isn't in use yet, and what else a packet to it can be sent to.
pub(in crate::net) fn read_host_ips() -> io::Result<HostIpSnapshot> {
    let mut found = HostIpSnapshot::default();

    let mut table: *mut MIB_UNICASTIPADDRESS_TABLE = null_mut();
    // SAFETY: `table` is writable.
    let result = unsafe { GetUnicastIpAddressTable(AF_UNSPEC, &raw mut table) };
    if result != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    let table = Table(table);
    // SAFETY: the table has as many rows as it says.
    let rows = unsafe {
        std::slice::from_raw_parts((&raw const (*table.0).Table).cast(), (*table.0).NumEntries as usize)
    };
    for row in rows {
        let row: &windows_sys::Win32::NetworkManagement::IpHelper::MIB_UNICASTIPADDRESS_ROW = row;
        let prefix = u32::from(row.OnLinkPrefixLength);
        match ip_of(&row.Address) {
            Some(IpAddr::V4(ip)) => {
                let mask = u32::MAX.checked_shl(32 - prefix.min(32)).unwrap_or(0);
                found.v4.push(ip);
                found.bcast_v4.extend(directed_broadcast_v4(ip, Ipv4Addr::from(mask)));
            }
            Some(IpAddr::V6(ip)) => {
                found.v6.push(ip);
                found.anycast_v6.extend(subnet_router_anycast_v6(ip, prefix));
            }
            None => {}
        }
    }

    let mut table: *mut MIB_ANYCASTIPADDRESS_TABLE = null_mut();
    // SAFETY: `table` is writable.
    let result = unsafe { GetAnycastIpAddressTable(AF_UNSPEC, &raw mut table) };
    if result == ERROR_NOT_FOUND {
        return Ok(found);
    }
    if result != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    let table = Table(table);
    // SAFETY: as above.
    let rows = unsafe {
        std::slice::from_raw_parts((&raw const (*table.0).Table).cast(), (*table.0).NumEntries as usize)
    };
    for row in rows {
        let row: &windows_sys::Win32::NetworkManagement::IpHelper::MIB_ANYCASTIPADDRESS_ROW = row;
        match ip_of(&row.Address) {
            Some(IpAddr::V4(ip)) => found.v4.push(ip),
            Some(IpAddr::V6(ip)) => found.anycast_v6.push(ip),
            None => {}
        }
    }
    Ok(found)
}

pub(in crate::net) fn snapshot_host_ips() -> HostIpSnapshot {
    read_host_ips().unwrap_or_default()
}

/// The interface a packet to the internet would leave by. It only looks at the routes.
fn way_out() -> Option<u32> {
    let mut destination = SOCKADDR_IN { sin_family: AF_INET, ..Default::default() };
    destination.sin_addr = IN_ADDR { S_un: IN_ADDR_0 { S_addr: u32::from_ne_bytes([1, 1, 1, 1]) } };
    let mut index = 0;
    // SAFETY: an IPv4 address to read and a number to write.
    let result = unsafe { GetBestInterfaceEx((&raw const destination).cast(), &raw mut index) };
    (result == ERROR_SUCCESS).then_some(index)
}

fn ip_at(address: &SOCKET_ADDRESS) -> Option<IpAddr> {
    let len = usize::try_from(address.iSockaddrLength).ok()?;
    if address.lpSockaddr.is_null() || len < size_of::<SOCKADDR_IN>() {
        return None;
    }
    // SAFETY: there is at least an IPv4 address, whose family is what every kind begins with.
    let family = unsafe { (*address.lpSockaddr).sa_family };
    match family {
        AF_INET => {
            // SAFETY: the family says so, and it is long enough.
            let v4 = unsafe { address.lpSockaddr.cast::<SOCKADDR_IN>().read_unaligned() };
            // SAFETY: every value of the union's numbers is valid.
            Some(Ipv4Addr::from(unsafe { v4.sin_addr.S_un.S_addr }.to_ne_bytes()).into())
        }
        AF_INET6 if len >= size_of::<SOCKADDR_IN6>() => {
            // SAFETY: the family says so, and it is long enough.
            let v6 = unsafe { address.lpSockaddr.cast::<SOCKADDR_IN6>().read_unaligned() };
            // SAFETY: every value of the union's numbers is valid.
            Some(Ipv6Addr::from(unsafe { v6.sin6_addr.u.Byte }).into())
        }
        _ => None,
    }
}

/// The name servers of the adapters that are up. The ones of the way out come first, then by metric, as
/// Windows itself asks them.
pub(super) fn dns_servers() -> Vec<SocketAddr> {
    const FLAGS: u32 =
        GAA_FLAG_SKIP_UNICAST | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_FRIENDLY_NAME;
    let mut bytes = 16 * 1024u32;
    // In words of 8 bytes, which is what the list's entries are aligned to.
    let mut list: Vec<u64> = Vec::new();
    let mut result = ERROR_BUFFER_OVERFLOW;
    // It may grow between two calls, but not for ever.
    for _ in 0..8 {
        list = vec![0; (bytes as usize).div_ceil(size_of::<u64>())];
        // SAFETY: `list` is writable for `bytes` bytes.
        result = unsafe {
            GetAdaptersAddresses(AF_UNSPEC.into(), FLAGS, null(), list.as_mut_ptr().cast(), &raw mut bytes)
        };
        if result != ERROR_BUFFER_OVERFLOW {
            break;
        }
    }
    let way_out = way_out();
    if result != ERROR_SUCCESS {
        return usable(by_rank(servers_in_registry(way_out)));
    }

    let mut ranked = Vec::new();
    let mut next = list.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !next.is_null() {
        // SAFETY: Windows links the entries inside of `list`, which outlives this loop.
        let adapter = unsafe { &*next };
        next = adapter.Next;
        if adapter.OperStatus != IfOperStatusUp {
            continue;
        }
        // SAFETY: every value of the union's numbers is valid.
        let index = unsafe { adapter.Anonymous1.Anonymous.IfIndex };
        let is_way_out = way_out.is_some_and(|out| out == index || out == adapter.Ipv6IfIndex);
        let mut server = adapter.FirstDnsServerAddress;
        while !server.is_null() {
            // SAFETY: as for the adapters.
            let entry = unsafe { &*server };
            server = entry.Next;
            let Some(ip) = ip_at(&entry.Address) else { continue };
            let metric = if ip.is_ipv4() { adapter.Ipv4Metric } else { adapter.Ipv6Metric };
            ranked.push(((!is_way_out, metric), ip, adapter.Ipv6IfIndex));
        }
    }
    usable(by_rank(ranked))
}

/// A server, the number of its adapter, and before them what decides when it is asked: those of the way out
/// come first, then by metric.
type Ranked = ((bool, u32), IpAddr, u32);

fn by_rank(mut servers: Vec<Ranked>) -> impl Iterator<Item = (IpAddr, u32)> {
    // It keeps the order of an adapter's own servers.
    servers.sort_by_key(|(rank, ..)| *rank);
    servers.into_iter().map(|(_, ip, interface)| (ip, interface))
}

/// The same servers from Windows' settings. The service that would name them refuses a helper that runs as a
/// restricted user, see `Jail::for_network_with_this_pc`, and every user may read these.
fn servers_in_registry(way_out: Option<u32>) -> Vec<Ranked> {
    let mut table: *mut MIB_IF_TABLE2 = null_mut();
    // SAFETY: `table` is writable.
    if unsafe { GetIfTable2(&raw mut table) } != ERROR_SUCCESS {
        return Vec::new();
    }
    let table = Table(table);
    // SAFETY: the table has as many rows as it says.
    let rows: &[MIB_IF_ROW2] = unsafe {
        std::slice::from_raw_parts((&raw const (*table.0).Table).cast(), (*table.0).NumEntries as usize)
    };
    let mut found = Vec::new();
    for row in rows.iter().filter(|row| row.OperStatus == IfOperStatusUp) {
        let index = row.InterfaceIndex;
        for family in [AF_INET6, AF_INET] {
            let rank = (way_out != Some(index), metric(index, family));
            let servers = settings_of(&row.InterfaceGuid, family);
            found.extend(servers.into_iter().map(|ip| (rank, ip, index)));
        }
    }
    found
}

fn metric(index: u32, family: u16) -> u32 {
    let mut row = MIB_IPINTERFACE_ROW { Family: family, InterfaceIndex: index, ..Default::default() };
    // SAFETY: `row` is writable, and says which one is meant.
    let result = unsafe { GetIpInterfaceEntry(&raw mut row) };
    if result == ERROR_SUCCESS { row.Metric } else { u32::MAX }
}

/// The name servers in the settings of one adapter: what a person entered, or else what the network said.
fn settings_of(adapter: &GUID, family: u16) -> Vec<IpAddr> {
    let GUID { data1, data2, data3, data4: d } = adapter;
    let service = if family == AF_INET6 { "Tcpip6" } else { "Tcpip" };
    let key = format!(
        "SYSTEM\\CurrentControlSet\\Services\\{service}\\Parameters\\Interfaces\\\
         {{{data1:08x}-{data2:04x}-{data3:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}}}",
        d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]
    );
    servers_of(family, |name, kind| setting(&key, name, kind))
}

/// The same, where `setting` reads one of an adapter's settings.
fn servers_of(family: u16, setting: impl Fn(&str, u32) -> Vec<u8>) -> Vec<IpAddr> {
    // The first is for one Wi-Fi network.
    let entered = ["ProfileNameServer", "NameServer"].map(|name| in_text(&setting(name, RRF_RT_REG_SZ)));
    if let Some(servers) = entered.into_iter().find(|servers| !servers.is_empty()) {
        return servers;
    }
    // An adapter that has a fixed address by now may still have what an earlier network said.
    if setting("EnableDHCP", RRF_RT_REG_DWORD).iter().all(|byte| *byte == 0) {
        return Vec::new();
    }
    if family == AF_INET6 {
        let bytes = setting("Dhcpv6DNSServers", RRF_RT_REG_BINARY);
        return bytes.as_chunks::<16>().0.iter().map(|ip| Ipv6Addr::from(*ip).into()).collect();
    }
    in_text(&setting("DhcpNameServer", RRF_RT_REG_SZ))
}

/// The addresses in a text of Windows', which separates them with commas or spaces. The number of an adapter behind
/// one is left out, as it is that of the adapter whose setting this is.
fn in_text(bytes: &[u8]) -> Vec<IpAddr> {
    let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|unit| u16::from_le_bytes(*unit)).collect();
    let text = String::from_utf16_lossy(&units);
    text.split([',', ' ', '\0']).filter_map(|word| word.split('%').next()?.parse().ok()).collect()
}

/// Nothing if there is no such setting, or one longer than any list of servers.
fn setting(key: &str, name: &str, kind: u32) -> Vec<u8> {
    let [key, name] = [key, name].map(|text| text.encode_utf16().chain([0]).collect::<Vec<u16>>());
    let mut bytes = vec![0u8; 2048];
    let mut len = bytes.len() as u32;
    // SAFETY: both names end with a zero, and `bytes` is writable for `len` bytes.
    let result = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            kind,
            null_mut(),
            bytes.as_mut_ptr().cast(),
            &raw mut len,
        )
    };
    bytes.truncate(if result == ERROR_SUCCESS { len as usize } else { 0 });
    bytes
}

/// The servers that can be asked, from their addresses and the numbers of their adapters.
fn usable(found: impl IntoIterator<Item = (IpAddr, u32)>) -> Vec<SocketAddr> {
    let mut servers = Vec::new();
    for (ip, interface) in found {
        match ip {
            IpAddr::V6(v6) if v6.segments()[..7] == NO_DNS_SERVERS.segments()[..7] => {}
            // Many a router names itself so, and only on its own network does the address say who it is.
            IpAddr::V6(v6) if v6.is_unicast_link_local() => {
                let server = SocketAddrV6::new(v6, DNS_PORT, 0, interface).into();
                if interface != 0 && !servers.contains(&server) {
                    servers.push(server);
                }
            }
            ip => add_dns_server(&mut servers, ip),
        }
    }
    servers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pc_s_own_addresses_are_known() {
        let found = read_host_ips().unwrap();
        assert!(found.v4.contains(&Ipv4Addr::LOCALHOST), "{:?}", found.v4);
        assert!(found.bcast_v4.contains(&Ipv4Addr::new(127, 255, 255, 255)), "{:?}", found.bcast_v4);
    }

    #[test]
    fn a_router_that_names_only_its_link_local_address_is_asked_on_its_own_network() {
        let router: IpAddr = "fe80::1".parse().unwrap();
        let placeholder = "fec0:0:0:ffff::1".parse().unwrap();
        let expected: Vec<SocketAddr> =
            vec!["[fe80::1%7]:53".parse().unwrap(), "[fe80::1%9]:53".parse().unwrap()];
        assert_eq!(usable([(placeholder, 7), (router, 7), (router, 7), (router, 9), (router, 0)]), expected);
        // Without any, no other server is made up.
        assert_eq!(usable([(placeholder, 7)]), []);
    }

    #[test]
    fn what_an_earlier_network_said_is_not_asked_once_an_adapter_has_a_fixed_address() {
        let text = |text: &str| text.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        let servers = |family: u16, dhcp: Option<u32>, entered: &str| {
            servers_of(family, |name, kind| match (name, kind) {
                ("EnableDHCP", RRF_RT_REG_DWORD) => dhcp.map_or(Vec::new(), |on| on.to_le_bytes().to_vec()),
                ("NameServer", RRF_RT_REG_SZ) => text(entered),
                ("DhcpNameServer", RRF_RT_REG_SZ) => text("192.0.2.1 192.0.2.2\0"),
                ("Dhcpv6DNSServers", RRF_RT_REG_BINARY) => vec![0x20; 32],
                _ => Vec::new(),
            })
        };
        let all = |servers: &[&str]| servers.iter().map(|ip| ip.parse().unwrap()).collect::<Vec<IpAddr>>();
        let from_network = all(&["2020:2020:2020:2020:2020:2020:2020:2020"; 2]);
        assert_eq!(servers(AF_INET, Some(1), ""), all(&["192.0.2.1", "192.0.2.2"]));
        assert_eq!(servers(AF_INET6, Some(1), ""), from_network);
        for off in [Some(0), None] {
            assert!(servers(AF_INET, off, "").is_empty() && servers(AF_INET6, off, "").is_empty());
            assert_eq!(servers(AF_INET6, off, "fe80::1%12,fd00::53"), all(&["fe80::1", "fd00::53"]));
        }
        // What a person entered goes first.
        assert_eq!(servers(AF_INET, Some(1), "192.0.2.9"), all(&["192.0.2.9"]));
    }

    #[test]
    fn windows_settings_name_the_servers_that_its_service_does() {
        let known = dns_servers();
        let found = usable(by_rank(servers_in_registry(way_out())));
        assert!(found.iter().all(|server| known.contains(server)), "{found:?}, not {known:?}");
        // One that a router only announces isn't in the settings.
        assert!(!found.is_empty() || !known.iter().any(SocketAddr::is_ipv4), "{known:?}");
        let bytes = |text: &str| text.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        let expected: [IpAddr; 3] =
            ["192.0.2.1", "192.0.2.2", "2001:db8::1"].map(|text| text.parse().unwrap());
        assert_eq!(in_text(&bytes("192.0.2.1,192.0.2.2 2001:db8::1,nonsense\0")), expected);
        assert_eq!(setting("SYSTEM\\No such key", "NameServer", RRF_RT_REG_SZ), []);
    }

    #[test]
    fn name_servers_are_ones_that_can_be_asked() {
        for server in dns_servers() {
            assert_eq!(server.port(), super::super::DNS_PORT);
            assert!(!server.ip().is_unspecified() && !server.ip().is_multicast(), "{server}");
            assert!(!server.ip().to_string().starts_with("fec0:"), "{server}");
        }
    }
}
