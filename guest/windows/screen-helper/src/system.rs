//! The helper as the system, so it reaches every desktop of the session: the sign-in screen and a
//! UAC prompt are Windows' secure desktop, which a program of the user's, even elevated, can't
//! type into or see (seen 2026-12-03: the viewer stopped taking clicks at both). Started at boot as
//! the system by a scheduled task with `--follow-session`, it listens for the viewer in session 0
//! and passes each viewer's packets to a copy of itself started as the system in the console
//! session ([`relay`]), a new one whenever that session changes (a sign-in that joins another
//! session, a switch of user), so the viewer's connection outlives it. Each thread that types or draws follows the input desktop first ([`follow_input_desktop`]).

use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::{
    DuplicateTokenEx, SECURITY_ATTRIBUTES, SecurityImpersonation, SetTokenInformation, TOKEN_ALL_ACCESS,
    TokenPrimary, TokenSessionId,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_ACCESS_FLAGS, GetUserObjectInformationW, HDESK, OpenInputDesktop, SetThreadDesktop,
    UOI_NAME,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessAsUserW, GetCurrentProcess, OpenProcessToken, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOW, TerminateProcess, WaitForSingleObject,
};

#[cfg(not(test))]
use self::{console_session as session_now, start_in as start};
#[cfg(test)]
use tests::{session_now, start};

#[cfg(test)]
mod tests;

/// What follows the session: the helper's own path with this, as the scheduled task starts it.
pub const FOLLOW_SESSION: &str = "--follow-session";
/// What serves one viewer from its standard input, in the console session.
pub const SERVE: &str = "--serve";
/// How often the console session, and whether the helper in it still runs, is looked at.
const LOOK: Duration = Duration::from_millis(300);
/// No console session (between a sign-out and the sign-in screen).
const NO_SESSION: u32 = 0xFFFF_FFFF;
/// Everything a thread may do with a desktop: read and write it, inject into it, switch to it.
const DESKTOP_ALL: DESKTOP_ACCESS_FLAGS = 0x01FF;

thread_local! {
    /// The desktop this thread was last put on, closed when it moves on.
    static ON: std::cell::Cell<HDESK> = const { std::cell::Cell::new(std::ptr::null_mut()) };
}

/// Puts this thread on the desktop that takes input now: the user's, the sign-in screen's or a UAC
/// prompt's. Only the system may open the secure one; for anyone else this leaves the thread where
/// it was. The thread must have no windows or hooks of its own.
pub fn follow_input_desktop() {
    // SAFETY: a desktop handle opened, set as this thread's, and the one before it closed; on any
    // failure the new handle is closed and the thread stays where it was.
    unsafe {
        let desktop = OpenInputDesktop(0, 0, DESKTOP_ALL);
        if desktop.is_null() {
            return;
        }
        if SetThreadDesktop(desktop) == 0 {
            CloseDesktop(desktop);
            return;
        }
        let before = ON.with(|on| on.replace(desktop));
        if !before.is_null() {
            CloseDesktop(before);
        }
    }
}

/// The name of the desktop this thread is on ("Default", "Winlogon"), as last followed.
pub fn desktop_name() -> Option<String> {
    let desktop = ON.with(std::cell::Cell::get);
    if desktop.is_null() {
        return None;
    }
    let mut name = [0u16; 64];
    let mut needed = 0u32;
    // SAFETY: fills the buffer given with the desktop's name, a handle this thread holds.
    let read = unsafe {
        GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            (name.len() * 2) as u32,
            &mut needed,
        )
    };
    (read != 0).then(|| {
        let end = name.iter().position(|&unit| unit == 0).unwrap_or(name.len());
        String::from_utf16_lossy(&name[..end])
    })
}

/// A helper serving one viewer in one session: its process, and its standard input.
struct Serving {
    session: u32,
    process: HANDLE,
    input: std::fs::File,
}

impl Serving {
    fn ended(&self) -> bool {
        // SAFETY: looks at a process handle this owns, without waiting.
        unsafe { WaitForSingleObject(self.process, 0) == WAIT_OBJECT_0 }
    }

    /// Closes its input, at which it lets go of held keys and ends; ended if it doesn't.
    fn finish(self) {
        let Self { process, input, .. } = self;
        drop(input);
        // SAFETY: waits for, then ends if need be, the helper this started, and closes its handle.
        unsafe {
            if WaitForSingleObject(process, 2000) != WAIT_OBJECT_0 {
                TerminateProcess(process, 0);
            }
            CloseHandle(process);
        }
    }
}

// SAFETY: a process handle and a pipe, which any thread may use.
unsafe impl Send for Serving {}

/// Makes sure a helper runs in the console session as it is now: the one in another session, or
/// one that has ended, goes, and a new one starts.
fn keep(serving: &mut Option<Serving>, log: &(dyn Fn(&str) + Sync)) {
    let session = session_now();
    if serving.as_ref().is_some_and(|helper| helper.session != session || helper.ended())
        && let Some(old) = serving.take()
    {
        log(&format!("the helper in session {} goes (the console session is {session})", old.session));
        old.finish();
    }
    if serving.is_none() && session != NO_SESSION {
        match start(session) {
            Ok((process, input)) => {
                log(&format!("a helper started in session {session}"));
                *serving = Some(Serving { session, process, input });
            }
            Err(error) => log(&format!("a helper couldn't start in session {session}: {error}")),
        }
    }
}

