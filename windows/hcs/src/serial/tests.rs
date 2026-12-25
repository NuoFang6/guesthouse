//! A pipe served by this test process itself stands in for a machine's worker: the port is taken
//! from the process or account it's told to expect, and from no other, and whoever serves it gets
//! only an identification token of the one who opened it.

use super::*;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Security::{
    RevertToSelf, SECURITY_IMPERSONATION_LEVEL, SecurityIdentification, TokenImpersonationLevel,
};
use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, ImpersonateNamedPipeClient, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// A pipe name no other test, or run, has.
pub(crate) fn pipe_name() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(r"\\.\pipe\guesthouse-serial-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst))
}

/// One instance of pipe `name`, served by this process, waiting for its client on a thread of its
/// own; `then` runs on that thread once the client has connected.
pub(crate) fn serve<T: Send + 'static>(
    name: &str,
    then: impl FnOnce(&OwnedHandle) -> T + Send + 'static,
) -> thread::JoinHandle<T> {
    let text: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: the name ends in a zero; the pipe gets the default security.
    let handle = unsafe {
        CreateNamedPipeW(
            text.as_ptr(),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            4096,
            4096,
            0,
            std::ptr::null(),
        )
    };
    assert_ne!(handle, INVALID_HANDLE_VALUE, "{}", io::Error::last_os_error());
    // SAFETY: a handle Windows just gave us, owned by nothing else.
    let pipe = unsafe { OwnedHandle::from_raw_handle(handle) };
    thread::spawn(move || {
        // SAFETY: the instance is ours, waited on with no overlapped I/O. A client that came first
        // reads as an error that is a connection all the same.
        unsafe { ConnectNamedPipe(pipe.as_raw_handle(), null_mut()) };
        then(&pipe)
    })
}

/// The account this test runs as.
fn own_account() -> String {
    let mut token: HANDLE = null_mut();
    // SAFETY: the pseudo-handle needs no closing; the token is closed below.
    assert_ne!(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }, 0);
    let account = token_user(token).expect("the test's own account");
    // SAFETY: ours, and not used again.
    unsafe { CloseHandle(token) };
    account
}

#[test]
fn the_port_is_taken_from_the_process_expected() {
    let name = pipe_name();
    let server = serve(&name, |_| ());
    let port = SerialPort::open(&name, &[Server::Process(std::process::id())]);
    assert!(port.is_ok(), "{}", port.err().unwrap());
    server.join().unwrap();
}

#[test]
fn a_pipe_served_by_another_process_than_the_one_expected_is_let_go() {
    let name = pipe_name();
    let server = serve(&name, |_| ());
    let other = std::process::id().wrapping_add(4);
    match SerialPort::open(&name, &[Server::Process(other)]) {
        Err(OpenError::OtherServer { process, expected, .. }) => {
            assert_eq!(process, std::process::id());
            assert_eq!(expected, [Server::Process(other)]);
        }
        Err(error) => panic!("refused for another reason: {error}"),
        Ok(_) => panic!("the port was taken from a process that wasn't the one expected"),
    }
    server.join().unwrap();
}

#[test]
fn the_port_is_taken_from_a_process_running_as_the_account_expected() {
    let name = pipe_name();
    let server = serve(&name, |_| ());
    let port = SerialPort::open(&name, &[Server::Account(own_account())]);
    assert!(port.is_ok(), "{}", port.err().unwrap());
    server.join().unwrap();
}

#[test]
fn a_pipe_served_by_another_account_than_the_one_expected_is_let_go() {
    let name = pipe_name();
    let server = serve(&name, |_| ());
    let worker = a_workers_account();
    match SerialPort::open(&name, &[Server::Account(worker.clone())]) {
        Err(OpenError::OtherServer { process, account, .. }) => {
            assert_eq!(process, std::process::id());
            assert_eq!(account, Some(Ok(own_account())));
        }
        Err(error) => panic!("refused for another reason: {error}"),
        Ok(_) => panic!("the port was taken from a process not running as {worker}"),
    }
    server.join().unwrap();
}

/// A machine's worker's account, which this test doesn't run as.
fn a_workers_account() -> String {
    crate::worker::account(crate::hvsock::parse_guid("4d9e6102-3034-5803-82de-c685d6232367").unwrap())
}

/// A service said to run in process `process`.
fn service_in(process: u32) -> Server {
    Server::Service { name: "vmcompute".to_owned(), process }
}

#[test]
fn the_port_is_taken_from_the_service_when_the_account_is_anothers() {
    let name = pipe_name();
    let server = serve(&name, |_| ());
    let port =
        SerialPort::open(&name, &[service_in(std::process::id()), Server::Account(a_workers_account())]);
    assert!(port.is_ok(), "{}", port.err().unwrap());
    server.join().unwrap();
}

