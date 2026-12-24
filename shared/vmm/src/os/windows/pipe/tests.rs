// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Wdk::Storage::FileSystem::{FILE_PIPE_CONNECTED_STATE, FILE_PIPE_REJECT_REMOTE_CLIENTS};
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY};
use windows_sys::Win32::Security::{
    CreateWellKnownSid, DuplicateTokenEx, RevertToSelf, SID_AND_ATTRIBUTES, SecurityImpersonation,
    SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TokenImpersonation, TokenIntegrityLevel, WinLowLabelSid,
};
use windows_sys::Win32::System::Pipes::PeekNamedPipe;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken, SetThreadToken};

use super::super::security::access_text_of;
use super::*;
use crate::os::{EventPoller, PollEvent};

/// Far more than anything here takes, also on a busy PC.
const LIMIT: Duration = Duration::from_secs(60);

/// A pipe's name that no other test has.
pub(crate) fn new_name() -> OsString {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{PREFIX}guesthouse-test-{}-{next}", std::process::id()).into()
}

/// Another program's end of a pipe. It never waits longer than a test may take.
pub(crate) struct Client {
    pub(crate) pipe: File,
    read: Vec<u8>,
}

impl Client {
    pub(crate) fn try_connect(name: &OsStr) -> io::Result<Self> {
        let pipe = OpenOptions::new().read(true).write(true).open(name)?;
        Ok(Self { pipe, read: Vec::new() })
    }

    /// Waits for its turn, as a client of a pipe has to.
    pub(crate) fn connect(name: &OsStr) -> Self {
        let started = Instant::now();
        loop {
            match Self::try_connect(name) {
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && started.elapsed() < LIMIT => {
                    thread::sleep(Duration::from_millis(1));
                }
                result => return result.unwrap(),
            }
        }
    }

    pub(crate) fn say(&mut self, words: &str) {
        self.pipe.write_all(words.as_bytes()).unwrap();
    }

