//! Handles that a new program gets of this one. Windows has them marked for that as the program starts, and a
//! program that another thread starts at that moment the standard library's way gets every marked one. So the
//! two kinds of start take turns, and a handle is marked for no longer than its own program's start.

use super::*;
use std::marker::PhantomData;
use std::sync::{Mutex, MutexGuard, PoisonError};

static TURN: Mutex<()> = Mutex::new(());

fn turn() -> MutexGuard<'static, ()> {
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Handles that can be inherited for as long as this is there, which is to be for one start of a program that is
/// given a list of them. Every other start through this crate waits until then.
pub struct HandedDown<'a> {
    handles: Vec<RawHandle>,
    _open: PhantomData<BorrowedHandle<'a>>,
    _turn: MutexGuard<'static, ()>,
}

impl<'a> HandedDown<'a> {
    /// One may be among `handles` twice, as output and error.
    pub fn new(handles: impl IntoIterator<Item = BorrowedHandle<'a>>) -> io::Result<Self> {
        let mut handed = Self { handles: Vec::new(), _open: PhantomData, _turn: turn() };
        for handle in handles {
            let raw = handle.as_raw_handle();
            if !handed.handles.contains(&raw) {
                // Kept first, so that it is unmarked whatever comes next.
                handed.handles.push(raw);
                mark(raw, HANDLE_FLAG_INHERIT)?;
            }
        }
        Ok(handed)
    }

    /// Each of them once, for the list that the program is given.
    pub fn list(&self) -> &[RawHandle] {
        &self.handles
    }
}

impl Drop for HandedDown<'_> {
    fn drop(&mut self) {
        for &handle in &self.handles {
            // It could fail only for a handle that isn't open, and nobody inherits that.
            let _ = mark(handle, 0);
        }
    }
}

fn mark(handle: RawHandle, inherit: u32) -> io::Result<()> {
    // SAFETY: this changes nothing but the flag, and the handle is open, as it's borrowed for as long.
    check(unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, inherit) })
}

/// Runs `start`, which starts a program the standard library's way, while no other program's handles can be
/// inherited. Nothing but the start belongs in it, as the others wait for that long.
pub fn start_apart<T>(start: impl FnOnce() -> T) -> T {
    let _turn = turn();
    start()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc::{RecvTimeoutError, channel};

    const NO_WINDOW: u32 = 0x0800_0000;
    const LIMIT: Duration = Duration::from_secs(60);

    /// A program that goes on for ten minutes, started the standard library's way.
    fn waits() -> Child {
        let ping = Path::new(&std::env::var_os("SystemRoot").unwrap()).join(r"System32\ping.exe");
        let mut command = Command::new(ping);
        command.args(["-n", "600", "127.0.0.1"]).creation_flags(NO_WINDOW);
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
    }

    fn is_marked(handle: &OwnedHandle) -> bool {
        let mut flags = 0;
        // SAFETY: the handle is open, and there is a place for the answer.
        check(unsafe {
            windows_sys::Win32::Foundation::GetHandleInformation(handle.as_raw_handle(), &mut flags)
        })
        .unwrap();
        flags & HANDLE_FLAG_INHERIT != 0
    }

    #[test]
    fn a_program_started_meanwhile_gets_nothing_that_is_anothers() {
        let (mut others, write) = io::pipe().unwrap();
        let write = OwnedHandle::from(write);
        let handed = HandedDown::new([write.as_handle(), write.as_handle()]).unwrap();
        assert!(handed.list() == [write.as_raw_handle()] && is_marked(&write));
        let (send, started) = channel();
        let starts = thread::spawn(move || send.send(start_apart(waits)));
        assert_eq!(started.recv_timeout(Duration::from_millis(300)).err(), Some(RecvTimeoutError::Timeout));
        drop(handed);
        let mut program = started.recv_timeout(LIMIT).unwrap();
        starts.join().unwrap().unwrap();
        assert!(!is_marked(&write));

        // It runs, and holds no end of the pipe.
        drop(write);
        let (send, closed) = channel();
        thread::spawn(move || send.send(others.read(&mut [0]).unwrap()));
        let read = closed.recv_timeout(Duration::from_secs(10));
        let runs = program.try_wait().unwrap().is_none();
        program.kill().unwrap();
        program.wait().unwrap();
        assert!(runs, "it had ended already");
        assert_eq!(read, Ok(0), "it holds the pipe open");
    }

    /// One that can't be marked leaves neither the others marked nor the turn taken.
    #[test]
    fn a_start_that_fails_lets_the_next_go_on() {
        let (_read, write) = io::pipe().unwrap();
        let write = OwnedHandle::from(write);
        // SAFETY: no handle has this number, and nothing is done with it but the call that fails.
        let none = unsafe { BorrowedHandle::borrow_raw(0x7fff_fff0 as RawHandle) };
        assert!(HandedDown::new([write.as_handle(), none]).is_err());
        assert!(!is_marked(&write));
        let panicked = thread::spawn(|| start_apart(|| panic!("a start that goes wrong"))).join();
        assert!(panicked.is_err());
        assert_eq!(start_apart(|| 7), 7);
    }
}
