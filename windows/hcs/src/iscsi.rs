//! Windows' own iSCSI initiator, logged in to Guesthouse's target on this host, so a disk made in
//! Guesthouse becomes a disk Windows has, which HCS can pass through to a guest. The session is
//! never persistent: nothing logs in again after a restart. Also who holds a connection to the
//! target, which only Windows' kernel may.

use crate::error::{Error, Result, check_win32};
use crate::text::wide;
use std::net::SocketAddrV4;
use std::ptr::{null, null_mut};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
};
use windows_sys::Win32::Networking::WinSock::AF_INET;
use windows_sys::Win32::Storage::FileSystem::FILE_DEVICE_DISK;
use windows_sys::Win32::Storage::IscsiDisc::{
    AddIScsiStaticTargetW, GetDevicesForIScsiSessionW, ISCSI_CHAP_AUTH_TYPE, ISCSI_DEVICE_ON_SESSIONW,
    ISCSI_LOGIN_OPTIONS, ISCSI_TARGET_PORTAL_GROUPW, ISCSI_TARGET_PORTALW, ISCSI_UNIQUE_SESSION_ID,
    LoginIScsiTargetW, LogoutIScsiTarget, RemoveIScsiStaticTargetW,
};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, ControlService, OpenSCManagerW, OpenServiceW, QueryServiceStatus,
    QueryServiceStatusEx, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_CONTROL_STOP,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START, SERVICE_STATUS, SERVICE_STATUS_PROCESS,
    SERVICE_STOP, StartServiceW,
};

/// The initiator's service, which is installed with Windows and starts by hand.
pub const SERVICE: &str = "MSiSCSI";
/// How long the service may take to start.
const SERVICE_START_WAIT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(100);
/// The login options' fields this sets, as iscsidsc.h numbers them.
const OPTION_USERNAME: u32 = 0x20;
const OPTION_PASSWORD: u32 = 0x40;
const OPTION_AUTH_TYPE: u32 = 0x80;
/// Any of the initiator's ports.
const ANY_PORT: u32 = u32::MAX;
/// How many devices a session is asked for at once; a session to this target has one.
const DEVICE_ROOM: usize = 4;
/// The process Windows shows a connection the kernel made of its own as.
pub const SYSTEM_PROCESS: u32 = 4;
/// The initiator's own errors, as iscsierr.h numbers them: these aren't Win32 errors.
const ISCSI_ERRORS: u32 = 0xEFFF_0000;
const ISCSI_ERROR_NAMES: &[(u32, &str)] = &[
    (0xEFFF_0002, "the login failed"),
    (0xEFFF_0003, "the connection failed"),
    (0xEFFF_0009, "the target refused the CHAP secret"),
    (0xEFFF_0018, "the initiator knows a target of that name already"),
    (0xEFFF_0029, "the initiator doesn't know the target"),
];

/// As `check_win32`, keeping an initiator's error whole, with what it means where that's known.
fn check_iscsi(error: u32, doing: &str) -> Result<()> {
    if error & 0xFFFF_0000 != ISCSI_ERRORS {
        return check_win32(error, doing);
    }
    let meaning = ISCSI_ERROR_NAMES.iter().find(|(code, _)| *code == error).map(|(_, name)| name.to_string());
    Err(Error::new(doing, error as i32, meaning))
}

/// The target as one the initiator knows, at 127.0.0.1:`port`, for this run only: the initiator
/// logs in only to targets it knows. Gone when the service stops, or when `forget_target` is called.
fn know_target(name: &[u16], port: u16) -> Result<()> {
    let mut group = ISCSI_TARGET_PORTAL_GROUPW { Count: 1, Portals: [portal(port)] };
    // SAFETY: the name ends in a zero; the group lives through the call; no alias, mappings or
    // login options.
    let error =
        unsafe { AddIScsiStaticTargetW(name.as_ptr(), null(), 0, false, null_mut(), null_mut(), &mut group) };
    check_iscsi(error, "Telling Windows' iSCSI initiator of the guest's disk's target")
}

fn forget_target(name: &[u16]) {
    // SAFETY: the name ends in a zero. Nothing can be done here if it fails.
    unsafe { RemoveIScsiStaticTargetW(name.as_ptr()) };
}

fn portal(port: u16) -> ISCSI_TARGET_PORTALW {
    let mut portal: ISCSI_TARGET_PORTALW = unsafe { std::mem::zeroed() };
    for (unit, place) in "127.0.0.1".encode_utf16().zip(portal.Address.iter_mut()) {
        *place = unit;
    }
    portal.Socket = port;
    portal
}

