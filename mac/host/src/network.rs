// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Per-machine networking settings: NAT (default, with optional port forwards), macOS `vmnet`
//! bridged networking, or offline (`none`), plus custom MAC addresses.
//!
//! Validation rules reuse `guesthouse_settings_core::linux_host` where host rules overlap (MAC
//! syntax/unicast checks and interface names).

use crate::snapshots::refuse_unless_stopped;
use crate::store;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::ffi::CStr;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;

pub use guesthouse_settings_core::linux_host::{CONTROL_MAC, interface_name_problem, mac_problem, read_mac};

/// QEMU's default NIC MAC; generated MACs avoid both this and `CONTROL_MAC`.
pub const DEFAULT_MAC: &str = "52:54:00:12:34:56";
const MAC_PREFIX: &str = "52:54:00";

/// Unprivileged macOS processes cannot bind below 1024 without root.
pub const MIN_HOST_PORT: u16 = 1024;
/// Maximum forwarded ports per machine.
pub const MAX_FORWARDS: usize = 32;

/// How a machine reaches the network.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum NetworkMode {
    #[default]
    Nat,
    None,
    Bridged,
}

impl NetworkMode {
    pub fn name(self) -> &'static str {
        match self {
            NetworkMode::Nat => "nat",
            NetworkMode::None => "none",
            NetworkMode::Bridged => "bridged",
        }
    }
}

/// Transport protocol for a `hostfwd` rule.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Tcp,
    Udp,
}

impl Protocol {
    pub fn name(self) -> &'static str {
        match self {
            Protocol::Tcp => "tcp",
            Protocol::Udp => "udp",
        }
    }
}

/// Loopback host-to-guest port forward (`127.0.0.1:<host>-:<guest>`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct PortForward {
    pub protocol: Protocol,
    pub host: u16,
    pub guest: u16,
}

/// Network configuration stored under `"network"` in `machine.json`.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkSettings {
    #[serde(default)]
    pub mode: NetworkMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forwards: Vec<PortForward>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge_interface: Option<String>,
}

/// Normalizes user-entered MAC formatting and trims optional strings.
pub fn normalize(mut settings: NetworkSettings) -> NetworkSettings {
    settings.mac = settings
        .mac
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| read_mac(raw).unwrap_or_else(|| raw.to_lowercase()));
    settings.bridge_interface =
        settings.bridge_interface.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    settings
}

/// Validates `settings` against host constraints, `remote_port`, and `others` (`(machine_name, &net)`).
pub fn validate(
    settings: &NetworkSettings,
    others: &[(&str, &NetworkSettings)],
    remote_port: Option<u16>,
) -> Vec<String> {
    let mut problems = Vec::new();
    if let Some(mac) = settings.mac.as_deref().filter(|s| !s.is_empty()) {
        if let Some(problem) = mac_problem(mac) {
            problems.push(problem);
        } else if others.iter().any(|(_, other)| other.mac.as_deref() == Some(mac)) {
            problems.push("Another machine already uses this MAC address.".into());
        }
    }
    if let Some(iface) = settings.bridge_interface.as_deref().filter(|s| !s.is_empty()) {
        if let Some(problem) = interface_name_problem(iface) {
            problems.push(problem);
        }
    } else if settings.mode == NetworkMode::Bridged {
        problems.push("Choose a host network interface to bridge to.".into());
    }
    if settings.mode != NetworkMode::Nat && !settings.forwards.is_empty() {
        problems.push("Port forwarding only applies when NAT networking is selected.".into());
    }
    if settings.forwards.len() > MAX_FORWARDS {
        problems.push(format!("Choose at most {MAX_FORWARDS} port forwards per machine."));
    }
    let mut seen = HashSet::new();
    for item in &settings.forwards {
        if item.guest == 0 {
            problems.push("Guest port must be from 1 to 65535.".into());
        }
        if item.host < MIN_HOST_PORT {
            problems.push(format!(
                "Host port {} is below {MIN_HOST_PORT}; choose a port from {MIN_HOST_PORT} to 65535.",
                item.host
            ));
        }
        if !seen.insert((item.protocol, item.host)) {
            problems.push(format!(
                "{} port {} is forwarded more than once.",
                item.protocol.name().to_uppercase(),
                item.host
            ));
        }
        if item.protocol == Protocol::Tcp && remote_port == Some(item.host) {
            problems
                .push(format!("Host port {} is already used by screen sharing for this machine.", item.host));
        }
        if let Some((other_name, _)) = others.iter().find(|(_, other)| {
            other.forwards.iter().any(|f| f.protocol == item.protocol && f.host == item.host)
        }) {
            problems.push(format!(
                "{} port {} is already forwarded for {other_name}.",
                item.protocol.name().to_uppercase(),
                item.host
            ));
        }
    }
    problems
}

