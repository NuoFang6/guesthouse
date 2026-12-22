//! The helper's Windows side: one helper a session for each account, the look for the service's pipe,
//! and the commands, each on a thread of its own, as they come.
//!
//! This program is a console one, as the agent's and the service's parts are, so Windows gives the
//! helper a console of its own when the Run key or the service starts it. The helper has no use for
//! one, and lets it go first thing: the console's window goes with it, as nothing else is in it. The
//! scripts it runs each get a console of their own with no window, as they did.

mod children;
pub(crate) mod pipe;

use super::{
    Command, LineCutter, MOST_COMMAND_LINE, MOST_OUTPUT, NOT_UNDERSTOOD, PIPE_VALUE, QUITTING,
    RENDEZVOUS_KEY, SYSTEM_SID, decode_word, done, hello, parse_command, pipe_path, retry_wait, started,
    stopped,
};
use children::Children;
use pipe::SessionPipe;
use std::sync::Arc;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, HANDLE, LocalFree, SetLastError,
};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{GetTokenInformation, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, OpenProcessToken};

#[link(name = "kernel32")]
unsafe extern "system" {
    // Win32_System_Console's, which this crate's windows-sys doesn't have on.
    fn FreeConsole() -> i32;
}

/// Serves the service until it is told to quit; 0 too on a PC, and when this account's helper runs in
/// this session already. `args` are those after `session`, of which there are none.
pub fn run(args: &[String]) -> i32 {
    // SAFETY: lets go of the console this process was given, if any; nothing here has used it.
    unsafe { FreeConsole() };
    if !args.is_empty() {
        return 64;
    }
    if crate::controller::here() == Some(false) {
        return 0;
    }
    let Some(sid) = own_sid() else { return 1 };
    // One a session for this account; another, as from Run and the service both, ends here.
    let _one = match one_a_session(&sid) {
        Ok(Some(mutex)) => mutex,
        Ok(None) => return 0,
        Err(()) => return 1,
    };
    let children = Arc::new(Children::new());
    let mut first = true;
    let mut tries = 0;
    loop {
        let Some(pipe) = pipe_name().and_then(|name| SessionPipe::open(&pipe_path(&name)?, SYSTEM_SID))
        else {
            tries += 1;
            std::thread::sleep(retry_wait(tries));
            continue;
        };
        tries = 0;
        let pipe = Arc::new(pipe);
        serve(&pipe, first, &children);
        pipe.close();
        // The service went, as when it is updated; whatever runs goes on, and the next service is
        // told this isn't a sign-in.
        first = false;
    }
}

/// The mutex `Local\GuesthouseSession-SID`, owned, when this made it; nothing when another helper of
/// this account's has it in this session.
pub(crate) fn one_a_session(sid: &str) -> Result<Option<HANDLE>, ()> {
    let name: Vec<u16> = format!(r"Local\GuesthouseSession-{sid}").encode_utf16().chain([0]).collect();
    // SAFETY: clears the calling thread's last error, which says below whether the mutex was there.
    unsafe { SetLastError(0) };
    // SAFETY: the name ends with a nul; default security.
    let mutex = unsafe { CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
    // SAFETY: reads the calling thread's last error.
    let error = unsafe { GetLastError() };
    if mutex.is_null() {
        return Err(());
    }
    if error == ERROR_ALREADY_EXISTS {
        // SAFETY: the handle was opened above and is closed once.
        unsafe { CloseHandle(mutex) };
        return Ok(None);
    }
    Ok(Some(mutex))
}

#[test]
fn the_osmose_mutex_excludes_a_second_launch_until_exit() {
    let name = format!("Osmose-Test-{}", std::process::id());
    let first = one_a_session(&name).unwrap().unwrap();
    assert!(one_a_session(&name).unwrap().is_none());
    // SAFETY: this test owns the only open handle.
    unsafe { CloseHandle(first) };
    let next = one_a_session(&name).unwrap().unwrap();
    // SAFETY: this test owns the new handle.
    unsafe { CloseHandle(next) };
}

/// Where the service said its pipe is, or nothing while it hasn't.
fn pipe_name() -> Option<String> {
    let key: Vec<u16> = RENDEZVOUS_KEY.encode_utf16().chain([0]).collect();
    let value: Vec<u16> = PIPE_VALUE.encode_utf16().chain([0]).collect();
    let mut size = 0u32;
    // SAFETY: the names end with a nul; this call only asks the size.
    let asked = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if asked != ERROR_SUCCESS {
        return None;
    }
    let mut buffer = vec![0u16; size as usize / 2 + 1];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: the buffer holds as many bytes as size says.
    let read = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if read != ERROR_SUCCESS {
        return None;
    }
    let end = buffer.iter().position(|unit| *unit == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..end]))
}

