//! The registry for the start of a graphics driver, in a program that has no part of it otherwise
//! ([`super::Jail::for_gpu_copier`]). It's to be used before the program has anything of a guest's.
//!
//! The thread that starts the driver has a token for that long. Windows gives no other thread anything of it. After
//! that the token is closed, and the program looks at all that it has open and at each of its threads. A second handle
//! to the token, a thread with one, a key that could be written to or is any user's, or a key without a name is an
//! error, and then the program has to end.

use super::check;
use super::user32::User32;
use std::io;
use std::marker::PhantomData;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut, with_exposed_provenance_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Wdk::Foundation::NtQueryObject;
use windows_sys::Wdk::System::Threading::NtQueryInformationProcess;
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_PARAMETER, ERROR_NO_TOKEN, HANDLE, INVALID_HANDLE_VALUE, STATUS_INFO_LENGTH_MISMATCH,
    STATUS_SUCCESS, UNICODE_STRING,
};
use windows_sys::Win32::Security::TOKEN_QUERY;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, HKEY_USERS, KEY_CREATE_LINK,
    KEY_CREATE_SUB_KEY, KEY_READ, KEY_SET_VALUE, RegCloseKey, RegOpenKeyExW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenThread, OpenThreadToken, SetThreadToken, THREAD_QUERY_INFORMATION,
};
use windows_sys::w;

/// The program's variable with the number of its handle to the token.
pub(super) const VARIABLE: &str = "GUESTHOUSE_REGISTRY_TOKEN";

/// `ProcessHandleInformation`, which asks for the list of a process' handles.
const ALL_HANDLES: i32 = 51;
/// `ObjectNameInformation`, as in Windows' documentation for drivers.
const NAME: i32 = 1;
/// The most memory for the list of handles. Each takes 40 bytes of it.
const LONGEST_LIST: usize = 16 << 20;
/// The rights to change a key: its values and what is below it, and by Windows' numbers for everything, to delete it
/// and to say who may do what.
const WRITES: u32 = KEY_SET_VALUE | KEY_CREATE_SUB_KEY | KEY_CREATE_LINK | 0x1_0000 | 0x4_0000 | 0x8_0000;

/// What the names of the users' keys begin with, in the kernel's own form.
const USERS: &str = r"\REGISTRY\USER";

/// Calls `start` on this thread, which can read the registry until that returns. It works once in a program's life.
/// After an error the program has to end: it isn't known to be as closed as it was.
pub fn with_registry<T>(start: impl FnOnce() -> T) -> io::Result<T> {
    let token = take_token()?;
    if open_cards().is_ok() {
        return Err(io::Error::other("the registry is open to this program without the token"));
    }
    // Its first use takes the program to its desktop, with whatever token the thread has. The one for the registry isn't
    // let at that.
    User32::load()?;
    let number = token.as_raw_handle();
    let token = Worn::put_on(token)?;
    let kinds = {
        let key = open_cards().map_err(|e| io::Error::other(format!("the token opens no registry: {e}")))?;
        kinds_of(&handles()?, number, key.0)?
    };
    let started = start();
    drop(token);
    if open_cards().is_ok() {
        return Err(io::Error::other("the registry is still open"));
    }
    // Windows keeps the roots open for the whole program once anybody has asked for them.
    for root in [HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, HKEY_USERS] {
        // SAFETY: a predefined key may be closed at any time. The next use opens it again.
        unsafe { RegCloseKey(root) };
    }
    let left = left_of(&handles()?, &kinds);
    left.iter().for_each(|it| eprintln!("still open after the driver's start: {}", it.text()));
    if let Some(it) = left.iter().find(|it| !it.is_harmless()) {
        return Err(io::Error::other(format!("the driver's start left this open: {}", it.text())));
    }
    if let Some(thread) = thread_with_token()? {
        return Err(io::Error::other(format!("the driver's start left a token on thread {thread}")));
    }
    Ok(started)
}

/// One of this program's threads that has a token of its own.
fn thread_with_token() -> io::Result<Option<u32>> {
    // SAFETY: the list is a new handle that nothing else owns.
    let list = unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if list == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        OwnedHandle::from_raw_handle(list)
    };
    let own = std::process::id();
    let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
    // SAFETY: the list is open, and the entry says how long it is.
    let mut there = unsafe { Thread32First(list.as_raw_handle(), &mut entry) } != 0;
    let mut seen = 0;
    while there {
        if entry.th32OwnerProcessID == own {
            seen += 1;
            if has_token(entry.th32ThreadID)? {
                return Ok(Some(entry.th32ThreadID));
            }
        }
        // SAFETY: as above.
        there = unsafe { Thread32Next(list.as_raw_handle(), &mut entry) } != 0;
    }
    // This thread is one, so a list without any isn't to be believed.
    if seen == 0 { Err(io::Error::other("Windows doesn't list the threads")) } else { Ok(None) }
}