#[test]
fn the_port_is_taken_from_the_account_when_the_service_is_another_process() {
    let name = pipe_name();
    let server = serve(&name, |_| ());
    let other = std::process::id().wrapping_add(4);
    let port = SerialPort::open(&name, &[service_in(other), Server::Account(own_account())]);
    assert!(port.is_ok(), "{}", port.err().unwrap());
    server.join().unwrap();
}

#[test]
fn a_pipe_served_by_neither_the_service_nor_the_account_is_let_go() {
    let name = pipe_name();
    let server = serve(&name, |_| ());
    let other = std::process::id().wrapping_add(4);
    let asked = [service_in(other), Server::Account(a_workers_account())];
    let error =
        SerialPort::open(&name, &asked).err().expect("the port was taken from a process that was neither");
    let ends = format!(
        ", not the vmcompute service, process {other} or a process running as {}, so it was let go",
        a_workers_account()
    );
    assert!(error.to_string().ends_with(&ends), "{error}");
    match error {
        OpenError::OtherServer { expected, process, account } => {
            assert_eq!(expected, asked);
            assert_eq!(process, std::process::id());
            assert_eq!(account, Some(Ok(own_account())));
        }
        OpenError::Io(error) => panic!("refused for another reason: {error}"),
    }
    server.join().unwrap();
}

/// The server reads what the client wrote, which it must before it can act as the client, and then
/// asks how far it may.
#[test]
fn whoever_serves_the_port_may_only_identify_who_opened_it() {
    let name = pipe_name();
    let server = serve(&name, |pipe| {
        let mut byte = 0u8;
        let mut read = 0u32;
        // SAFETY: a one-byte buffer for a one-byte read on our own instance.
        let got = unsafe { ReadFile(pipe.as_raw_handle(), &mut byte, 1, &mut read, null_mut()) };
        assert!(got != 0 && read == 1, "{}", io::Error::last_os_error());
        // SAFETY: our own instance, which a client has written to.
        assert_ne!(unsafe { ImpersonateNamedPipeClient(pipe.as_raw_handle()) }, 0);
        let mut token: HANDLE = null_mut();
        // SAFETY: the thread's token while it impersonates, opened as this process.
        let opened = unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) } != 0;
        let mut level: SECURITY_IMPERSONATION_LEVEL = 0;
        let mut size = 0u32;
        // SAFETY: the level comes back in a place its size.
        let asked = opened
            && unsafe {
                GetTokenInformation(
                    token,
                    TokenImpersonationLevel,
                    (&raw mut level).cast(),
                    size_of::<SECURITY_IMPERSONATION_LEVEL>() as u32,
                    &mut size,
                )
            } != 0;
        // SAFETY: plain calls; the token is ours.
        unsafe {
            RevertToSelf();
            if opened {
                CloseHandle(token);
            }
        }
        asked.then_some(level)
    });
    let port = SerialPort::open(&name, &[Server::Process(std::process::id())]).unwrap();
    port.write_all(b"x").unwrap();
    assert_eq!(server.join().unwrap(), Some(SecurityIdentification));
}

#[test]
fn a_pipe_that_is_made_later_is_waited_for_and_one_that_never_is_is_not_for_long() {
    let (name, server) = (pipe_name(), [Server::Process(std::process::id())]);
    let isnt_there = |opened: Result<SerialPort, OpenError>| matches!(opened, Err(OpenError::Io(error)) if error.kind() == io::ErrorKind::NotFound);
    let end = || Instant::now() + Duration::from_secs(20);
    // Whoever waits only for a place doesn't wait for the pipe.
    let started = Instant::now();
    assert!(isnt_there(SerialPort::open_by(&name, &server, end())));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(isnt_there(SerialPort::open_once_there(&name, &server, Instant::now() + TAKEN_POLL)));
    let (opened, served) = thread::scope(|scope| {
        let opens = scope.spawn(|| SerialPort::open_once_there(&name, &server, end()));
        thread::sleep(5 * TAKEN_POLL);
        let served = serve(&name, |_| ());
        (opens.join().unwrap(), served)
    });
    assert!(opened.is_ok(), "{}", opened.err().unwrap());
    served.join().unwrap();
}