    /// Take what is there. An error once the other side has hung up and all is read.
    fn take(&mut self) -> io::Result<()> {
        let mut there = 0;
        let pipe = self.pipe.as_raw_handle().cast();
        // SAFETY: our own pipe, and a place for the count. Nothing else is asked for.
        if unsafe { PeekNamedPipe(pipe, null_mut(), 0, null_mut(), &raw mut there, null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let start = self.read.len();
        self.read.resize(start + there as usize, 0);
        self.pipe.read_exact(&mut self.read[start..])
    }

    /// The next `len` bytes, or `None` if the other side hung up before that.
    pub(crate) fn hear(&mut self, len: usize) -> Option<Vec<u8>> {
        self.hear_until(|read| (read.len() >= len).then_some(len))
    }

    /// The next line, without its end.
    pub(crate) fn line(&mut self) -> Option<String> {
        let line = self.hear_until(|read| Some(read.iter().position(|&byte| byte == b'\n')? + 1))?;
        Some(String::from_utf8_lossy(&line).trim_end().to_string())
    }

    /// The next line with this in it.
    pub(crate) fn line_with(&mut self, text: &str) -> String {
        loop {
            let line = self.line().unwrap_or_else(|| panic!("hung up before it said {text:?}"));
            if line.contains(text) {
                return line;
            }
        }
    }

    /// Drop what is said until `span` is over, and tell how much that was.
    pub(crate) fn forget_after(&mut self, span: Duration) -> usize {
        thread::sleep(span);
        self.take().unwrap();
        std::mem::take(&mut self.read).len()
    }

    fn hear_until(&mut self, enough: impl Fn(&[u8]) -> Option<usize>) -> Option<Vec<u8>> {
        let started = Instant::now();
        loop {
            let taken = self.take();
            if let Some(len) = enough(&self.read) {
                return Some(self.read.drain(..len).collect());
            }
            taken.ok()?;
            assert!(started.elapsed() < LIMIT, "nothing more came after {:?}", self.read);
            thread::sleep(Duration::from_millis(1));
        }
    }
}

pub(crate) fn has_client(end: &PipeEnd) -> bool {
    end.state().is_some_and(|state| state.NamedPipeState == FILE_PIPE_CONNECTED_STATE)
}

/// Break this end, so that Windows refuses all that is asked of it from here on.
pub(crate) fn spoil(end: &mut PipeEnd) {
    end.pipe = new_event().unwrap();
}

fn wait_for(mut ready: impl FnMut() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(started.elapsed() < LIMIT);
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn only_the_user_may_open_a_pipe_and_only_on_this_computer() {
    let name = new_name();
    let mut ends = serve_pipe(&name, 2).unwrap();
    // Windows says of a trust label it reads that it could have been inherited.
    let user = own_user().unwrap();
    let wanted = format!("O:{user}D:P(A;;FA;;;{user})S:AI(ML;;NWNR;;;ME)");
    for end in &ends {
        assert_eq!(access_text_of(&end.pipe).unwrap(), wanted);
        let kind = end.state().unwrap().NamedPipeType;
        assert_eq!(kind & FILE_PIPE_REJECT_REMOTE_CLIENTS, FILE_PIPE_REJECT_REMOTE_CLIENTS, "{kind:#x}");
    }
    // The client sees the same list, and is one of those who may.
    let client = Client::connect(&name);
    assert_eq!(access_text_of(&client.pipe).unwrap(), wanted);
    wait_for(|| ends.iter_mut().any(|end| end.accept().unwrap()));
}

/// Does `as_it` on this thread as a program that the user's own account runs with little trust, such as a
/// browser's sandbox.
fn with_little_trust<T>(as_it: impl FnOnce() -> T) -> T {
    let done = |succeeded: BOOL| assert_ne!(succeeded, 0, "{}", io::Error::last_os_error());
    let mut low = [0u32; 17];
    let mut size = size_of_val(&low) as u32;
    let (mut own, mut token) = (null_mut(), null_mut());
    // SAFETY: the buffers are as long as said, and what they are for goes with the class. Both tokens are new
    // handles, freed at the end, and the second is for this thread alone.
    unsafe {
        done(CreateWellKnownSid(WinLowLabelSid, null_mut(), low.as_mut_ptr().cast(), &raw mut size));
        done(OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_QUERY, &raw mut own));
        let _own = OwnedHandle::from_raw_handle(own.cast());
        let access = TOKEN_QUERY | TOKEN_IMPERSONATE | TOKEN_ADJUST_DEFAULT;
        let kind = TokenImpersonation;
        done(DuplicateTokenEx(own, access, null(), SecurityImpersonation, kind, &raw mut token));
        let _token = OwnedHandle::from_raw_handle(token.cast());
        // As a label of trust, in Windows' SDK.
        let sid = SID_AND_ATTRIBUTES { Sid: low.as_mut_ptr().cast(), Attributes: 0x20 };
        let label = TOKEN_MANDATORY_LABEL { Label: sid };
        let length = size_of_val(&label) as u32;
        done(SetTokenInformation(token, TokenIntegrityLevel, (&raw const label).cast(), length));
        done(SetThreadToken(null(), token));
        let result = as_it();
        done(RevertToSelf());
        result
    }
}

/// What `docs/security.md` says. A VMM in a container can't ask for more trust than it has, but Windows keeps such
/// programs from what one single container is let at. The last list shows that it's this that does it.
#[test]
fn the_users_programs_of_little_trust_get_at_no_pipe() {
    let user = own_user().unwrap();
    let lists = [
        (access_text(&user, None), false),
        (access_text(&user, Some("S-1-15-2-1-2-3-4-5-6-7")), false),
        (format!("O:{user}D:P(A;;FA;;;{user})S:(ML;;NWNR;;;LW)"), true),
    ];
    for (list, lets_in) in lists {
        let name = new_name();
        let access = Descriptor::from_text(&list).unwrap();
        let _end = PipeEnd::new(&wide(&name).unwrap(), &access, 1, BUFFER, true).unwrap();
        let opened = with_little_trust(|| Client::try_connect(&name).map(drop));
        let refused = opened.err().and_then(|error| error.raw_os_error());
        assert_eq!(refused, (!lets_in).then_some(ERROR_ACCESS_DENIED as i32), "{list}");
    }
}

#[test]
fn a_pipe_carries_bytes_both_ways_without_making_us_wait() {
    let name = new_name();
    let mut end = serve_pipe(&name, 1).unwrap().remove(0);
    assert!(!end.accept().unwrap());
    let mut client = Client::connect(&name);
    wait_for(|| end.accept().unwrap());
    let mut buf = [0; 3000];
    assert_eq!(end.read(&mut buf).unwrap_err().kind(), ErrorKind::WouldBlock);

    // More than the pipe holds, so that both sides have to wait for each other.
    let words: Vec<u8> = (0..300_000u32).map(|n| (n % 251) as u8).collect();
    let mut sent = 0;
    while let Ok(len) = end.write(&words[sent..]) {
        sent += len;
    }
    assert!((BUFFER as usize..words.len()).contains(&sent), "{sent}");
    let mut heard = Vec::new();
    let poller = EventPoller::new().unwrap();
    poller.register(end.output_event(), 1, false, true).unwrap();
    poller.register(end.input_event(), 2, true, false).unwrap();
    while heard.len() < words.len() {
        heard.extend(client.hear(1).unwrap());
        heard.append(&mut client.read);
        // It says when there is room again.
        if sent < words.len() {
            assert!(poller.wait(&mut [PollEvent::default(); 2], Some(LIMIT)).unwrap() > 0);
            while let Ok(len) = end.write(&words[sent..]) {
                if len == 0 {
                    break;
                }
                sent += len;
            }
        }
    }
    assert!(heard == words);

    // The other way, with the client gone before all of it is read.
    client.pipe.write_all(&words[..50_000]).unwrap();
    assert!(!end.client_left());
    drop(client);
    assert!(end.client_left());
    let mut read = Vec::new();
    loop {
        match end.read(&mut buf) {
            Ok(0) => break,
            Ok(len) => read.extend_from_slice(&buf[..len]),
            Err(e) => assert_eq!(e.kind(), ErrorKind::WouldBlock),
        }
    }
    assert!(read == words[..50_000]);
    assert_eq!(end.write(b"!").unwrap_err().kind(), ErrorKind::BrokenPipe);

    // The next client gets nothing of what was said to the last one.
    end.disconnect().unwrap();
    let mut next = Client::connect(&name);
    wait_for(|| end.accept().unwrap());
    assert_eq!(end.write(b"hello").unwrap(), 5);
    assert_eq!(next.hear(5).unwrap(), b"hello");
}

#[test]
fn a_client_that_comes_goes_and_leaves_words_is_heard() {
    let name = new_name();
    let mut end = serve_pipe(&name, 1).unwrap().remove(0);
    for _ in 0..50 {
        Client::connect(&name).say("still here");
        wait_for(|| end.accept().unwrap());
        let mut buf = [0; 64];
        wait_for(|| end.read(&mut buf).is_ok_and(|len| &buf[..len] == b"still here"));
        wait_for(|| end.read(&mut buf).is_ok_and(|len| len == 0));
        end.disconnect().unwrap();
    }
}

#[test]
fn what_was_written_last_is_still_there_after_our_end() {
    let name = new_name();
    let mut end = serve_pipe(&name, 1).unwrap().remove(0);
    let mut client = Client::connect(&name);
    wait_for(|| end.accept().unwrap());
    assert_eq!(end.write(b"bye\n").unwrap(), 4);
    drop(end);
    assert_eq!(client.line().unwrap(), "bye");
    assert_eq!(client.line(), None);
}

/// Make an instance of a pipe as a program would that wants clients which are not its own.
fn grab(name: &OsStr) -> Result<OwnedHandle, u32> {
    let name = wide(name).unwrap();
    // SAFETY: the name ends in a zero, and there are no attributes.
    let raw = unsafe { CreateNamedPipeW(name.as_ptr(), PIPE_ACCESS_DUPLEX, 0, 255, 0, 0, 0, null()) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error().raw_os_error().unwrap() as u32);
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw.cast()) })
}

