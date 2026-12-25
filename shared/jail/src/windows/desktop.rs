//! A desktop for a machine's jailed programs that may make win32k calls. There is nothing to see on it, as none of
//! them has a window.
//!
//! It's in another window station than the user's: one of its own where this program may name one, or else the one
//! that Windows names after the logon, which is made here if it isn't there yet.
//!
//! Who may open the desktop is in the desktop's own list.

use super::handed_down::start_apart;
use super::own_access::OwnAccess;
use super::user32::User32;
use super::{check, wide};
use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};
use windows_sys::Win32::Foundation::{DuplicateHandle, ERROR_ACCESS_DENIED, GENERIC_ALL, GENERIC_READ};
use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, SECURITY_ATTRIBUTES};
use windows_sys::Win32::System::StationsAndDesktops::{HDESK, HWINSTA, UOI_NAME};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// The right to make a desktop in a station, as in Windows' SDK.
const WINSTA_CREATEDESKTOP: u32 = 8;
/// Fails for a station that is there already, as in Windows' SDK: somebody else would have made it.
const CWF_CREATE_ONLY: u32 = 1;
const STATION_RIGHTS: u32 = GENERIC_READ | WINSTA_CREATEDESKTOP;
/// Kilobytes for the desktop's windows. The program has none, and Windows would set aside twelve times as much.
const HEAP: u32 = 64;

/// This process is in one station at a time, and goes to the other to make a desktop there.
static STATION: Mutex<()> = Mutex::new(());

/// The desktop, and the station that it is in. A program finds both by their names once it makes its first win32k
/// call, so somebody has to have them open until then.
pub struct Desktop {
    user32: User32,
    station: HWINSTA,
    desktop: HDESK,
    /// For the start, with a zero at its end.
    name: Vec<u16>,
}

// SAFETY: these are handles of the process, not of a thread, and nothing is done with them but to close them once.
unsafe impl Send for Desktop {}
// SAFETY: as above.
unsafe impl Sync for Desktop {}

impl Desktop {
    /// One by the name `own` that only programs with this `access` get at, besides their user and the system. If it can
    /// have a station of its own, that one's list is `stations`.
    pub fn new(own: &str, access: &OwnAccess, stations: &OwnAccess) -> io::Result<Self> {
        let user32 = User32::load()?;
        let _one_at_a_time = STATION.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: a plain call. The handle is the process's own and isn't to be closed.
        let before = unsafe { (user32.process_station)() };
        check((!before.is_null()).into())?;
        let station = match station_of_its_own(&user32, own, stations)? {
            Some(station) => station,
            None => station_of_the_logon(&user32, before)?,
        };
        let mut made = Desktop { user32, station, desktop: null_mut(), name: Vec::new() };

        made.name = name_of(&user32, station)?;
        made.name.extend(wide(OsStr::new(&format!(r"\{own}")))?);
        let (own, access) = (wide(OsStr::new(own))?, access.attributes());
        // Windows makes a desktop only in the station that the process is in. Its threads stay on the desktop they
        // are on, and one that has none yet gets that of the process's start.
        // No program is started meanwhile, as it would come to be in the other station.
        // SAFETY: both stations are open, the name ends in a zero, and the access list outlives the call.
        start_apart(|| unsafe {
            check((user32.set_process_station)(station))?;
            made.desktop =
                (user32.create_desktop)(own.as_ptr(), null(), null(), 0, GENERIC_ALL, &access, HEAP, null());
            let result = check((!made.desktop.is_null()).into());
            check((user32.set_process_station)(before))?;
            result
        })?;
        Ok(made)
    }

    /// Has both there for as long as the process is. It can do nothing with the handles, and isn't told of them.
    pub fn stays_with(&self, process: &OwnedHandle) -> io::Result<()> {
        [self.station, self.desktop].into_iter().try_for_each(|ours| {
            let mut there = null_mut();
            // SAFETY: both handles are open, and `there` is a place for the new one's number.
            check(unsafe {
                DuplicateHandle(GetCurrentProcess(), ours, process.as_raw_handle(), &mut there, 0, 0, 0)
            })
        })
    }

    /// Its name with its station's, as a program's start takes it. It must not outlive this.
    pub fn name(&self) -> *mut u16 {
        self.name.as_ptr().cast_mut()
    }
}