/// Generates a random QEMU-range MAC (`52:54:00:xx:xx:xx`) distinct from `taken` and reserved ones.
pub fn new_mac<'a>(taken: impl IntoIterator<Item = &'a str> + Clone) -> String {
    loop {
        let mut bytes = [0u8; 3];
        if fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).is_err() {
            bytes = [0x42, 0x17, 0x99];
        }
        let mac = format!("{MAC_PREFIX}:{:02x}:{:02x}:{:02x}", bytes[0], bytes[1], bytes[2]);
        if mac != DEFAULT_MAC && mac != CONTROL_MAC && !taken.clone().into_iter().any(|old| old == mac) {
            return mac;
        }
    }
}

type VmnetCopySharedList = unsafe extern "C" fn() -> *mut libc::c_void;

unsafe extern "C" {
    fn xpc_array_get_count(xarray: *mut libc::c_void) -> usize;
    fn xpc_array_get_string(xarray: *mut libc::c_void, index: usize) -> *const libc::c_char;
    fn xpc_release(object: *mut libc::c_void);
}

/// Queries `vmnet_copy_shared_interface_list()` (which returns a retained `xpc_object_t` array of
/// interface names usable with `VMNET_BRIDGED_MODE`) via `dlopen`/`dlsym`.
///
/// Returns `None` if `vmnet.framework` is unavailable or returns a null/empty list so callers can
/// fall back to the `getifaddrs` candidates.
fn vmnet_bridgable_interfaces() -> Option<HashSet<String>> {
    static COPY_LIST: OnceLock<Option<VmnetCopySharedList>> = OnceLock::new();
    let copy_list = (*COPY_LIST.get_or_init(|| {
        // SAFETY: static NUL-terminated path; keep the Apple framework loaded for the process
        // lifetime rather than `dlclose`-ing it.
        let handle = unsafe {
            libc::dlopen(
                c"/System/Library/Frameworks/vmnet.framework/vmnet".as_ptr(),
                libc::RTLD_LAZY | libc::RTLD_LOCAL,
            )
        };
        if handle.is_null() {
            return None;
        }
        // SAFETY: `handle` is a valid handle returned by `dlopen`.
        let sym = unsafe { libc::dlsym(handle, c"vmnet_copy_shared_interface_list".as_ptr()) };
        if sym.is_null() {
            return None;
        }
        // SAFETY: `<vmnet/vmnet.h>` declares `xpc_object_t __nullable vmnet_copy_shared_interface_list(void)`.
        Some(unsafe { std::mem::transmute::<*mut libc::c_void, VmnetCopySharedList>(sym) })
    }))?;

    // SAFETY: `copy_list` returns a retained XPC array of C strings, or null.
    let list = unsafe { copy_list() };
    if list.is_null() {
        return None;
    }
    struct XpcGuard(*mut libc::c_void);
    impl Drop for XpcGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a non-null retained XPC object from `vmnet_copy_shared_interface_list`.
            unsafe { xpc_release(self.0) };
        }
    }
    let _guard = XpcGuard(list);

    // SAFETY: `list` is a non-null XPC array returned by `vmnet_copy_shared_interface_list`.
    let count = unsafe { xpc_array_get_count(list) };
    let mut allowed = HashSet::with_capacity(count);
    for i in 0..count {
        // SAFETY: `i < count`; the returned pointer stays valid while `list` is alive.
        let ptr = unsafe { xpc_array_get_string(list, i) };
        if !ptr.is_null()
            && let Ok(name) = unsafe { CStr::from_ptr(ptr) }.to_str()
            && !name.is_empty()
        {
            allowed.insert(name.to_owned());
        }
    }
    (!allowed.is_empty()).then_some(allowed)
}

fn filter_bridgable_interfaces(
    candidates: BTreeSet<String>,
    vmnet_allowed: Option<&HashSet<String>>,
) -> Vec<String> {
    if let Some(allowed) = vmnet_allowed
        && !allowed.is_empty()
    {
        return candidates.into_iter().filter(|name| allowed.contains(name)).collect();
    }
    candidates.into_iter().collect()
}