const GRAB: &str = "GUESTHOUSE_TEST_GRAB_PIPE";

/// Not a test of its own: the other process of the next one.
#[test]
fn grab_a_pipe_as_another_process() {
    let Some(name) = std::env::var_os(GRAB) else { return };
    match (grab(&name), serve_pipe(&name, 1)) {
        (Err(ERROR_PIPE_BUSY | ERROR_ACCESS_DENIED), Err(_)) => println!("refused"),
        (grabbed, served) => println!("got it: {:?} {}", grabbed.map(drop), served.is_ok()),
    }
}

#[test]
fn another_process_cannot_take_a_pipe_over() {
    let name = new_name();
    let mut ends = serve_pipe(&name, 2).unwrap();
    let grab_it = || {
        let mut other = Command::new(std::env::current_exe().unwrap());
        other.args(["--exact", "os::windows::pipe::tests::grab_a_pipe_as_another_process", "--nocapture"]);
        let said = String::from_utf8(other.env(GRAB, &name).output().unwrap().stdout).unwrap();
        assert!(said.contains("refused") && !said.contains("got it"), "{said}");
    };
    grab_it();
    // Not between two clients either.
    let client = Client::connect(&name);
    let mut here = None;
    wait_for(|| {
        here = ends.iter_mut().position(|end| end.accept().unwrap());
        here.is_some()
    });
    drop(client);
    grab_it();
    ends[here.unwrap()].disconnect().unwrap();
    grab_it();
    // And once we are gone it is free.
    drop(ends);
    grab(&name).unwrap();
}