#[test]
fn a_read_or_write_gives_up_at_its_end_and_the_port_goes_on() {
    let name = pipe_name();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let server = serve(&name, move |pipe| {
        let _ = wait.recv();
        let (mut got, mut moved) = ([0u8; 1], 0);
        // SAFETY: the instance is ours, connected, and the buffers outlive the calls.
        unsafe {
            WriteFile(pipe.as_raw_handle(), b"late".as_ptr(), 4, &mut moved, null_mut());
            // Until the port is let go, as what is written goes with the pipe.
            while ReadFile(pipe.as_raw_handle(), got.as_mut_ptr(), 1, &mut moved, null_mut()) != 0 {}
        }
    });
    let port = SerialPort::open(&name, &[Server::Process(std::process::id())]).unwrap();
    let started = Instant::now();
    let patience = Duration::from_millis(150);
    // The longest that Windows' clock has. A wait can end that much early, and nobody minds: it's only there so that
    // nothing waits forever.
    let tick = Duration::from_millis(16);
    let mut buffer = [0u8; 16];
    let error = port.read_until(&mut buffer, started + patience).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    // How much later is up to how busy this PC is.
    let waited = started.elapsed();
    assert!((patience - tick..Duration::from_secs(20)).contains(&waited), "{waited:?}");
    // More than the pipe holds, with nobody reading it.
    let error = port.write_all_until(&vec![0; 1 << 20], Instant::now() + patience).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    go.send(()).unwrap();
    let read = port.read_until(&mut buffer, Instant::now() + Duration::from_secs(10)).unwrap();
    assert_eq!(&buffer[..read], b"late");
    drop(port);
    server.join().unwrap();
}

#[test]
fn each_boot_has_pipe_names_of_its_own() {
    let (one, two) = (pipe_tag().unwrap(), pipe_tag().unwrap());
    assert_eq!(one.len(), 2 * TAG_BYTES);
    assert!(one.chars().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(one, two);
}

/// The ID of a process the system runs that isn't this one: services.exe, which every Windows has.
fn a_system_process() -> u32 {
    // SAFETY: plain call; the snapshot is closed below.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    // SAFETY: a zeroed entry is a valid one to fill, once its size is said.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    let mut found = None;
    // SAFETY: the snapshot is open and the entry says its size.
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while more && found.is_none() {
        let length = entry.szExeFile.iter().position(|&unit| unit == 0).unwrap();
        if String::from_utf16_lossy(&entry.szExeFile[..length]).eq_ignore_ascii_case("services.exe") {
            found = Some(entry.th32ProcessID);
        }
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    // SAFETY: ours, and not used again.
    unsafe { CloseHandle(snapshot) };
    found.expect("services.exe runs")
}

/// An account this process may not read is read again as the system: an administrator reads it,
/// and a standard user, who can't take on the system's identity, is told so and not let through.
#[test]
fn an_account_this_process_may_not_read_is_read_as_the_system() {
    match process_account(a_system_process()) {
        Ok(account) => assert_eq!(account, SYSTEM_SID),
        Err(error) => {
            assert!(error.to_string().contains("the system's identity couldn't be taken on"), "{error}")
        }
    }
}

#[test]
fn a_copy_of_a_port_that_another_reads_knows_when_the_other_end_goes() {
    let name = pipe_name();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let server = serve(&name, move |_| wait.recv());
    let port = SerialPort::open(&name, &[Server::Process(std::process::id())]).unwrap();
    let copy = SerialPort::from_opened(port.as_handle().try_clone_to_owned().unwrap());
    thread::scope(|scope| {
        let reader = scope.spawn(|| port.read(&mut [0; 16]));
        assert!(!copy.has_ended());
        go.send(()).unwrap();
        assert_eq!(reader.join().unwrap().unwrap(), 0);
        assert!(copy.has_ended());
    });
    server.join().unwrap().unwrap();
}

#[test]
fn another_thread_can_end_a_read_that_waits_and_the_port_goes_on() {
    let name = pipe_name();
    let (done, wait) = std::sync::mpsc::channel::<()>();
    let server = serve(&name, move |_| wait.recv());
    let port = SerialPort::open(&name, &[Server::Process(std::process::id())]).unwrap();
    let (read, wrote) = thread::scope(|scope| {
        let reader = scope.spawn(|| port.read(&mut [0; 16]));
        let started = Instant::now();
        while !reader.is_finished() && started.elapsed() < Duration::from_secs(10) {
            port.cancel();
            thread::sleep(Duration::from_millis(1));
        }
        let wrote = port.write_all(b"still there");
        // The other end goes, which ends a read that still waits too, as something else.
        drop(done);
        (reader.join().unwrap(), wrote)
    });
    assert_eq!(read.unwrap_err().raw_os_error(), Some(ERROR_OPERATION_ABORTED as i32));
    assert!(wrote.is_ok());
    let _ = server.join().unwrap();
}