/// Starts the initiator's service if it isn't running. Returns whether this started it, so the
/// caller can stop it again.
pub fn start_service() -> Result<bool> {
    with_service(SERVICE_START | SERVICE_QUERY_STATUS, |service| {
        if running(service) {
            return Ok(false);
        }
        // SAFETY: the service is open for starting; no arguments.
        if unsafe { StartServiceW(service, 0, null()) } == 0 {
            return Err(Error::last(format!("Starting {SERVICE}")));
        }
        let since = Instant::now();
        while !running(service) {
            if since.elapsed() > SERVICE_START_WAIT {
                return Err(Error::new(format!("{SERVICE} didn't start in time"), -1, None));
            }
            thread::sleep(POLL);
        }
        Ok(true)
    })
}

/// Stops the initiator's service, as when this started it.
pub fn stop_service() -> Result<()> {
    with_service(SERVICE_STOP, |service| {
        let mut status: SERVICE_STATUS = unsafe { std::mem::zeroed() };
        // SAFETY: the service is open for stopping, and the status is written into.
        if unsafe { ControlService(service, SERVICE_CONTROL_STOP, &mut status) } == 0 {
            return Err(Error::last(format!("Stopping {SERVICE}")));
        }
        Ok(())
    })
}

/// The process the initiator's service runs in, while it runs. The connections a login makes are
/// shown as this process's.
pub fn service_process() -> Option<u32> {
    with_service(SERVICE_QUERY_STATUS, |service| {
        // SAFETY: an all-zero status is valid.
        let mut status: SERVICE_STATUS_PROCESS = unsafe { std::mem::zeroed() };
        let mut needed = 0;
        // SAFETY: the service is open for asking, and the buffer is a SERVICE_STATUS_PROCESS.
        let asked = unsafe {
            QueryServiceStatusEx(
                service,
                SC_STATUS_PROCESS_INFO,
                (&raw mut status).cast(),
                size_of::<SERVICE_STATUS_PROCESS>() as u32,
                &mut needed,
            )
        };
        let running = asked != 0 && status.dwCurrentState == SERVICE_RUNNING && status.dwProcessId != 0;
        Ok(running.then_some(status.dwProcessId))
    })
    .ok()
    .flatten()
}

fn running(service: windows_sys::Win32::System::Services::SC_HANDLE) -> bool {
    let mut status: SERVICE_STATUS = unsafe { std::mem::zeroed() };
    // SAFETY: the service is open for asking, and the status is written into.
    let asked = unsafe { QueryServiceStatus(service, &mut status) };
    asked != 0 && status.dwCurrentState == SERVICE_RUNNING
}

fn with_service<T>(
    access: u32,
    work: impl FnOnce(windows_sys::Win32::System::Services::SC_HANDLE) -> Result<T>,
) -> Result<T> {
    // SAFETY: the local machine's default database.
    let manager = unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) };
    if manager.is_null() {
        return Err(Error::last("Opening the service manager"));
    }
    let name = wide(SERVICE);
    // SAFETY: the manager is open and the name ends in a zero.
    let service = unsafe { OpenServiceW(manager, name.as_ptr(), access) };
    let done = if service.is_null() {
        Err(Error::last(format!("Opening {SERVICE}")))
    } else {
        let done = work(service);
        // SAFETY: the handle came from OpenServiceW and isn't used after this.
        unsafe { CloseServiceHandle(service) };
        done
    };
    // SAFETY: the handle came from OpenSCManagerW and isn't used after this.
    unsafe { CloseServiceHandle(manager) };
    done
}

/// A session of Windows' initiator with a target, logged out when dropped, and the target
/// forgotten.
pub struct Session {
    id: ISCSI_UNIQUE_SESSION_ID,
    logged_in: bool,
    target: Vec<u16>,
}