#[test]
fn a_name_that_somebody_has_is_not_shared() {
    let name = new_name();
    let theirs = grab(&name).unwrap();
    let err = serve_pipe(&name, 255).err().unwrap().to_string();
    assert!(err.contains(name.to_str().unwrap()), "{err}");
    drop(theirs);
    serve_pipe(&name, 255).unwrap();
}

#[test]
fn a_pipe_needs_its_full_name() {
    for name in ["vmm.sock", r"C:\run\vmm.sock", r"\\.\pipe\", r"\\server\pipe\vmm", ""] {
        let err = serve_pipe(name.as_ref(), 1).err().unwrap();
        assert_eq!(err.kind(), ErrorKind::InvalidInput, "{name}");
    }
}

#[test]
fn an_unbuffered_pipe_says_whether_all_was_read() {
    let name = new_name();
    let mut end = serve_unbuffered_pipe(&name, 1).unwrap().remove(0);
    let mut client = Client::connect(&name);
    wait_for(|| end.accept().unwrap());
    assert_eq!(end.write(b"hello").unwrap(), 5);
    assert!(!end.all_read().unwrap());
    client.pipe.read_exact(&mut [0; 4]).unwrap();
    assert!(!end.all_read().unwrap(), "a part is not all");
    assert_eq!(end.write(b"!").unwrap_err().kind(), ErrorKind::WouldBlock);
    client.pipe.read_exact(&mut [0; 1]).unwrap();
    assert!(end.all_read().unwrap());
    assert!(end.hang_up());

    // One that goes without having read it.
    end.listen().unwrap();
    let client = Client::connect(&name);
    wait_for(|| end.accept().unwrap());
    end.write(b"hello").unwrap();
    drop(client);
    wait_for(|| end.all_read().is_err());
    assert!(!end.hang_up());

    // And whoever reads while we hang up has either all of it or not, and we know which.
    let mut counts = [0; 2];
    for round in 0..2000 {
        end.listen().unwrap();
        let mut client = Client::connect(&name);
        wait_for(|| end.accept().unwrap());
        let reader = thread::spawn(move || {
            let mut heard = 0;
            while let Ok(len @ 1..) = client.pipe.read(&mut [0; 64]) {
                heard += len;
            }
            heard
        });
        assert_eq!(end.write(&[7; 100]).unwrap(), 100);
        for _ in 0..round % 100 * 400 {
            std::hint::spin_loop();
        }
        let all_read = end.hang_up();
        assert_eq!(all_read, reader.join().unwrap() == 100, "round {round}");
        counts[usize::from(all_read)] += 1;
    }
    println!("not read {}, read {}", counts[0], counts[1]);
}