fn has_token(thread: u32) -> io::Result<bool> {
    // SAFETY: the handles are new ones that nothing else owns, and `token` is a place for one.
    unsafe {
        let thread = OpenThread(THREAD_QUERY_INFORMATION, 0, thread);
        if thread.is_null() {
            let error = io::Error::last_os_error();
            // It has ended since.
            let is_gone = error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32);
            return if is_gone { Ok(false) } else { Err(error) };
        }
        let thread = OwnedHandle::from_raw_handle(thread);
        let mut token = null_mut();
        if OpenThreadToken(thread.as_raw_handle(), TOKEN_QUERY, 1, &mut token) != 0 {
            drop(OwnedHandle::from_raw_handle(token));
            return Ok(true);
        }
        // Any other error is about a token that is there.
        Ok(io::Error::last_os_error().raw_os_error() != Some(ERROR_NO_TOKEN as i32))
    }
}

/// The token that came with the program, once.
fn take_token() -> io::Result<OwnedHandle> {
    static TAKEN: AtomicBool = AtomicBool::new(false);
    let number = std::env::var(VARIABLE).ok().and_then(|number| number.parse::<usize>().ok());
    let number = number.ok_or_else(|| io::Error::other("this program has no token for the registry"))?;
    if TAKEN.swap(true, Ordering::Relaxed) {
        return Err(io::Error::other("the token for the registry was used before"));
    }
    // SAFETY: whoever started this program put the handle there for it to own, and nobody took it before.
    Ok(unsafe { OwnedHandle::from_raw_handle(with_exposed_provenance_mut(number)) })
}

/// The token, on this thread. It comes off when this is dropped, a panic included, and is closed then.
struct Worn {
    _token: OwnedHandle,
    /// It's for the thread that put it on.
    _stays: PhantomData<*const ()>,
}

impl Worn {
    fn put_on(token: OwnedHandle) -> io::Result<Self> {
        // SAFETY: the token is open, and no thread's number means this one.
        check(unsafe { SetThreadToken(null(), token.as_raw_handle()) })?;
        Ok(Self { _token: token, _stays: PhantomData })
    }
}

impl Drop for Worn {
    fn drop(&mut self) {
        // SAFETY: no thread's number means this one, and no token takes off what it has.
        if unsafe { SetThreadToken(null(), null_mut()) } == 0 {
            eprintln!("the token for the registry can't be taken off");
            std::process::abort();
        }
    }
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the key was opened here, and nobody else closes it.
        unsafe { RegCloseKey(self.0) };
    }
}

/// The list of the PC's graphics cards, where each has its driver's settings.
fn open_cards() -> io::Result<Key> {
    let cards = w!("SYSTEM\\CurrentControlSet\\Control\\Class\\{4d36e968-e325-11ce-bfc1-08002be10318}");
    let mut key = null_mut();
    // SAFETY: the name ends in a zero, and `key` is a place for a handle.
    match unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, cards, 0, KEY_READ, &mut key) } {
        0 => Ok(Key(key)),
        error => Err(io::Error::from_raw_os_error(error as i32)),
    }
}

/// A handle of this program, as Windows lists it (`PROCESS_HANDLE_TABLE_ENTRY_INFO`).
#[derive(Clone, Copy)]
#[repr(C)]
struct Entry {
    handle: HANDLE,
    handles: usize,
    pointers: usize,
    access: u32,
    /// Windows' number for the kind of thing, the same as long as the PC runs.
    kind: u32,
    attributes: u32,
    reserved: u32,
}

/// What comes before them: how many there are, and a number that means nothing.
const BEFORE: usize = 2;

fn handles() -> io::Result<Vec<Entry>> {
    const WORDS: usize = size_of::<Entry>() / size_of::<usize>();
    let mut room = vec![0usize; 1 << 13];
    loop {
        let bytes = size_of_val(room.as_slice()) as u32;
        // SAFETY: the buffer is as long as said, and aligned for the list.
        let status = unsafe {
            let to = room.as_mut_ptr().cast();
            NtQueryInformationProcess(GetCurrentProcess(), ALL_HANDLES, to, bytes, null_mut())
        };
        match status {
            STATUS_SUCCESS => break,
            STATUS_INFO_LENGTH_MISMATCH if size_of_val(room.as_slice()) < LONGEST_LIST => {
                room = vec![0; 2 * room.len()];
            }
            _ => return Err(io::Error::other(format!("Windows doesn't list the handles: {status:#x}"))),
        }
    }
    let all = room[BEFORE..].as_chunks::<WORDS>().0;
    // SAFETY: each piece is as long as an entry and aligned for it, and any bits make one.
    Ok(all.iter().take(room[0]).map(|entry| unsafe { entry.as_ptr().cast::<Entry>().read() }).collect())
}

/// Windows' numbers for a token and for a key.
struct Kinds {
    token: u32,
    key: u32,
}

