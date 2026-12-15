// SPDX-License-Identifier: GPL-2.0-or-later
//! Viewer side of the session clipboard. Socket waits and tree I/O run off the input thread.
use crate::ffi::*;
use guesthouse_core::clipboard::{Clipboard, DRAG, DROP, FILES, PNG, RICH};
use guesthouse_core::guest_files::bundle::{self, Staged};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::Duration;

enum Received {
    Data(i32, Arc<Vec<u8>>),
    Files(Staged, u64),
}

struct Incoming {
    offer: u64,
    cancelled: bool,
    change: i64,
    result: Receiver<Option<Received>>,
}

pub struct Bridge {
    port: Arc<Clipboard>,
    seen: Option<i64>,
    version: u64,
    incoming: Option<Incoming>,
    clipboard_files: Option<Staged>,
    drag_files: Option<Staged>,
    sending: Option<Arc<AtomicBool>>,
}

fn change() -> i64 {
    unsafe { gh_screen_pasteboard_change_count() }
}

impl Bridge {
    pub fn open(sock: &str, settings: PathBuf) -> Self {
        Self {
            port: Arc::new(Clipboard::open(sock.into(), settings)),
            seen: None,
            version: 0,
            incoming: None,
            clipboard_files: None,
            drag_files: None,
            sending: None,
        }
    }

    pub fn cancel(&mut self) {
        // Drain any in-flight body before asking for another. A cancelled
        // reply must neither become pasteboard contents nor start a drag.
        if let Some(incoming) = self.incoming.as_mut() {
            incoming.cancelled = true;
        }
        if let Some(flag) = self.sending.take() {
            flag.store(true, Ordering::Release);
        }
    }

    pub fn negotiating(&self) -> bool {
        self.port.guest_version() == 0
    }

    pub fn prepare(
        &mut self,
        paths: Vec<PathBuf>,
        copy: Option<i64>,
    ) -> Option<impl FnOnce() -> Result<String, String> + Send + use<>> {
        let kind = if copy.is_some() { FILES } else { DROP };
        if !self.port.supports(kind) {
            return None;
        }
        let port = Arc::clone(&self.port);
        let flag = Arc::new(AtomicBool::new(false));
        self.cancel();
        self.sending = Some(flag.clone());
        Some(move || {
            let cancelled = || {
                flag.load(Ordering::Acquire) || !port.enabled() || copy.is_some_and(|count| change() != count)
            };
            if cancelled() {
                return Err("File transfer cancelled".into());
            }
            let data = bundle::pack(&paths).map_err(|e| e.to_string())?;
            if cancelled() {
                return Err("File transfer cancelled".into());
            }
            let id = port.send_cancellable(kind, data, flag.clone())?;
            let result = port.wait_delivery(id, Duration::from_secs(30));
            if flag.load(Ordering::Acquire) && result.is_err() {
                return Err("File transfer cancelled".into());
            }
            result?;
            Ok(if copy.is_some() { "Copied to Windows clipboard" } else { "Copied to Windows" }.into())
        })
    }

    fn fetch(&mut self, ui: GHScreenUIPtr) {
        if self.incoming.is_some() {
            return;
        }
        let Some(offer) = self.port.take_offer() else { return };
        let drag = if offer.kind == DRAG {
            let id = unsafe { gh_screen_drag_id(ui) };
            if id == 0 {
                return;
            }
            id
        } else {
            0
        };
        let (send, result) = mpsc::channel();
        let port = self.port.clone();
        self.incoming = Some(Incoming { offer: offer.id, cancelled: false, change: change(), result });
        thread::spawn(move || {
            let value = port.fetch(offer.id, Duration::from_secs(30)).ok().and_then(|bytes| {
                match offer.kind.as_str() {
                    PNG => Some(Received::Data(1, bytes)),
                    RICH => Some(Received::Data(2, bytes)),
                    FILES | DRAG => bundle::stage(&bytes).ok().map(|s| Received::Files(s, drag)),
                    _ => None,
                }
            });
            let _ = send.send(value);
        });
    }

    fn receive(&mut self, ui: GHScreenUIPtr) {
        let Some(incoming) = self.incoming.take() else { return };
        let received = match incoming.result.try_recv() {
            Ok(Some(value)) => value,
            Err(TryRecvError::Empty) => {
                self.incoming = Some(incoming);
                return;
            }
            _ => return,
        };
        if incoming.cancelled
            || !self.port.enabled()
            || !self.port.current(incoming.offer)
            || incoming.change != change()
        {
            return;
        }
        match received {
            Received::Data(kind, bytes) => {
                if !unsafe { gh_screen_put_item(kind, bytes.as_ptr(), bytes.len()) } {
                    return;
                }
            }
            Received::Files(staged, drag) => {
                let Ok(paths) = serde_json::to_string(&staged.roots) else { return };
                if !unsafe { gh_screen_receive_files(ui, cstr(&paths).as_ptr(), drag) } {
                    return;
                }
                if drag != 0 {
                    self.drag_files = Some(staged);
                    return;
                }
                self.clipboard_files = Some(staged);
            }
        }
        self.seen = Some(change());
    }

    pub fn sync(&mut self, ui: GHScreenUIPtr, key: bool) {
        let version = self.port.guest_version();
        if self.version != version {
            self.version = version;
            if self.clipboard_files.is_none() {
                self.seen = None;
            }
        }
        if self.seen != Some(change()) {
            self.clipboard_files = None;
        }
        if let Some(text) = self.port.take() {
            unsafe { gh_screen_pasteboard_set_string(cstr(&text).as_ptr()) };
            self.seen = Some(change());
        }
        self.receive(ui);
        self.fetch(ui);
        if !key || self.incoming.is_some() || version == 0 {
            return;
        }
        let cc = change();
        if self.seen == Some(cc) {
            return;
        }
        self.seen = Some(cc);
        let mut kind = -1;
        let mut len = 0;
        let raw = unsafe {
            gh_screen_read_item(self.port.supports(RICH), self.port.takes_images(), &mut kind, &mut len)
        };
        if raw.is_null() {
            if kind == 3 && self.port.supports(FILES) {
                unsafe { gh_screen_confirm_files(ui, cc) };
            }
            return;
        }
        let bytes = unsafe { std::slice::from_raw_parts(raw, len) }.to_vec();
        unsafe { libc::free(raw.cast()) };
        if cc != change() {
            return;
        }
        match kind {
            0 => {
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    self.port.offer(text);
                }
            }
            1 => {
                let _ = self.port.offer_image(bytes);
            }
            2 => {
                let _ = self.port.send_item(RICH, bytes);
            }
            _ => {}
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
#[test]
fn private_pasteboard_round_trip() {
    assert_eq!(unsafe { gh_screen_test_pasteboard() }, 0);
}