/// Lists active non-loopback ethernet/Wi-Fi/bridge interface names on this Mac (`en*`, `bridge*`),
/// intersected with `vmnet_copy_shared_interface_list()` when non-empty so non-bridgable
/// Thunderbolt/virtual bridge interfaces are excluded.
pub fn list_host_interfaces() -> Vec<String> {
    struct Guard(*mut libc::ifaddrs);
    impl Drop for Guard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: pointer returned by `libc::getifaddrs`.
                unsafe { libc::freeifaddrs(self.0) };
            }
        }
    }

    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: valid out-pointer passed to `getifaddrs`.
    if unsafe { libc::getifaddrs(&raw mut head) } != 0 || head.is_null() {
        return Vec::new();
    }
    let _guard = Guard(head);
    let mut names = BTreeSet::new();
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: `cur` walks the linked list allocated by `getifaddrs`.
        let ifa = unsafe { &*cur };
        let flags = ifa.ifa_flags as i32;
        let up = (flags & libc::IFF_UP) != 0 && (flags & libc::IFF_LOOPBACK) == 0;
        let is_link = !ifa.ifa_addr.is_null()
            && unsafe { (*ifa.ifa_addr).sa_family } == libc::AF_LINK as libc::sa_family_t;
        if up && is_link && !ifa.ifa_name.is_null() {
            // SAFETY: `ifa_name` is a valid C string for the interface.
            if let Ok(name) = unsafe { CStr::from_ptr(ifa.ifa_name) }.to_str()
                && (name.starts_with("en") || name.starts_with("bridge"))
            {
                names.insert(name.to_owned());
            }
        }
        cur = ifa.ifa_next;
    }
    let vmnet_allowed = vmnet_bridgable_interfaces();
    filter_bridgable_interfaces(names, vmnet_allowed.as_ref())
}