/// Logs Windows' initiator in to `target` at 127.0.0.1:`port`, with one-way CHAP as `user` and
/// `secret` (12 to 16 bytes, as Windows wants without IPsec). The initiator is told of the target
/// first, for this run only.
pub fn log_in(target: &str, port: u16, user: &str, secret: &[u8]) -> Result<Session> {
    let name = wide(target);
    know_target(&name, port)?;
    let mut portal = portal(port);
    let mut user = user.as_bytes().to_vec();
    let mut secret = secret.to_vec();
    let mut options = ISCSI_LOGIN_OPTIONS {
        InformationSpecified: OPTION_AUTH_TYPE | OPTION_USERNAME | OPTION_PASSWORD,
        AuthType: ISCSI_CHAP_AUTH_TYPE,
        UsernameLength: user.len() as u32,
        PasswordLength: secret.len() as u32,
        Username: user.as_mut_ptr(),
        Password: secret.as_mut_ptr(),
        ..Default::default()
    };
    let mut session = ISCSI_UNIQUE_SESSION_ID::default();
    let mut connection = ISCSI_UNIQUE_SESSION_ID::default();
    // SAFETY: the name ends in a zero; the portal and options live through the call, with the
    // name and secret they point at; the two IDs are written into.
    let error = unsafe {
        LoginIScsiTargetW(
            name.as_ptr(),
            false,
            null(),
            ANY_PORT,
            &mut portal,
            0,
            null_mut(),
            &mut options,
            0,
            null(),
            false,
            &mut session,
            &mut connection,
        )
    };
    secret.fill(0);
    if let Err(error) =
        check_iscsi(error, &format!("Logging Windows' iSCSI initiator in to {target} on port {port}"))
    {
        forget_target(&name);
        return Err(error);
    }
    Ok(Session { id: session, logged_in: true, target: name })
}

impl Session {
    /// The number of the disk the session brought, as in `\\.\PhysicalDrive3`, once Windows has it. It
    /// may be another drive's a moment later, so whoever uses it asks the drive first what it is
    /// ([`crate::host_drive`]). A session with more than one disk isn't one with our target.
    pub fn disk_number(&mut self, wait: Duration) -> Result<u32> {
        let since = Instant::now();
        loop {
            let mut devices = [ISCSI_DEVICE_ON_SESSIONW::default(); DEVICE_ROOM];
            let mut count = DEVICE_ROOM as u32;
            // SAFETY: the array holds as many devices as the count says.
            let error = unsafe { GetDevicesForIScsiSessionW(&mut self.id, &mut count, devices.as_mut_ptr()) };
            if error == 0 || error == ERROR_INSUFFICIENT_BUFFER {
                let disks: Vec<u32> = devices
                    .iter()
                    .take((count as usize).min(DEVICE_ROOM))
                    .map(|device| device.StorageDeviceNumber)
                    .filter(|device| device.DeviceType == FILE_DEVICE_DISK && device.DeviceNumber != u32::MAX)
                    .map(|device| device.DeviceNumber)
                    .collect();
                match disks[..] {
                    [] => {}
                    [number] => return Ok(number),
                    _ => return Err(Error::new("The iSCSI session has more than one disk", -1, None)),
                }
            }
            if since.elapsed() > wait {
                return Err(Error::new("Windows didn't show the iSCSI session's disk in time", -1, None));
            }
            thread::sleep(POLL);
        }
    }

    /// Logs out; the target is forgotten as the session is dropped.
    pub fn log_out(mut self) -> Result<()> {
        self.logged_in = false;
        // SAFETY: the ID is the one the login gave.
        check_iscsi(unsafe { LogoutIScsiTarget(&mut self.id) }, "Logging Windows' iSCSI initiator out")
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.logged_in {
            // SAFETY: as in `log_out`; nothing can be done here if it fails.
            unsafe { LogoutIScsiTarget(&mut self.id) };
        }
        forget_target(&self.target);
    }
}

/// The process holding the IPv4 TCP connection from `local` to `remote`, as its owner sees it.
pub fn connection_owner(local: SocketAddrV4, remote: SocketAddrV4) -> Option<u32> {
    let mut size = 0u32;
    // SAFETY: a null table asks only for the size needed.
    unsafe {
        GetExtendedTcpTable(null_mut(), &mut size, 0, AF_INET as u32, TCP_TABLE_OWNER_PID_CONNECTIONS, 0)
    };
    // Room for a few more rows, in case connections come between the two calls.
    let mut table = vec![0u32; (size as usize / 4) + 64];
    let mut size = (table.len() * 4) as u32;
    // SAFETY: the table is as long as the size given.
    let error = unsafe {
        GetExtendedTcpTable(
            table.as_mut_ptr().cast(),
            &mut size,
            0,
            AF_INET as u32,
            TCP_TABLE_OWNER_PID_CONNECTIONS,
            0,
        )
    };
    if error != 0 {
        return None;
    }
    let count = table[0] as usize;
    let words = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
    let port = |port: u16| u16::to_be(port) as u32;
    let address = |address: SocketAddrV4| u32::from_ne_bytes(address.ip().octets());
    table[1..].chunks_exact(words).take(count).find_map(|row| {
        let [_state, local_address, local_port, remote_address, remote_port, pid] = row[..6] else {
            return None;
        };
        let matches = local_address == address(local)
            && local_port & 0xFFFF == port(local.port())
            && remote_address == address(remote)
            && remote_port & 0xFFFF == port(remote.port());
        matches.then_some(pid)
    })
}