/// Asked of the list and not of each handle, as another thread may close one meanwhile.
fn kinds_of(all: &[Entry], token: HANDLE, key: HANDLE) -> io::Result<Kinds> {
    let kind = |handle: HANDLE| all.iter().find(|entry| entry.handle == handle).map(|entry| entry.kind);
    let kinds = kind(token).zip(kind(key));
    let (token, key) = kinds.ok_or_else(|| io::Error::other("the token isn't among the handles"))?;
    Ok(Kinds { token, key })
}

/// A token or a key that is still open.
#[derive(Debug, PartialEq, Eq)]
enum Left {
    Token {
        access: u32,
    },
    /// Without a name if Windows doesn't give it.
    Key {
        access: u32,
        name: Option<String>,
    },
}

impl Left {
    /// What was read of the PC's part may stay open to be read. No key below it opens any more.
    fn is_harmless(&self) -> bool {
        let is_users = |name: &str| name.to_ascii_uppercase().starts_with(USERS);
        matches!(self, Self::Key { access, name: Some(name) } if access & WRITES == 0 && !is_users(name))
    }

    fn text(&self) -> String {
        match self {
            Self::Token { access } => format!("a token, {access:#x}"),
            Self::Key { access, name } => {
                format!("the key {}, {access:#x}", name.as_deref().unwrap_or("without a name"))
            }
        }
    }
}

fn left_of(all: &[Entry], kinds: &Kinds) -> Vec<Left> {
    let left = all.iter().filter_map(|&Entry { handle, access, kind, .. }| match kind {
        kind if kind == kinds.token => Some(Left::Token { access }),
        kind if kind == kinds.key => Some(Left::Key { access, name: name_of(handle) }),
        _ => None,
    });
    left.collect()
}

fn name_of(key: HANDLE) -> Option<String> {
    // As long as any name can be, with what is before it.
    let mut answer = vec![0usize; (1 << 13) + 8];
    let bytes = size_of_val(answer.as_slice()) as u32;
    // SAFETY: the buffer is as long as said, and aligned for the answer.
    let status = unsafe { NtQueryObject(key, NAME, answer.as_mut_ptr().cast(), bytes, null_mut()) };
    if status != STATUS_SUCCESS {
        return None;
    }
    // SAFETY: Windows has put such a string at the start, whose text is behind it in the buffer.
    unsafe {
        let name = &*answer.as_ptr().cast::<UNICODE_STRING>();
        if name.Buffer.is_null() {
            return None;
        }
        let name = std::slice::from_raw_parts(name.Buffer, usize::from(name.Length) / 2);
        Some(String::from_utf16_lossy(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::without_provenance_mut;

    #[test]
    fn a_token_or_a_key_to_write_to_may_not_stay_open() {
        let named = |access, name: &str| Left::Key { access, name: Some(name.into()) };
        let key = |access| named(access, r"\REGISTRY\MACHINE");
        assert!(key(KEY_READ).is_harmless());
        assert!(!named(KEY_READ, r"\Registry\User\S-1-5-21-1").is_harmless());
        assert!(!named(KEY_READ, r"\REGISTRY\USER").is_harmless());
        assert!(!Left::Key { access: KEY_READ, name: None }.is_harmless());
        for access in [KEY_SET_VALUE, KEY_CREATE_SUB_KEY, 0x1_0000, 0xF_003F] {
            assert!(!key(KEY_READ | access).is_harmless(), "{access:#x}");
        }
        assert!(!Left::Token { access: 0 }.is_harmless());
    }

    #[test]
    fn what_is_open_is_found_by_its_kind() {
        let entry = |number, access, kind| {
            let handle = without_provenance_mut(number);
            Entry { handle, handles: 1, pointers: 1, access, kind, attributes: 0, reserved: 0 }
        };
        let all = [entry(4, 1, 5), entry(8, 2, 7), entry(12, 3, 9), entry(16, 4, 5)];
        let kinds = kinds_of(&all, all[0].handle, all[1].handle).unwrap();
        let left = left_of(&all[2..], &kinds);
        assert_eq!(left, [Left::Token { access: 4 }]);
        assert!(kinds_of(&all[1..], all[0].handle, all[1].handle).is_err());
    }

    /// This program is in no jail, and has a key and all the rest open.
    #[test]
    fn windows_lists_the_handles() {
        let key = open_cards().unwrap();
        let all = handles().unwrap();
        let ours = all.iter().find(|entry| entry.handle == key.0).unwrap();
        assert_eq!(ours.access, KEY_READ);
        assert!(name_of(key.0).unwrap().to_lowercase().ends_with("{4d36e968-e325-11ce-bfc1-08002be10318}"));
        assert_eq!(thread_with_token().unwrap(), None);
        assert!(with_registry(|| ()).unwrap_err().to_string().contains("has no token"));
    }
}
