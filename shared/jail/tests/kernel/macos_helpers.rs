// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Helper-specific macOS kernel Seatbelt boundary cases (`net_helper`, `audio_helper`, `swtpm`).

use super::{
    BOOTSTRAP_NOT_PRIVILEGED, Outside, assert_posix_spawn_eperm, denied, folder, look_up, look_up_status,
    refused,
};
use guesthouse_jail::macos::plans;
use guesthouse_jail::macos::{self, Otherwise, resolve};
use std::env;
use std::ffi::{CString, c_char};
use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::mem;
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, TcpListener, TcpStream, UdpSocket,
};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

pub(super) const SWTPM_STAGE_VAR: &str = "JAIL_TEST_SWTPM_STAGE";
const SWTPM_BIN_VAR: &str = "JAIL_TEST_SWTPM_BIN";
const SWTPM_STATE_VAR: &str = "JAIL_TEST_SWTPM_STATE";
const SWTPM_SOCK_VAR: &str = "JAIL_TEST_SWTPM_SOCK";
const SWTPM_LOG_VAR: &str = "JAIL_TEST_SWTPM_LOG";
const SWTPM_OTHER_SOCK_VAR: &str = "JAIL_TEST_SWTPM_OTHER_SOCK";
const SWTPM_OUTSIDE_VAR: &str = "JAIL_TEST_SWTPM_OUTSIDE";
const SWTPM_LIB_DIR_VAR: &str = "JAIL_TEST_SWTPM_LIB_DIR";
const SWTPM_TCP_PORT_VAR: &str = "JAIL_TEST_SWTPM_TCP_PORT";

/// Collects live non-loopback IPv4 and IPv6 interface addresses assigned to this Mac via
/// `getifaddrs()`, skipping loopback (`IFF_LOOPBACK`) and link-local IPv6 (`fe80::/10`)
/// addresses without a routable host bind.
fn live_non_loopback_addrs() -> (Option<Ipv4Addr>, Option<Ipv6Addr>) {
    let mut ifa: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `ifa` receives the interface list allocated by `getifaddrs`, freed before return.
    if unsafe { libc::getifaddrs(&raw mut ifa) } != 0 || ifa.is_null() {
        return (None, None);
    }
    let mut found_v4: Option<Ipv4Addr> = None;
    let mut found_v6: Option<Ipv6Addr> = None;
    let mut cur = ifa;
    while !cur.is_null() {
        // SAFETY: `cur` walks the valid `getifaddrs` linked list until null.
        let entry = unsafe { &*cur };
        let up = (entry.ifa_flags as i32 & libc::IFF_UP) != 0;
        let loopback = (entry.ifa_flags as i32 & libc::IFF_LOOPBACK) != 0;
        if up && !loopback && !entry.ifa_addr.is_null() {
            // SAFETY: `ifa_addr` points to a kernel-populated `sockaddr`.
            let family = i32::from(unsafe { (*entry.ifa_addr).sa_family });
            if family == libc::AF_INET && found_v4.is_none() {
                // SAFETY: `sa_family == AF_INET` guarantees `sockaddr_in` layout.
                let sin = unsafe { &*entry.ifa_addr.cast::<libc::sockaddr_in>() };
                let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                if !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() {
                    found_v4 = Some(ip);
                }
            } else if family == libc::AF_INET6 && found_v6.is_none() {
                // SAFETY: `sa_family == AF_INET6` guarantees `sockaddr_in6` layout.
                let sin6 = unsafe { &*entry.ifa_addr.cast::<libc::sockaddr_in6>() };
                let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                let is_link_local = (ip.segments()[0] & 0xffc0) == 0xfe80;
                if !ip.is_loopback() && !ip.is_unspecified() && !is_link_local {
                    found_v6 = Some(ip);
                }
            }
        }
        cur = entry.ifa_next;
    }
    // SAFETY: `ifa` was returned by `getifaddrs`.
    unsafe { libc::freeifaddrs(ifa) };
    (found_v4, found_v6)
}

