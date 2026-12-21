//! The Mac has a separate virtio port, reachable only through this VM's private run folder.
//! Never listen on the network here. Stay in the signed-in user's session, with no overlay
//! until the viewer asks. If it disappears, the read deadline also unwinds parking and DPI.
use super::form::{begin_invoke, run as overlay};
use super::native::{WM_CLOSE, post_message};
use super::state::{LINE_MAX_BYTES, Link, Output, Shared};
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read};
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_IO_PENDING, GetLastError, WAIT_OBJECT_0},
    Storage::FileSystem::{FILE_FLAG_OVERLAPPED, ReadFile, WriteFile},
    System::{
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        Threading::{CreateEventW, WaitForSingleObject},
    },
};

#[derive(Clone)]
pub struct Port(Arc<File>);

impl Port {
    // vioser needs independent overlapped reads and writes. Always reap a cancelled
    // operation before dropping its event, buffer or OVERLAPPED.
    fn transfer(&self, read: Option<&mut [u8]>, write: &[u8]) -> io::Result<usize> {
        let handle = self.0.as_raw_handle();
        unsafe {
            let mut op: OVERLAPPED = std::mem::zeroed();
            op.hEvent = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
            if op.hEvent.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut n = 0;
            let ok = match read {
                Some(buf) => ReadFile(handle, buf.as_mut_ptr(), buf.len() as u32, &mut n, &mut op),
                None => WriteFile(handle, write.as_ptr(), write.len() as u32, &mut n, &mut op),
            };
            let result = if ok == 0 && GetLastError() != ERROR_IO_PENDING {
                Err(io::Error::last_os_error())
            } else {
                if ok == 0 && WaitForSingleObject(op.hEvent, 8000) != WAIT_OBJECT_0 {
                    CancelIoEx(handle, &op);
                }
                if GetOverlappedResult(handle, &op, &mut n, 1) == 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(n as usize)
                }
            };
            CloseHandle(op.hEvent);
            result
        }
    }

    pub fn cancel(&self) {
        // SAFETY: cancels pending overlapped I/O on this handle so reader/writer wake promptly.
        unsafe {
            CancelIoEx(self.0.as_raw_handle(), std::ptr::null());
        }
    }

    pub fn line(&self, text: &str) -> io::Result<()> {
        for mut part in format!("{text}\n").as_bytes().chunks(4096) {
            while !part.is_empty() {
                let n = self.transfer(None, part)?;
                if n == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                part = &part[n..];
            }
        }
        Ok(())
    }
}

impl Read for Port {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.transfer(Some(buf), &[])
    }
}

fn next(reader: &mut BufReader<Port>) -> Option<String> {
    let mut bytes = guesthouse_basics::capped_line::read_capped_bytes(reader, LINE_MAX_BYTES).ok()??;
    // A disconnected port can leave a partial command at EOF.
    if bytes.pop()? != b'\n' {
        return None;
    }
    String::from_utf8(bytes).ok()
}

pub fn run() -> i32 {
    // The Local namespace is per interactive session. Keep the handle even
    // while reconnecting, so a second launch cannot take over a closed port.
    let _one = match crate::helper::windows::one_a_session("Osmose") {
        Ok(Some(handle)) => handle,
        Ok(None) => return 0,
        Err(()) => return 1,
    };
    loop {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OVERLAPPED)
            .open(r"\\.\Global\com.ruxn.guesthouse.apps");
        if file.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
            file = OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .custom_flags(FILE_FLAG_OVERLAPPED)
                .open(r"\\.\KosmApps");
        }
        // The user can leave Osmose disabled. No port will be added until reboot.
        if file.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
            std::thread::sleep(Duration::from_secs(15));
            continue;
        }
        if let Ok(file) = file {
            let port = Port(Arc::new(file));
            if port.line("ready").is_ok() {
                let mut reader = BufReader::new(port.clone());
                match next(&mut reader).as_deref() {
                    Some("begin") => {
                        // Each overlay owns its UI thread and its thread-local hooks.
                        let _ = std::thread::spawn(move || overlay(String::new(), Some(reader))).join();
                        let _ = port.line("stopped");
                    }
                    Some("catalog") => super::com::in_apartment(|| {
                        let answer = super::apps::apps_line(1, false)
                            .unwrap_or_else(|why| super::link::answer_line(1, false, &why));
                        let _ = port.line(&answer);
                    }),
                    _ => {}
                }
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

pub fn serve(shared: &Arc<Shared>, mut reader: BufReader<Port>) {
    let link = Arc::new(Link::new(Output::Serial(reader.get_ref().clone()), false));
    shared.links().current = Some(link.clone());
    let writing = link.clone();
    let writer = std::thread::spawn(move || writing.write_loop());
    let greeted = link.clone();
    begin_invoke(shared, Box::new(move |helper| helper.greet(&greeted)));
    while !link.is_closed()
        && let Some(line) = next(&mut reader)
    {
        if line == "end" {
            break;
        }
        if line == "ping" {
            link.send(r#"{"t":"pong"}"#.into());
            continue;
        }
        let asked = link.clone();
        begin_invoke(shared, Box::new(move |helper| helper.on_request(&asked, &line)));
    }
    link.close();
    let _ = writer.join();
    post_message(shared.window.load(Ordering::SeqCst), WM_CLOSE);
}