/// Passes one viewer's packets to a helper in the console session, as the system, starting a new
/// one whenever that session changes (a sign-in that joins another session, a switch of user) or
/// the helper has ended, until the viewer's stream ends. Whole packets only, so a new helper
/// starts at a packet's start.
pub fn relay(mut viewer: impl std::io::Read, log: &(dyn Fn(&str) + Sync)) {
    use guesthouse_frames_core::wire::Reassembly;
    use std::io::Write;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    log("a viewer came");
    let mut first = None;
    // Before anything is read: the viewer's first packets may have come before this one was served.
    keep(&mut first, log);
    let serving = Mutex::new(first);
    let over = AtomicBool::new(false);
    std::thread::scope(|scope| {
        // The session is watched apart from the viewer's stream, which may say nothing for long.
        scope.spawn(|| {
            while !over.load(Ordering::Relaxed) {
                keep(&mut serving.lock().unwrap_or_else(std::sync::PoisonError::into_inner), log);
                std::thread::sleep(LOOK);
            }
        });
        let mut incoming = Reassembly::default();
        let mut bytes = vec![0u8; 64 * 1024];
        'viewer: loop {
            let read = match viewer.read(&mut bytes) {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            incoming.feed(&bytes[..read]);
            loop {
                match incoming.take() {
                    Ok(Some(packet)) => {
                        // A helper that has gone is replaced by the watcher; its packet is lost.
                        let mut serving = serving.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Some(helper) = serving.as_mut() {
                            let _ = helper.input.write_all(&packet.encode());
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        log(&format!("the viewer's stream: {error}"));
                        break 'viewer;
                    }
                }
            }
        }
        over.store(true, Ordering::Relaxed);
    });
    if let Some(helper) = serving.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner) {
        helper.finish();
    }
    log("the viewer went");
}

#[cfg_attr(test, allow(dead_code))] // the tests have a stand-in
fn console_session() -> u32 {
    // SAFETY: a plain query.
    unsafe { WTSGetActiveConsoleSessionId() }
}

/// Starts this program with [`SERVE`] as the system in `session` on its interactive desktop, and
/// gives its process and the writing end of its standard input.
#[cfg_attr(test, allow(dead_code))] // the tests have a stand-in, as only the system may do this
fn start_in(session: u32) -> Result<(HANDLE, std::fs::File), String> {
    use std::os::windows::io::FromRawHandle;

    let program = std::env::current_exe().map_err(|error| error.to_string())?;
    let mut line: Vec<u16> = format!("\"{}\" {SERVE}", program.display()).encode_utf16().chain([0]).collect();
    let mut desktop: Vec<u16> = "winsta0\\default".encode_utf16().chain([0]).collect();
    // SAFETY: a pipe whose reading end alone the child inherits; this process's token duplicated
    // as a primary token and moved to `session` (the system may); a process started with both;
    // and every handle closed but the process's and the pipe's writing end, which are returned.
    unsafe {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };
        let (mut read, mut write): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
        if CreatePipe(&mut read, &mut write, &attributes, 0) == 0 {
            return Err(format!("a pipe: {}", std::io::Error::last_os_error()));
        }
        let input = std::fs::File::from_raw_handle(write.cast());
        SetHandleInformation(write, HANDLE_FLAG_INHERIT, 0);
        let mut own: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own) == 0 {
            CloseHandle(read);
            return Err(format!("this process's token: {}", std::io::Error::last_os_error()));
        }
        let mut token: HANDLE = std::ptr::null_mut();
        let duplicated = DuplicateTokenEx(
            own,
            TOKEN_ALL_ACCESS,
            std::ptr::null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut token,
        );
        CloseHandle(own);
        if duplicated == 0 {
            CloseHandle(read);
            return Err(format!("a copy of the token: {}", std::io::Error::last_os_error()));
        }
        let moved =
            SetTokenInformation(token, TokenSessionId, (&raw const session).cast(), size_of::<u32>() as u32);
        if moved == 0 {
            let error = std::io::Error::last_os_error();
            CloseHandle(token);
            CloseHandle(read);
            return Err(format!("the token's session: {error}"));
        }
        let mut startup: STARTUPINFOW = std::mem::zeroed();
        startup.cb = size_of::<STARTUPINFOW>() as u32;
        startup.lpDesktop = desktop.as_mut_ptr();
        startup.dwFlags = STARTF_USESTDHANDLES;
        startup.hStdInput = read;
        let mut information: PROCESS_INFORMATION = std::mem::zeroed();
        let started = CreateProcessAsUserW(
            token,
            std::ptr::null(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            CREATE_NO_WINDOW,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut information,
        );
        let error = std::io::Error::last_os_error();
        CloseHandle(token);
        CloseHandle(read);
        if started == 0 {
            return Err(format!("starting it: {error}"));
        }
        CloseHandle(information.hThread);
        Ok((information.hProcess, input))
    }
}