/// Opens a raw unbound socket (`AF_INET` or `AF_INET6`, `SOCK_STREAM` or `SOCK_DGRAM`).
fn raw_socket(domain: libc::c_int, ty: libc::c_int) -> io::Result<OwnedFd> {
    // SAFETY: creating a plain BSD socket descriptor.
    let fd = unsafe { libc::socket(domain, ty, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a newly created owned socket descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn raw_connect_v4(fd: &OwnedFd, addr: SocketAddrV4) -> io::Result<()> {
    // SAFETY: zeroed `sockaddr_in` populated with valid `AF_INET` fields.
    let mut sa: libc::sockaddr_in = unsafe { mem::zeroed() };
    sa.sin_len = mem::size_of::<libc::sockaddr_in>() as u8;
    sa.sin_family = libc::AF_INET as libc::sa_family_t;
    sa.sin_port = addr.port().to_be();
    sa.sin_addr = libc::in_addr { s_addr: u32::from(*addr.ip()).to_be() };
    // SAFETY: `sa` is valid for `size_of::<sockaddr_in>()` bytes.
    let rc = unsafe {
        libc::connect(
            fd.as_raw_fd(),
            (&raw const sa).cast::<libc::sockaddr>(),
            mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if rc == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

fn raw_connect_v6(fd: &OwnedFd, addr: SocketAddrV6) -> io::Result<()> {
    // SAFETY: zeroed `sockaddr_in6` populated with valid `AF_INET6` fields.
    let mut sa: libc::sockaddr_in6 = unsafe { mem::zeroed() };
    sa.sin6_len = mem::size_of::<libc::sockaddr_in6>() as u8;
    sa.sin6_family = libc::AF_INET6 as libc::sa_family_t;
    sa.sin6_port = addr.port().to_be();
    sa.sin6_addr = libc::in6_addr { s6_addr: addr.ip().octets() };
    // SAFETY: `sa` is valid for `size_of::<sockaddr_in6>()` bytes.
    let rc = unsafe {
        libc::connect(
            fd.as_raw_fd(),
            (&raw const sa).cast::<libc::sockaddr>(),
            mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
        )
    };
    if rc == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

fn raw_sendto_v4(fd: &OwnedFd, payload: &[u8], addr: SocketAddrV4) -> io::Result<usize> {
    // SAFETY: zeroed `sockaddr_in` populated with valid `AF_INET` fields.
    let mut sa: libc::sockaddr_in = unsafe { mem::zeroed() };
    sa.sin_len = mem::size_of::<libc::sockaddr_in>() as u8;
    sa.sin_family = libc::AF_INET as libc::sa_family_t;
    sa.sin_port = addr.port().to_be();
    sa.sin_addr = libc::in_addr { s_addr: u32::from(*addr.ip()).to_be() };
    // SAFETY: `payload` and `sa` are valid buffers for their stated lengths.
    let rc = unsafe {
        libc::sendto(
            fd.as_raw_fd(),
            payload.as_ptr().cast(),
            payload.len(),
            0,
            (&raw const sa).cast::<libc::sockaddr>(),
            mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if rc >= 0 { Ok(rc as usize) } else { Err(io::Error::last_os_error()) }
}

/// The out-of-process NAT helper plan (strict default: `allow_loopback = false`,
/// `allow_loopback_dns = false`): allows `/etc/resolv.conf`, pre-bound `hostfwd` `accept()` /
/// `recvfrom()`, outbound non-local datagram `connect()`, `getifaddrs()`, explicitly listed
/// `guestfwd` Unix sockets, and unlinking its own socket; denies new TCP/UDP/Unix binds,
/// IPv4/IPv6 loopback/unspecified/mapped/local-interface connections, unbound UDP `sendto`
/// to `127.0.0.1` and `0.0.0.0`, `/etc/passwd`, `$HOME`, other files / Unix sockets,
/// `posix_spawn`/fork, and Mach lookups (`com.apple.FSEvents`).
pub(super) fn net_helper_boundaries() {
    let folder = folder();
    let own_sock = folder.join("net-sup.sock");
    let guestfwd_sock = folder.join("share.sock");
    let other_sock = folder.join("other.sock");
    let other_file = folder.join("sibling.txt");
    let _own_listener = UnixListener::bind(&own_sock).unwrap();
    let _guestfwd_listener = UnixListener::bind(&guestfwd_sock).unwrap();
    let _other_listener = UnixListener::bind(&other_sock).unwrap();
    fs::write(&other_file, "keep").unwrap();

    // Pre-bind hostfwd TCP/UDP sockets and queue a client connection/datagram BEFORE Seatbelt.
    let pre_tcp = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut pre_client = TcpStream::connect(pre_tcp.local_addr().unwrap()).unwrap();
    pre_client.write_all(b"ping").unwrap();
    let pre_udp = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    let udp_sender = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    udp_sender.send_to(b"uping", pre_udp.local_addr().unwrap()).unwrap();

    // Independent listeners on IPv4/IPv6 loopback, wildcard, and live non-loopback host IP
    // (so any non-EPERM connect would complete immediately rather than timing out).
    let lo_v4 = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let lo_v6 = TcpListener::bind(("::1", 0)).unwrap();
    let any_v4 = TcpListener::bind(("0.0.0.0", 0)).unwrap();
    let any_v6 = TcpListener::bind(("::", 0)).unwrap();
    let (live_v4, live_v6) = live_non_loopback_addrs();
    let live_v4_listener = live_v4.and_then(|ip| TcpListener::bind(SocketAddr::new(IpAddr::V4(ip), 0)).ok());
    let live_v6_listener = live_v6.and_then(|ip| TcpListener::bind(SocketAddr::new(IpAddr::V6(ip), 0)).ok());
    let udp_lo_target = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    let udp_any_target = UdpSocket::bind(("0.0.0.0", 0)).unwrap();

    let plan = plans::net_helper_with_policy(&[own_sock.as_path()], &[guestfwd_sock.as_path()], false, false)
        .unwrap();
    let applied = macos::apply(&plan).unwrap();
    assert_eq!(applied.otherwise, Otherwise::Refused);
    assert!(applied.network && !applied.programs && applied.services == 0);

    // Positive probes: /etc/resolv.conf, pre-bound TCP accept+echo, pre-bound UDP recvfrom,
    // guestfwd Unix connect, getifaddrs(), and outbound non-local datagram connect().
    let _resolv = fs::read_to_string("/etc/resolv.conf").expect("reading /etc/resolv.conf");
    let (mut accepted, _) = pre_tcp.accept().expect("pre-bound TCP hostfwd accept inside Seatbelt");
    let mut buf = [0u8; 4];
    accepted.read_exact(&mut buf).expect("read from pre-bound accepted TCP stream");
    assert_eq!(&buf, b"ping");
    accepted.write_all(b"pong").expect("write to pre-bound accepted TCP stream");
    pre_client.read_exact(&mut buf).expect("client read reply from pre-bound TCP hostfwd");
    assert_eq!(&buf, b"pong");

    let mut ubuf = [0u8; 8];
    let (ulen, _) = pre_udp.recv_from(&mut ubuf).expect("pre-bound UDP hostfwd recvfrom inside Seatbelt");
    assert_eq!(&ubuf[..ulen], b"uping");

    let _guestfwd_stream = UnixStream::connect(&guestfwd_sock).expect("guestfwd UnixStream::connect");
    let mut ifa: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `ifa` receives the linked list allocated by `getifaddrs`, freed immediately below.
    let rc = unsafe { libc::getifaddrs(&raw mut ifa) };
    assert_eq!(rc, 0, "getifaddrs() must succeed: {}", io::Error::last_os_error());
    assert!(!ifa.is_null());
    // SAFETY: `ifa` was just allocated by `getifaddrs`.
    unsafe { libc::freeifaddrs(ifa) };

    // Positive outbound datagram connect to non-local RFC 5737 / RFC 3849 documentation addresses.
    let dgram_v4 = raw_socket(libc::AF_INET, libc::SOCK_DGRAM).expect("socket AF_INET SOCK_DGRAM");
    raw_connect_v4(&dgram_v4, SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 53))
        .expect("outbound UDP connect to 192.0.2.1:53 must succeed inside net_helper Seatbelt");
    let dgram_v6 = raw_socket(libc::AF_INET6, libc::SOCK_DGRAM).expect("socket AF_INET6 SOCK_DGRAM");
    raw_connect_v6(&dgram_v6, SocketAddrV6::new(Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 1), 53, 0, 0))
        .expect("outbound UDP connect to [2001:db8::1]:53 must succeed inside net_helper Seatbelt");

    // Negative probes: binding new TCP/UDP sockets.
    assert!(refused(TcpListener::bind(("127.0.0.1", 0))), "binding new TCP 127.0.0.1:0");
    assert!(refused(TcpListener::bind(("0.0.0.0", 0))), "binding new TCP 0.0.0.0:0");
    assert!(refused(UdpSocket::bind(("127.0.0.1", 0))), "binding new UDP 127.0.0.1:0");
    assert!(refused(UdpSocket::bind(("0.0.0.0", 0))), "binding new UDP 0.0.0.0:0");

    // Negative probes (SEC-W3C-03): all local address forms must fail with EPERM!
    assert!(refused(TcpStream::connect(lo_v4.local_addr().unwrap())), "connecting to 127.0.0.1:<port>");
    assert!(
        refused(TcpStream::connect(SocketAddrV4::new(
            Ipv4Addr::UNSPECIFIED,
            any_v4.local_addr().unwrap().port()
        ))),
        "connecting to 0.0.0.0:<port>"
    );
    assert!(refused(TcpStream::connect(lo_v6.local_addr().unwrap())), "connecting to [::1]:<port>");
    assert!(
        refused(TcpStream::connect(SocketAddrV6::new(
            Ipv6Addr::UNSPECIFIED,
            any_v6.local_addr().unwrap().port(),
            0,
            0
        ))),
        "connecting to [::]:<port>"
    );
    let mapped_lo =
        SocketAddrV6::new(Ipv4Addr::LOCALHOST.to_ipv6_mapped(), lo_v4.local_addr().unwrap().port(), 0, 0);
    let mapped_sock = raw_socket(libc::AF_INET6, libc::SOCK_STREAM).expect("socket AF_INET6 SOCK_STREAM");
    assert!(
        refused(raw_connect_v6(&mapped_sock, mapped_lo)),
        "connecting to [::ffff:127.0.0.1]:<port> must fail with EPERM"
    );
    if let Some(ref listener) = live_v4_listener {
        let addr = listener.local_addr().unwrap();
        assert!(
            refused(TcpStream::connect(addr)),
            "connecting to Mac live non-loopback IPv4 {addr} must fail with EPERM"
        );
    }
    if let Some(ref listener) = live_v6_listener {
        let addr = listener.local_addr().unwrap();
        assert!(
            refused(TcpStream::connect(addr)),
            "connecting to Mac live non-loopback IPv6 {addr} must fail with EPERM"
        );
    }
    assert!(refused(TcpStream::connect(("127.0.0.1", 53))), "connecting to 127.0.0.1:53 when dns=false");
    assert!(refused(TcpStream::connect(("::1", 53))), "connecting to [::1]:53 when dns=false");

    // Negative probes (SEC-W3C-03): unbound UDP sendto to 127.0.0.1 and 0.0.0.0 must fail with EPERM!
    let unbound_udp_lo = raw_socket(libc::AF_INET, libc::SOCK_DGRAM).expect("unbound UDP socket");
    assert!(
        refused(raw_sendto_v4(
            &unbound_udp_lo,
            b"probe",
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, udp_lo_target.local_addr().unwrap().port()),
        )),
        "unbound UDP sendto 127.0.0.1:<port> must fail with EPERM"
    );
    let unbound_udp_any = raw_socket(libc::AF_INET, libc::SOCK_DGRAM).expect("unbound UDP socket");
    assert!(
        refused(raw_sendto_v4(
            &unbound_udp_any,
            b"probe",
            SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, udp_any_target.local_addr().unwrap().port()),
        )),
        "unbound UDP sendto 0.0.0.0:<port> must fail with EPERM"
    );

    // Filesystem, Unix-socket, process, and Mach confinement checks.
    assert!(refused(fs::read("/etc/passwd")), "reading /etc/passwd");
    if let Some(home) = env::var_os("HOME") {
        assert!(refused(fs::read_dir(PathBuf::from(home))), "listing $HOME");
    }
    assert!(refused(fs::remove_file(&other_file)), "unlinking another file");
    assert!(refused(UnixStream::connect(&other_sock)), "connecting to non-guestfwd Unix socket");
    assert!(refused(UnixListener::bind(folder.join("new.sock"))), "binding a new Unix socket");
    assert_posix_spawn_eperm();
    // SAFETY: fork child exits immediately without running Rust destructors.
    let forked = unsafe { libc::fork() };
    if forked == 0 {
        // SAFETY: child exits directly.
        unsafe { libc::_exit(0) };
    }
    assert!(denied(forked), "fork");
    assert_eq!(
        look_up_status("com.apple.FSEvents"),
        BOOTSTRAP_NOT_PRIVILEGED,
        "Mach lookup of com.apple.FSEvents must be denied"
    );

    fs::remove_file(&own_sock).expect("unlinking permitted net-sup.sock");
}

/// Verifies `plans::net_helper_with_policy(..., allow_loopback = false, allow_loopback_dns = true)`
/// plus pre-bound UDP `hostfwd` port exemption: port 53 on `127.0.0.1` / `::1` is NOT blocked by
/// Seatbelt (`!= EPERM`), pre-bound UDP reply succeeds, while all non-53 localhost ports and all
/// new binds still fail with `EPERM`.
pub(super) fn net_helper_loopback_dns_boundaries() {
    let folder = folder();
    let own_sock = folder.join("net-sup.sock");
    let guestfwd_sock = folder.join("share.sock");
    let other_sock = folder.join("other.sock");
    let _own_listener = UnixListener::bind(&own_sock).unwrap();
    let _guestfwd_listener = UnixListener::bind(&guestfwd_sock).unwrap();
    let _other_listener = UnixListener::bind(&other_sock).unwrap();

    let lo_v4 = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let lo_v6 = TcpListener::bind(("::1", 0)).unwrap();
    let pre_udp = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    let pre_udp_port = pre_udp.local_addr().unwrap().port();
    let udp_client = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    udp_client.send_to(b"ask", pre_udp.local_addr().unwrap()).unwrap();

    let plan = plans::net_helper_with_policy(&[own_sock.as_path()], &[guestfwd_sock.as_path()], false, true)
        .unwrap()
        .with_net_helper_udp_hostfwd_ports(&[pre_udp_port]);
    macos::apply(&plan).unwrap();

    // Non-53 localhost ports and new binds MUST still fail with EPERM.
    assert!(refused(TcpListener::bind(("127.0.0.1", 0))), "binding TCP 127.0.0.1:0");
    assert!(refused(TcpListener::bind(("0.0.0.0", 0))), "binding TCP 0.0.0.0:0");
    assert!(refused(TcpStream::connect(lo_v4.local_addr().unwrap())), "non-53 127.0.0.1 connect");
    assert!(refused(TcpStream::connect(lo_v6.local_addr().unwrap())), "non-53 [::1] connect");

    // Loopback port 53 must NOT be refused with EPERM by Seatbelt.
    assert!(!refused(TcpStream::connect(("127.0.0.1", 53))), "127.0.0.1:53 must not return EPERM");
    assert!(!refused(TcpStream::connect(("::1", 53))), "[::1]:53 must not return EPERM");

    // Pre-bound UDP hostfwd recvfrom + reply to localhost client succeeds.
    let mut buf = [0u8; 8];
    let (n, peer) = pre_udp.recv_from(&mut buf).expect("pre-bound UDP recvfrom");
    assert_eq!(&buf[..n], b"ask");
    pre_udp.send_to(b"ans", peer).expect("pre-bound UDP reply");
    let (n2, _) = udp_client.recv_from(&mut buf).expect("client recv UDP hostfwd reply");
    assert_eq!(&buf[..n2], b"ans");

    // Unix socket confinement remains intact.
    let _g = UnixStream::connect(&guestfwd_sock).expect("guestfwd Unix connect");
    assert!(refused(UnixStream::connect(&other_sock)), "non-guestfwd Unix connect");
    fs::remove_file(&own_sock).expect("unlinking permitted net-sup.sock");
}

#[repr(C)]
struct AudioComponentDescription {
    component_type: u32,
    component_sub_type: u32,
    component_manufacturer: u32,
    component_flags: u32,
    component_flags_mask: u32,
}

type AudioComponentFindNextFn =
    unsafe extern "C" fn(*mut libc::c_void, *const AudioComponentDescription) -> *mut libc::c_void;
type AudioComponentInstanceNewFn = unsafe extern "C" fn(*mut libc::c_void, *mut *mut libc::c_void) -> i32;
type AudioUnitLifecycleFn = unsafe extern "C" fn(*mut libc::c_void) -> i32;

fn load_audio_toolbox() -> (
    AudioComponentFindNextFn,
    AudioComponentInstanceNewFn,
    AudioUnitLifecycleFn,
    AudioUnitLifecycleFn,
    AudioUnitLifecycleFn,
) {
    // SAFETY: dlopen loads Apple's system AudioToolbox framework before sandbox entry.
    let handle = unsafe {
        libc::dlopen(
            c"/System/Library/Frameworks/AudioToolbox.framework/AudioToolbox".as_ptr(),
            libc::RTLD_LAZY | libc::RTLD_LOCAL,
        )
    };
    assert!(!handle.is_null(), "dlopen AudioToolbox.framework failed");
    // SAFETY: each symbol is part of AudioToolbox's stable C ABI.
    unsafe {
        let find = libc::dlsym(handle, c"AudioComponentFindNext".as_ptr());
        let new = libc::dlsym(handle, c"AudioComponentInstanceNew".as_ptr());
        let init = libc::dlsym(handle, c"AudioUnitInitialize".as_ptr());
        let uninit = libc::dlsym(handle, c"AudioUnitUninitialize".as_ptr());
        let dispose = libc::dlsym(handle, c"AudioComponentInstanceDispose".as_ptr());
        assert!(
            !find.is_null() && !new.is_null() && !init.is_null() && !uninit.is_null() && !dispose.is_null(),
            "missing AudioToolbox symbols"
        );
        (
            mem::transmute::<*mut libc::c_void, AudioComponentFindNextFn>(find),
            mem::transmute::<*mut libc::c_void, AudioComponentInstanceNewFn>(new),
            mem::transmute::<*mut libc::c_void, AudioUnitLifecycleFn>(init),
            mem::transmute::<*mut libc::c_void, AudioUnitLifecycleFn>(uninit),
            mem::transmute::<*mut libc::c_void, AudioUnitLifecycleFn>(dispose),
        )
    }
}

/// The out-of-process CoreAudio helper plan: allows real `DefaultOutput` AudioUnit discovery,
/// instantiation, initialization, and teardown plus unlinking its own sockets; denies `/etc/passwd`,
/// arbitrary file writes/unlinks, TCP/UDP/Unix networking, `posix_spawn`/fork, and foreign Mach
/// services (`com.apple.FSEvents`, `com.apple.WindowServer`).
pub(super) fn audio_helper_boundaries() {
    let folder = folder();
    let own_sock = folder.join("audio-sup.sock");
    let other_file = folder.join("sibling.txt");
    let _own_listener = UnixListener::bind(&own_sock).unwrap();
    fs::write(&other_file, "keep").unwrap();
    let outside = Outside::make(&folder);
    let (find_next, inst_new, unit_init, unit_uninit, inst_dispose) = load_audio_toolbox();
    // Pre-warm CoreFoundation's main bundle before entering Seatbelt; CoreAudio calls
    // `CFBundleGetIdentifier(CFBundleGetMainBundle())` during `AudioUnitInitialize`, which
    // faults if the executable path (e.g. under `/tmp`) cannot be probed post-sandbox.
    // SAFETY: CoreFoundation is loaded with AudioToolbox; `CFBundleGetMainBundle` returns an
    // unowned singleton.
    unsafe {
        let sym = libc::dlsym(libc::RTLD_DEFAULT, c"CFBundleGetMainBundle".as_ptr());
        if !sym.is_null() {
            let get_main: unsafe extern "C" fn() -> *const libc::c_void = mem::transmute(sym);
            let _ = get_main();
        }
    }

    let plan = plans::audio_helper(&[own_sock.as_path()]).unwrap();
    let applied = macos::apply(&plan).unwrap();
    assert_eq!(applied.otherwise, Otherwise::Refused);
    assert!(!applied.network && !applied.programs && applied.services == 0);

    // Positive probes: real macOS CoreAudio DefaultOutput AudioUnit init/uninit/dispose
    // without starting playback (zero noise), CoreAudio Mach lookup, and own socket unlink.
    let desc = AudioComponentDescription {
        component_type: u32::from_be_bytes(*b"auou"),
        component_sub_type: u32::from_be_bytes(*b"def "),
        component_manufacturer: u32::from_be_bytes(*b"appl"),
        component_flags: 0,
        component_flags_mask: 0,
    };
    // SAFETY: `desc` is valid and `unit` receives the AudioComponentInstance handle.
    unsafe {
        let comp = find_next(std::ptr::null_mut(), &raw const desc);
        assert!(!comp.is_null(), "AudioComponentFindNext(DefaultOutput) must succeed");
        let mut unit: *mut libc::c_void = std::ptr::null_mut();
        let rc = inst_new(comp, &raw mut unit);
        assert_eq!(rc, 0, "AudioComponentInstanceNew failed with OSStatus {rc}");
        assert!(!unit.is_null());
        let rc = unit_init(unit);
        assert_eq!(rc, 0, "AudioUnitInitialize failed with OSStatus {rc}");
        let rc = unit_uninit(unit);
        assert_eq!(rc, 0, "AudioUnitUninitialize failed with OSStatus {rc}");
        let rc = inst_dispose(unit);
        assert_eq!(rc, 0, "AudioComponentInstanceDispose failed with OSStatus {rc}");
    }
    assert!(look_up("com.apple.audio.AudioComponentRegistrar"), "AudioComponentRegistrar lookup");
    assert!(look_up("com.apple.audio.audiohald"), "audiohald lookup");

    // Negative probes: /etc/passwd, file write/unlink, TCP/UDP/Unix network, fork/exec,
    // posix_spawn, and foreign Mach services.
    assert!(refused(fs::read("/etc/passwd")), "reading /etc/passwd");
    assert!(refused(fs::write(folder.join("created"), "x")), "creating an arbitrary file");
    assert!(refused(fs::remove_file(&other_file)), "unlinking another file");
    outside.refused();
    assert_posix_spawn_eperm();
    assert_eq!(
        look_up_status("com.apple.FSEvents"),
        BOOTSTRAP_NOT_PRIVILEGED,
        "Mach lookup of com.apple.FSEvents must be denied"
    );
    assert_eq!(
        look_up_status("com.apple.WindowServer"),
        BOOTSTRAP_NOT_PRIVILEGED,
        "Mach lookup of com.apple.WindowServer must be denied"
    );

    fs::remove_file(&own_sock).expect("unlinking permitted audio-sup.sock");
}

/// Dispatches child stages spawned by [`swtpm_boundaries`]:
/// - `"apply"`: enters `plans::swtpm` and calls `libc::execv` on the allowed binary;
/// - `"probe"`: runs inside the freshly `execv`'d process under `plans::swtpm` Seatbelt;
/// - `"real_swtpm"`: enters `plans::swtpm` and `execv`s real `/opt/homebrew/bin/swtpm socket`.
pub(super) fn run_swtpm_stage(stage: &str) {
    match stage {
        "apply" => swtpm_stage_apply_and_exec(),
        "probe" => swtpm_stage_exec_probe(),
        "real_swtpm" => swtpm_stage_exec_real_swtpm(),
        other => panic!("unknown swtpm test stage: {other}"),
    }
}

fn swtpm_stage_apply_and_exec() {
    let bin = resolve(&PathBuf::from(env::var_os(SWTPM_BIN_VAR).unwrap())).unwrap();
    let state_dir = resolve(&PathBuf::from(env::var_os(SWTPM_STATE_VAR).unwrap())).unwrap();
    let sock = resolve(&PathBuf::from(env::var_os(SWTPM_SOCK_VAR).unwrap())).unwrap();
    let log = resolve(&PathBuf::from(env::var_os(SWTPM_LOG_VAR).unwrap())).unwrap();
    let lib_dir = resolve(&PathBuf::from(env::var_os(SWTPM_LIB_DIR_VAR).unwrap())).unwrap();

    let plan = plans::swtpm(&bin, &state_dir, &sock, &log, &[lib_dir.as_path()]).expect("build plans::swtpm");
    let applied = macos::apply(&plan).expect("apply plans::swtpm");
    assert_eq!(applied.otherwise, Otherwise::Refused);
    assert!(!applied.network && !applied.programs && applied.services == 0);

    // SAFETY: single-threaded child process updating env before `execv`.
    unsafe {
        env::set_var(SWTPM_STAGE_VAR, "probe");
    }
    let c_bin = CString::new(bin.as_os_str().as_bytes()).unwrap();
    let argv: [*const c_char; 2] = [c_bin.as_ptr(), std::ptr::null()];
    // SAFETY: `c_bin` is NUL-terminated and `argv` is null-terminated; on success never returns.
    let rc = unsafe { libc::execv(c_bin.as_ptr(), argv.as_ptr()) };
    panic!("execv({}) failed inside plans::swtpm: rc={rc} err={}", bin.display(), io::Error::last_os_error());
}

fn swtpm_stage_exec_probe() {
    let state_dir = PathBuf::from(env::var_os(SWTPM_STATE_VAR).unwrap());
    let sock = PathBuf::from(env::var_os(SWTPM_SOCK_VAR).unwrap());
    let log = PathBuf::from(env::var_os(SWTPM_LOG_VAR).unwrap());
    let other_sock = PathBuf::from(env::var_os(SWTPM_OTHER_SOCK_VAR).unwrap());
    let outside = PathBuf::from(env::var_os(SWTPM_OUTSIDE_VAR).unwrap());
    let lib_dir = PathBuf::from(env::var_os(SWTPM_LIB_DIR_VAR).unwrap());
    let tcp_port: u16 = env::var(SWTPM_TCP_PORT_VAR).unwrap().parse().unwrap();

    // Positive probe on configured extra_read_dirs: read succeeds, write fails with EPERM.
    assert_eq!(fs::read(lib_dir.join("libtpms.stub")).expect("read extra_read_dir"), b"dylib-stub");
    assert!(
        refused(fs::write(lib_dir.join("tamper.dylib"), b"bad")),
        "writing into extra_read_dir must fail with EPERM"
    );

    // Positive probes: read/write/rename/chmod/unlink inside state_dir, entropy, log, Unix socket.
    let lock_file = state_dir.join(".lock");
    fs::write(&lock_file, b"locked").expect("create state_dir/.lock");
    let tmp_state = state_dir.join("tpm2-00.permall.tmp");
    let permall = state_dir.join("tpm2-00.permall");
    fs::write(&tmp_state, b"tpm2-state-v1").expect("write temp state file");
    fs::set_permissions(&tmp_state, fs::Permissions::from_mode(0o600)).expect("chmod inside state_dir");
    fs::rename(&tmp_state, &permall).expect("rename inside state_dir");
    assert_eq!(fs::read(&permall).expect("read persisted state"), b"tpm2-state-v1");
    fs::remove_file(&lock_file).expect("unlink inside state_dir");

    let mut rand_bytes = [0u8; 16];
    fs::File::open("/dev/urandom").expect("open /dev/urandom").read_exact(&mut rand_bytes).unwrap();
    fs::OpenOptions::new().write(true).open("/dev/null").expect("open /dev/null").write_all(b"ok").unwrap();

    let mut log_file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .expect("create/append log_path inside plans::swtpm");
    log_file.write_all(b"swtpm-probe-started\n").expect("write log_path");

    // Bind exact control socket, chmod 0600, accept external client, echo, and unlink.
    let listener = UnixListener::bind(&sock).expect("bind permitted swtpm socket_path");
    fs::set_permissions(&sock, fs::Permissions::from_mode(0o600)).expect("chmod permitted socket_path");
    let (mut client, _) = listener.accept().expect("accept on permitted socket_path");
    let mut ping = [0u8; 8];
    client.read_exact(&mut ping).expect("read ping on swtpm socket");
    assert_eq!(&ping, b"tpm-ping");
    client.write_all(b"tpm-pong").expect("write pong on swtpm socket");
    drop(client);
    drop(listener);
    fs::remove_file(&sock).expect("unlink permitted socket_path");

    // Negative probes: /etc/passwd, /Users, IP networking, other Unix socket, outside writes,
    // metadata mutations inside state_dir, fork, execv(/bin/echo), and Mach lookups.
    assert!(refused(fs::read("/etc/passwd")), "reading /etc/passwd must fail with EPERM");
    assert!(refused(fs::read_dir("/Users")), "listing /Users must fail with EPERM");
    if let Some(home) = env::var_os("HOME") {
        assert!(refused(fs::read_dir(PathBuf::from(home))), "listing $HOME must fail with EPERM");
    }
    assert!(
        refused(TcpStream::connect(("127.0.0.1", tcp_port))),
        "outbound TCP connect must fail with EPERM"
    );
    assert!(refused(UdpSocket::bind(("127.0.0.1", 0))), "UDP bind must fail with EPERM");
    let dgram = raw_socket(libc::AF_INET, libc::SOCK_DGRAM).expect("socket AF_INET SOCK_DGRAM");
    assert!(
        refused(raw_connect_v4(&dgram, SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 53))),
        "outbound IPv4 UDP connect must fail with EPERM"
    );
    assert!(refused(UnixListener::bind(&other_sock)), "binding different Unix socket must fail with EPERM");
    assert!(
        refused(UnixListener::bind(state_dir.join("disallowed.sock"))),
        "binding Unix socket inside state_dir must fail network-bind with EPERM"
    );
    assert!(refused(fs::read(&outside)), "reading outside state_dir must fail with EPERM");
    assert!(refused(fs::write(&outside, b"bad")), "writing outside state_dir must fail with EPERM");
    assert!(
        refused(fs::write(outside.parent().unwrap().join("escape.txt"), b"bad")),
        "creating file outside state_dir must fail with EPERM"
    );

    let f = fs::OpenOptions::new().read(true).write(true).open(&permall).unwrap();
    // SAFETY: `f` is an owned open descriptor; `name` is NUL-terminated.
    unsafe {
        assert!(
            denied(libc::fsetxattr(
                f.as_raw_fd(),
                c"org.example.tpm".as_ptr(),
                b"x".as_ptr().cast(),
                1,
                0,
                0
            )),
            "xattr mutation inside state_dir must fail with EPERM"
        );
        assert!(denied(libc::fchflags(f.as_raw_fd(), libc::UF_HIDDEN)), "chflags inside state_dir must fail");
    }

    // SAFETY: fork child exits immediately if fork ever unexpectedly succeeded.
    let forked = unsafe { libc::fork() };
    if forked == 0 {
        // SAFETY: child exits directly.
        unsafe { libc::_exit(0) };
    }
    assert!(denied(forked), "fork must fail with EPERM inside plans::swtpm");

    let echo = c"/bin/echo";
    let echo_argv: [*const c_char; 3] = [echo.as_ptr(), c"nope".as_ptr(), std::ptr::null()];
    // SAFETY: static NUL-terminated strings; expected to fail with EPERM without replacing image.
    let exec_rc = unsafe { libc::execv(echo.as_ptr(), echo_argv.as_ptr()) };
    assert!(denied(exec_rc), "execv(/bin/echo) must fail with EPERM inside plans::swtpm");

    assert_eq!(
        look_up_status("com.apple.FSEvents"),
        BOOTSTRAP_NOT_PRIVILEGED,
        "Mach lookup of com.apple.FSEvents must be denied inside plans::swtpm"
    );
}

fn swtpm_stage_exec_real_swtpm() {
    let bin = resolve(&PathBuf::from(env::var_os(SWTPM_BIN_VAR).unwrap())).unwrap();
    let state_dir = resolve(&PathBuf::from(env::var_os(SWTPM_STATE_VAR).unwrap())).unwrap();
    let sock = resolve(&PathBuf::from(env::var_os(SWTPM_SOCK_VAR).unwrap())).unwrap();
    let log = resolve(&PathBuf::from(env::var_os(SWTPM_LOG_VAR).unwrap())).unwrap();

    let mut extra_dirs = Vec::new();
    for candidate in ["/opt/homebrew/lib", "/opt/homebrew/opt", "/opt/homebrew/Cellar"] {
        let p = Path::new(candidate);
        if p.is_dir() {
            extra_dirs.push(p);
        }
    }
    let plan = plans::swtpm(&bin, &state_dir, &sock, &log, &extra_dirs).expect("build real swtpm plan");
    macos::apply(&plan).expect("apply real swtpm plan");

    let args = [
        CString::new(bin.as_os_str().as_bytes()).unwrap(),
        CString::new("socket").unwrap(),
        CString::new("--tpm2").unwrap(),
        CString::new("--tpmstate").unwrap(),
        CString::new(format!("dir={}", state_dir.display())).unwrap(),
        CString::new("--ctrl").unwrap(),
        CString::new(format!("type=unixio,path={}", sock.display())).unwrap(),
        CString::new("--terminate").unwrap(),
        CString::new("--log").unwrap(),
        CString::new(format!("file={}", log.display())).unwrap(),
    ];
    let mut argv: Vec<*const c_char> = args.iter().map(|s| s.as_ptr()).collect();
    argv.push(std::ptr::null());
    // SAFETY: `args` stay live across `execv`; `argv` is null-terminated.
    let rc = unsafe { libc::execv(args[0].as_ptr(), argv.as_ptr()) };
    panic!("execv real swtpm failed: rc={rc} err={}", io::Error::last_os_error());
}

/// Real macOS kernel Seatbelt verification of `plans::swtpm` (`SEC-W3C-15`):
/// 1. Enters `plans::swtpm` and `execv`s an allowed executable, verifying state-dir I/O,
///    permitted Unix socket bind/accept/chmod/unlink, log writes, and strict `EPERM` denials
///    on `/etc/passwd`, `/Users`, IP networking, foreign Unix sockets, outside writes, `fork`,
///    and `execv("/bin/echo")`.
/// 2. If `/opt/homebrew/bin/swtpm` exists on this Mac, ALSO runs real `swtpm socket --tpm2`
///    inside `plans::swtpm` and completes a live `CMD_GET_CAPABILITY` + `CMD_SHUTDOWN` exchange.
pub(super) fn swtpm_boundaries() {
    let folder = folder();
    let state_dir = folder.join("tpm");
    let lib_dir = folder.join("Frameworks");
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&lib_dir).unwrap();
    fs::write(lib_dir.join("libtpms.stub"), b"dylib-stub").unwrap();
    let sock = folder.join("tpm.sock");
    let other_sock = folder.join("other.sock");
    let log = folder.join("swtpm.log");
    let outside = folder.join("outside.txt");
    fs::write(&outside, b"secret").unwrap();

    let tcp = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let tcp_port = tcp.local_addr().unwrap().port();
    let exe = resolve(&env::current_exe().unwrap()).unwrap();

    let mut child = Command::new(&exe)
        .env(SWTPM_STAGE_VAR, "apply")
        .env(SWTPM_BIN_VAR, &exe)
        .env(SWTPM_STATE_VAR, &state_dir)
        .env(SWTPM_SOCK_VAR, &sock)
        .env(SWTPM_LOG_VAR, &log)
        .env(SWTPM_OTHER_SOCK_VAR, &other_sock)
        .env(SWTPM_OUTSIDE_VAR, &outside)
        .env(SWTPM_LIB_DIR_VAR, &lib_dir)
        .env(SWTPM_TCP_PORT_VAR, tcp_port.to_string())
        .spawn()
        .expect("spawn swtpm apply+exec child");

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut stream = loop {
        match UnixStream::connect(&sock) {
            Ok(s) => break s,
            Err(e) if e.kind() == ErrorKind::NotFound || e.kind() == ErrorKind::ConnectionRefused => {
                if let Some(st) = child.try_wait().unwrap() {
                    panic!("swtpm probe child exited early before binding socket: {st}");
                }
                assert!(Instant::now() < deadline, "timed out waiting for jailed swtpm probe socket");
                thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!("unexpected error connecting to probe socket: {e}"),
        }
    };
    stream.write_all(b"tpm-ping").unwrap();
    let mut pong = [0u8; 8];
    stream.read_exact(&mut pong).unwrap();
    assert_eq!(&pong, b"tpm-pong");
    drop(stream);

    let status = child.wait().expect("wait swtpm probe child");
    assert!(status.success(), "swtpm_boundaries probe child failed: {status}");
    assert_eq!(fs::read(state_dir.join("tpm2-00.permall")).unwrap(), b"tpm2-state-v1");
    assert_eq!(fs::read_to_string(&log).unwrap(), "swtpm-probe-started\n");
    assert!(!sock.exists(), "probe child should have unlinked its permitted socket");

    // If Homebrew swtpm is installed on this host, also verify real `swtpm socket` inside Seatbelt.
    let real_swtpm = Path::new("/opt/homebrew/bin/swtpm");
    if real_swtpm.is_file() {
        let real_state = folder.join("real-tpm");
        fs::create_dir_all(&real_state).unwrap();
        let real_sock = folder.join("real-tpm.sock");
        let real_log = folder.join("real-swtpm.log");

        let mut swtpm_child = Command::new(&exe)
            .env(SWTPM_STAGE_VAR, "real_swtpm")
            .env(SWTPM_BIN_VAR, real_swtpm)
            .env(SWTPM_STATE_VAR, &real_state)
            .env(SWTPM_SOCK_VAR, &real_sock)
            .env(SWTPM_LOG_VAR, &real_log)
            .spawn()
            .expect("spawn jailed real swtpm child");

        let dl = Instant::now() + Duration::from_secs(5);
        let mut ctrl = loop {
            match UnixStream::connect(&real_sock) {
                Ok(s) => break s,
                Err(e) if e.kind() == ErrorKind::NotFound || e.kind() == ErrorKind::ConnectionRefused => {
                    if let Some(st) = swtpm_child.try_wait().unwrap() {
                        let log_txt = fs::read_to_string(&real_log).unwrap_or_default();
                        panic!("jailed real swtpm exited early ({st}): {log_txt}");
                    }
                    assert!(Instant::now() < dl, "timed out waiting for jailed real swtpm socket");
                    thread::sleep(Duration::from_millis(15));
                }
                Err(e) => panic!("unexpected error connecting to real swtpm socket: {e}"),
            }
        };
        // CMD_GET_CAPABILITY = 0x0000_0001 -> 8-byte big-endian capability bitmask.
        ctrl.write_all(&1u32.to_be_bytes()).unwrap();
        let mut caps = [0u8; 8];
        ctrl.read_exact(&mut caps).expect("read CMD_GET_CAPABILITY response from jailed swtpm");
        assert_ne!(u64::from_be_bytes(caps), 0, "expected non-zero swtpm capabilities");
        // CMD_SHUTDOWN = 0x0000_0003 -> 4-byte status 0 and clean process exit (`--terminate`).
        ctrl.write_all(&3u32.to_be_bytes()).unwrap();
        let mut rc_buf = [0u8; 4];
        let _ = ctrl.read_exact(&mut rc_buf);
        drop(ctrl);

        let st = swtpm_child.wait().expect("wait jailed real swtpm");
        assert!(st.success(), "jailed real swtpm exited with {st}");
    }
}