/// The account this runs as, as `S-1-5-...`.
fn own_sid() -> Option<String> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: the process's own pseudo-handle; token is written by the call.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let mut needed = 0u32;
    // SAFETY: asks the size only.
    unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
    // In u64s, for TOKEN_USER's alignment.
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8).max(1)];
    // SAFETY: the buffer holds `needed` bytes at least.
    let got = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            &mut needed,
        )
    };
    let sid = (got != 0).then(|| {
        // SAFETY: Windows wrote a TOKEN_USER at the buffer's start, whose SID is inside the buffer.
        let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
        sid_text(user.User.Sid)
    });
    // SAFETY: the token was opened above and is closed once.
    unsafe { CloseHandle(token) };
    sid.flatten()
}

/// A SID as text.
pub(super) fn sid_text(sid: PSID) -> Option<String> {
    let mut text: *mut u16 = std::ptr::null_mut();
    // SAFETY: the SID is a valid one; text is written by the call, and freed below.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 || text.is_null() {
        return None;
    }
    let mut length = 0;
    // SAFETY: Windows wrote a string that ends with a nul.
    while unsafe { *text.add(length) } != 0 {
        length += 1;
    }
    // SAFETY: as above, `length` units long.
    let sid = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) });
    // SAFETY: Windows allocated it with LocalAlloc.
    unsafe { LocalFree(text.cast()) };
    Some(sid)
}

/// Says hello, then has each command answered on a thread of its own, until the service goes.
fn serve(pipe: &Arc<SessionPipe>, first: bool, children: &Arc<Children>) {
    if !pipe.send(&hello(first)) {
        return;
    }
    let mut lines = LineCutter::new(MOST_COMMAND_LINE);
    let mut buffer = vec![0u8; 4096];
    let answer = |line: Vec<u8>| {
        let line = String::from_utf8_lossy(&line).into_owned();
        let pipe = Arc::clone(pipe);
        let children = Arc::clone(children);
        std::thread::spawn(move || answer(&pipe, &children, &line));
    };
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => lines.push(&buffer[..count]).into_iter().for_each(answer),
            Err(_) => return,
        }
    }
    // The service's end went, and what it sent last is a line even without its end.
    if let Some(line) = lines.finish() {
        answer(line);
    }
}

/// Does what a command says and answers it, as `done ID CODE OUTPUT`. What fails says why as its
/// output, and with the code -1 but for a stop's, which is 0.
fn answer(pipe: &SessionPipe, children: &Children, line: &str) {
    let Some((id, command)) = parse_command(line) else { return };
    let (code, output) = match command {
        Command::Run { wait, arguments, input } => {
            let ran = decode_word(arguments)
                .and_then(|arguments| Ok((arguments, decode_word(input)?)))
                .and_then(|(arguments, input)| children.run(&arguments, &input, wait, MOST_OUTPUT));
            ran.unwrap_or_else(|why| (-1, why))
        }
        Command::Start { name, arguments, input } => {
            let begun = decode_word(arguments)
                .and_then(|arguments| Ok((arguments, decode_word(input)?)))
                .and_then(|(arguments, input)| children.start(name, &arguments, &input));
            match begun {
                Ok(process) => (process as i32, started(process as i32).to_owned()),
                Err(why) => (-1, why),
            }
        }
        Command::Stop { name, grace } => match children.stop(name, grace) {
            Ok(ran) => (0, stopped(ran).to_owned()),
            Err(why) => (0, why),
        },
        Command::Quit => {
            pipe.send(&done(id, 0, QUITTING));
            children.close();
            std::process::exit(0);
        }
        Command::Other => (-1, NOT_UNDERSTOOD.to_owned()),
    };
    pipe.send(&done(id, code, &output));
}