/// Saves validated network settings for stopped machine `id`.
pub fn set_network(machines: &Path, id: &str, settings: NetworkSettings) -> Result<(), Vec<String>> {
    let machine = store::find(machines, id).map_err(|e| vec![e])?;
    refuse_unless_stopped(machines, &machine).map_err(|e| vec![e])?;
    let normalized = normalize(settings);
    let all = store::list(machines).map(|l| l.machines).unwrap_or_default();
    let others: Vec<(&str, &NetworkSettings)> =
        all.iter().filter(|m| m.id != machine.id).map(|m| (m.name.as_str(), &m.network)).collect();
    let problems = validate(&normalized, &others, machine.remote_port);
    if !problems.is_empty() {
        return Err(problems);
    }
    let encoded = serde_json::to_value(&normalized).map_err(|e| vec![e.to_string()])?;
    store::update_settings_json(machines, id, |json| {
        json["network"] = encoded;
        Ok(())
    })
    .map_err(|e| vec![e])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch() -> Scratch {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("gh-network-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Scratch(path)
    }

    #[test]
    fn validates_mac_ports_collisions_and_bridged_interface() {
        let bad_mac = normalize(NetworkSettings {
            mode: NetworkMode::Nat,
            mac: Some("01:23:45:67:89:ab".into()),
            ..Default::default()
        });
        assert!(validate(&bad_mac, &[], None).iter().any(|p| p.contains("multicast")));

        let dup_forward = NetworkSettings {
            mode: NetworkMode::Nat,
            forwards: vec![
                PortForward { protocol: Protocol::Tcp, host: 2222, guest: 22 },
                PortForward { protocol: Protocol::Tcp, host: 2222, guest: 2222 },
            ],
            ..Default::default()
        };
        assert!(validate(&dup_forward, &[], None).iter().any(|p| p.contains("more than once")));

        let priv_port = NetworkSettings {
            mode: NetworkMode::Nat,
            forwards: vec![PortForward { protocol: Protocol::Tcp, host: 80, guest: 80 }],
            ..Default::default()
        };
        assert!(validate(&priv_port, &[], None).iter().any(|p| p.contains("below 1024")));

        let bridged_missing = NetworkSettings { mode: NetworkMode::Bridged, ..Default::default() };
        assert!(validate(&bridged_missing, &[], None).iter().any(|p| p.contains("interface")));

        let good = normalize(NetworkSettings {
            mode: NetworkMode::Nat,
            mac: Some("52-54-00-AA-BB-CC".into()),
            forwards: vec![PortForward { protocol: Protocol::Tcp, host: 2222, guest: 22 }],
            ..Default::default()
        });
        assert_eq!(good.mac.as_deref(), Some("52:54:00:aa:bb:cc"));
        assert!(validate(&good, &[], None).is_empty());
        assert!(validate(&good, &[], Some(2222)).iter().any(|p| p.contains("screen sharing")));
        assert!(validate(&good, &[("Ubuntu", &good)], None).iter().any(|p| p.contains("MAC")));
    }

    #[test]
    fn generated_mac_passes_validation_and_avoids_taken() {
        let taken = [DEFAULT_MAC, CONTROL_MAC, "52:54:00:01:02:03"];
        let mac = new_mac(taken);
        assert!(mac_problem(&mac).is_none());
        assert!(!taken.contains(&mac.as_str()));
    }

    #[test]
    fn large_mtu_defaults_on_for_linux_nat_with_explicit_opt_out() {
        let root = scratch();
        let machines = root.0.join("Machines");
        for (id, kind, extra, enabled) in [
            ("default", "linux", "", true),
            ("on", "linux", r#", "large_mtu": true"#, true),
            ("off", "linux", r#", "large_mtu": false"#, false),
            ("none", "linux", r#", "large_mtu": true, "network": {"mode": "none"}"#, false),
            ("bridged", "linux", r#", "network": {"mode": "bridged", "bridge_interface": "en0"}"#, false),
            ("win", "windows", r#", "large_mtu": true"#, false),
            ("win-default", "windows", "", false),
        ] {
            let dir = machines.join(id);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join(store::MACHINE_FILE),
                format!(
                    r#"{{"name": "{id}", "kind": "{kind}", "cores": 1, "memory_mb": 1, "disk": "d",
                        "firmware_code": "c", "firmware_vars": "v"{extra}}}"#
                ),
            )
            .unwrap();
            assert_eq!(store::find(&machines, id).unwrap().launch.unwrap().large_mtu, enabled, "{id}");
        }
    }

    #[test]
    fn set_network_round_trips_through_store() {
        let root = scratch();
        let machines = root.0.join("Machines");
        let dir = machines.join("win");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(store::MACHINE_FILE),
            serde_json::json!({
                "name": "Win",
                "kind": "windows",
                "cores": 2,
                "memory_mb": 2048,
                "disk": "disk.img",
            })
            .to_string(),
        )
        .unwrap();

        let net = NetworkSettings {
            mode: NetworkMode::Nat,
            mac: Some("52:54:00:ab:cd:ef".into()),
            forwards: vec![PortForward { protocol: Protocol::Udp, host: 5000, guest: 5000 }],
            bridge_interface: None,
        };
        set_network(&machines, "win", net.clone()).unwrap();
        let loaded = store::find(&machines, "win").unwrap();
        assert_eq!(loaded.network, net);

        // Setting bridge interface while still in NAT preserves it for a later mode switch to bridged.
        let staged = NetworkSettings {
            mode: NetworkMode::Nat,
            bridge_interface: Some("en0".into()),
            ..Default::default()
        };
        set_network(&machines, "win", staged).unwrap();
        let mut after_stage = store::find(&machines, "win").unwrap().network;
        assert_eq!(after_stage.bridge_interface.as_deref(), Some("en0"));
        after_stage.mode = NetworkMode::Bridged;
        set_network(&machines, "win", after_stage).unwrap();
        let bridged = store::find(&machines, "win").unwrap().network;
        assert_eq!(bridged.mode, NetworkMode::Bridged);
        assert_eq!(bridged.bridge_interface.as_deref(), Some("en0"));
    }

    #[test]
    fn filter_bridgable_interfaces_intersects_vmnet_list_and_falls_back_when_empty() {
        let candidates: BTreeSet<String> =
            ["bridge0", "en0", "en1", "en2"].into_iter().map(str::to_owned).collect();
        let allowed: HashSet<String> = ["en0", "en7"].into_iter().map(str::to_owned).collect();
        assert_eq!(filter_bridgable_interfaces(candidates.clone(), Some(&allowed)), vec!["en0"]);

        let empty = HashSet::new();
        assert_eq!(
            filter_bridgable_interfaces(candidates.clone(), Some(&empty)),
            vec!["bridge0", "en0", "en1", "en2"]
        );
        assert_eq!(
            filter_bridgable_interfaces(candidates, None),
            vec!["bridge0", "en0", "en1", "en2"]
        );

        let host_ifaces = list_host_interfaces();
        if let Some(vmnet) = vmnet_bridgable_interfaces() {
            for iface in &host_ifaces {
                assert!(vmnet.contains(iface), "{iface} not in vmnet shared list {vmnet:?}");
            }
        }
    }
}
