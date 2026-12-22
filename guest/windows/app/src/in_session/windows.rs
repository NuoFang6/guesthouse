//! What a request for a session needs of Windows: the service's control pipe, the keys' folder, and who
//! listens where.

use super::Guest;
use crate::broker::windows::rendezvous;
use crate::broker::{MOST_ANSWER, SYSTEM_SID};
use crate::helper::pipe_path;
use crate::helper::windows::pipe::SessionPipe;
use crate::viewer::windows::nonce;
use std::io::{Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, LocalFree, NO_ERROR, WAIT_TIMEOUT,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
};
use windows_sys::Win32::Networking::WinSock::AF_INET;
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

/// The keys' folder is SYSTEM's and administrators' alone, and so is what is in it. guest-rights.ps1
/// keeps it so.
const KEYS_SECURITY: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";
/// The most of an input that is read: a script sent for a session.
const MOST_INPUT: u64 = 8 << 20;

/// Answers on the output, and with 64 for words this doesn't know.
pub fn run(args: &[String]) -> i32 {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut input = Vec::new();
    if matches!(words.first(), Some(&("script" | "command"))) {
        let _ = std::io::stdin().take(MOST_INPUT).read_to_end(&mut input);
    }
    let mut guest = ThisGuest { since: Instant::now() };
    let Some(answer) = super::answer(&words, &String::from_utf8_lossy(&input), &mut guest) else {
        return 64;
    };
    let mut output = std::io::stdout();
    i32::from(output.write_all(answer.as_bytes()).and_then(|()| output.flush()).is_err())
}

struct ThisGuest {
    since: Instant,
}

fn folder(variable: &str, usual: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(variable).unwrap_or_else(|| usual.into())).join("Guesthouse")
}

fn keys() -> PathBuf {
    folder("ProgramData", r"C:\ProgramData").join("keys")
}

fn key_file(name: &str) -> PathBuf {
    keys().join(format!("{name}.key"))
}

/// One line to the service and its whole answer. The pipe's name is where only SYSTEM and
/// administrators may write it, and the pipe has to be SYSTEM's, as the service's is.
fn asked(line: &str, wait: Duration) -> Option<String> {
    let path = pipe_path(&rendezvous::control_pipe()?)?;
    let pipe = SessionPipe::open_within(&path, SYSTEM_SID, wait)?;
    if !pipe.send(line) {
        return None;
    }
    let mut answer = Vec::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => answer.extend_from_slice(&buffer[..count]),
            Err(_) => return None,
        }
        // The service's answer is a helper's, with an account and a few numbers more.
        if answer.len() > 2 * MOST_ANSWER {
            return None;
        }
    }
    let answer = String::from_utf8_lossy(&answer).trim_end_matches('\n').to_owned();
    (!answer.is_empty()).then_some(answer)
}

impl Guest for ThisGuest {
    /// On a thread of its own, which is left behind when the wait is up and ends with this program.
    fn ask(&mut self, line: &str, wait: Duration) -> Option<String> {
        let (send, receive) = mpsc::channel();
        let line = line.to_owned();
        std::thread::spawn(move || {
            let _ = send.send(asked(&line, wait));
        });
        receive.recv_timeout(wait).ok().flatten()
    }

    fn new_key(&mut self) -> Option<String> {
        nonce()
    }

    fn keep_key(&mut self, name: &str, key: &str) -> Result<(), String> {
        make_keys_folder()?;
        std::fs::write(key_file(name), key).map_err(|error| error.to_string())
    }

    fn forget_key(&mut self, name: &str) {
        let _ = std::fs::remove_file(key_file(name));
    }

    fn script(&self, name: &str) -> String {
        folder("ProgramFiles", r"C:\Program Files").join(format!("{name}.ps1")).display().to_string()
    }

    fn listens(&mut self, process: u32, port: u16) -> bool {
        listeners().contains(&(process, port))
    }

    fn runs(&mut self, process: u32) -> bool {
        // SAFETY: plain values; the handle is closed below.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, process) };
        if handle.is_null() {
            return false;
        }
        // SAFETY: the handle was opened above, for this, and is closed once.
        unsafe {
            let waited = WaitForSingleObject(handle, 0);
            CloseHandle(handle);
            waited == WAIT_TIMEOUT
        }
    }

    fn spent(&self) -> Duration {
        self.since.elapsed()
    }

    fn pause(&mut self, time: Duration) {
        std::thread::sleep(time);
    }
}

/// Makes the keys' folder with its rules on it from the start. One that is there is left as it is.
fn make_keys_folder() -> Result<(), String> {
    let last = || std::io::Error::last_os_error().to_string();
    let wide = |text: &std::ffi::OsStr| text.encode_wide().chain([0]).collect::<Vec<u16>>();
    let folder = keys();
    if let Some(parent) = folder.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let rules = wide(KEYS_SECURITY.as_ref());
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: the text ends with a nul; the descriptor is written by the call and freed below.
    let made = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            rules.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    if made == 0 {
        return Err(last());
    }
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let path = wide(folder.as_os_str());
    // SAFETY: the path ends with a nul, and the rules live until after the call.
    let made = unsafe { CreateDirectoryW(path.as_ptr(), &security) };
    // SAFETY: reads the calling thread's last error, before anything else can set it.
    let there = made != 0 || unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let result = if there { Ok(()) } else { Err(last()) };
    // SAFETY: Windows allocated it with LocalAlloc.
    unsafe { LocalFree(descriptor) };
    result
}

/// The process and port of everything that listens for IPv4, which is what the helpers listen for.
fn listeners() -> Vec<(u32, u16)> {
    // In u32s, which the table is made of.
    let mut table: Vec<u32> = vec![0; 1024];
    for _ in 0..4 {
        let mut size = (table.len() * 4) as u32;
        // SAFETY: the table holds `size` bytes, which the call keeps to.
        let error = unsafe {
            GetExtendedTcpTable(
                table.as_mut_ptr().cast(),
                &mut size,
                0,
                u32::from(AF_INET),
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if error == NO_ERROR {
            // A count, and then as many rows, each of u32s alone.
            const ROW: usize = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
            const LOCAL_PORT: usize = std::mem::offset_of!(MIB_TCPROW_OWNER_PID, dwLocalPort) / 4;
            const OWNER: usize = std::mem::offset_of!(MIB_TCPROW_OWNER_PID, dwOwningPid) / 4;
            let rows = table[1..].as_chunks::<ROW>().0.iter().take(table[0] as usize);
            // A port is its two bytes as they go on the wire, in the lower half.
            return rows.map(|row| (row[OWNER], u16::from_be(row[LOCAL_PORT] as u16))).collect();
        }
        table.resize((size as usize).div_ceil(4) + 256, 0);
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn a_listener_is_known_by_its_process_and_port() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut guest = ThisGuest { since: Instant::now() };
        assert!(guest.listens(std::process::id(), port));
        assert!(!guest.listens(std::process::id() + 1, port));
        drop(listener);
        assert!(!guest.listens(std::process::id(), port));
    }

    #[test]
    fn a_process_runs_until_it_ends() {
        let mut guest = ThisGuest { since: Instant::now() };
        assert!(guest.runs(std::process::id()));
        let mut child = std::process::Command::new("cmd.exe").args(["/c", "exit"]).spawn().unwrap();
        child.wait().unwrap();
        // The child is held open here, so its number is still its own.
        assert!(!guest.runs(child.id()));
    }
}