impl fmt::Debug for Desktop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(String::from_utf16_lossy(&self.name).trim_end_matches('\0'))
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        // SAFETY: both are ours, or null, and not used again. No thread of this process is on the desktop.
        unsafe {
            if !self.desktop.is_null() {
                (self.user32.close_desktop)(self.desktop);
            }
            (self.user32.close_station)(self.station);
        }
    }
}

/// A new station with a name that no other has, or nothing if this user may give it none.
fn station_of_its_own(user32: &User32, own: &str, access: &OwnAccess) -> io::Result<Option<HWINSTA>> {
    // A guest that restarts may find the station of its start before still there.
    static MADE: AtomicU32 = AtomicU32::new(0);
    let name = format!("{own}.{}.{}", std::process::id(), MADE.fetch_add(1, Ordering::Relaxed));
    let (name, access) = (wide(OsStr::new(&name))?, access.attributes());
    // SAFETY: the name ends in a zero, and the access list outlives the call.
    let station = unsafe { (user32.create_station)(name.as_ptr(), CWF_CREATE_ONLY, STATION_RIGHTS, &access) };
    if !station.is_null() {
        return Ok(Some(station));
    }
    match io::Error::last_os_error() {
        error if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => Ok(None),
        error => Err(error),
    }
}

/// The one that Windows names after the user's logon, with the access list of the station `like` if it's new.
fn station_of_the_logon(user32: &User32, like: HWINSTA) -> io::Result<HWINSTA> {
    let mut list = access_list_of(user32, like)?;
    let access = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: list.as_mut_ptr().cast(),
        bInheritHandle: 0,
    };
    // SAFETY: no name, and the access list outlives the call.
    let station = unsafe { (user32.create_station)(null(), 0, STATION_RIGHTS, &access) };
    check((!station.is_null()).into())?;
    Ok(station)
}

/// A security descriptor with a station's access list, aligned for one.
fn access_list_of(user32: &User32, station: HWINSTA) -> io::Result<Vec<u64>> {
    let mut size = 0;
    // SAFETY: only asks for the size. It fails, as it should, saying how much.
    unsafe { (user32.security)(station, &DACL_SECURITY_INFORMATION, null_mut(), 0, &mut size) };
    let mut list = vec![0u64; (size as usize).div_ceil(size_of::<u64>())];
    let into = list.as_mut_ptr().cast();
    // SAFETY: the buffer has the size that Windows asked for.
    check(unsafe { (user32.security)(station, &DACL_SECURITY_INFORMATION, into, size, &mut size) })?;
    Ok(list)
}

/// A station's name, without a zero at its end.
fn name_of(user32: &User32, station: HWINSTA) -> io::Result<Vec<u16>> {
    // Longer than any that Windows takes.
    let (mut name, mut size) = (vec![0u16; 1024], 0);
    let (into, length) = (name.as_mut_ptr().cast(), size_of_val(name.as_slice()) as u32);
    // SAFETY: the buffer is as long as said.
    check(unsafe { (user32.information)(station, UOI_NAME, into, length, &mut size) })?;
    name.truncate(name.iter().position(|&unit| unit == 0).unwrap_or(name.len()));
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This user's rights decide which of the two it is. Either way this process stays where it was.
    #[test]
    fn a_desktop_has_a_station_of_its_own_where_that_is_allowed() {
        let user32 = User32::load().unwrap();
        // SAFETY: a plain call. The handle isn't to be closed.
        let here = || name_of(&user32, unsafe { (user32.process_station)() }).unwrap();
        let (before, access) = (here(), OwnAccess::new().unwrap());
        let made = [1, 2].map(|_| Desktop::new("guesthouse.jail-test", &access, &access).unwrap());
        assert_eq!(here(), before);
        let stations = made.each_ref().map(|desktop| {
            let name = format!("{desktop:?}");
            let (station, own) = name.split_once('\\').unwrap();
            assert_eq!(own, "guesthouse.jail-test");
            assert_ne!(station, "WinSta0");
            station.to_owned()
        });
        let named = stations.each_ref().map(|station| station.starts_with("guesthouse.jail-test."));
        println!("a station of its own: {}", if named[0] { "yes" } else { "no" });
        match named {
            [true, true] => assert_ne!(stations[0], stations[1]),
            [false, false] => assert_eq!(stations[0], stations[1], "the logon has one"),
            _ => panic!("only one of them has a station of its own"),
        }
    }
}
