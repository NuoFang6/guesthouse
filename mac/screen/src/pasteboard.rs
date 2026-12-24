// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Viewer side of the session clipboard. Socket waits and tree I/O run off the input thread.
use crate::ffi::*;
use guesthouse_core::clipboard::{
    Clipboard, DRAG, DROP, FILES, GuestOffer, PNG, Policy, RICH, ToGuest, Transfer, png_from_guest, policy,
    rich_from_guest,
};
use guesthouse_core::guest_files::bundle::{self, Staged};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

const REPLACED: &str = "Guest copy replaced the Mac clipboard";
const REFUSED: &str = "Could not accept guest files. Check names, size and folder depth.";
const FETCH_PAUSE: Duration = Duration::from_secs(1);
const DROP_SETTLE_WAIT: Duration = Duration::from_secs(2);

const WATCH_ARMED: u8 = 0;
const WATCH_DISARMED: u8 = 1;
const WATCH_CHANGED: u8 = 2;

struct DropTargetWatch {
    state: AtomicU8,
}

impl DropTargetWatch {
    fn armed() -> Self {
        Self { state: AtomicU8::new(WATCH_ARMED) }
    }

    fn trip(&self) -> bool {
        self.state.compare_exchange(WATCH_ARMED, WATCH_CHANGED, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    fn disarm(&self) -> bool {
        self.state.compare_exchange(WATCH_ARMED, WATCH_DISARMED, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    fn changed(&self) -> bool {
        self.state.load(Ordering::Acquire) == WATCH_CHANGED
    }
}

struct DropReservation {
    port: Arc<Clipboard>,
    transfer: Arc<Transfer>,
    id: Option<u64>,
}

impl DropReservation {
    fn disarm(&mut self) {
        self.id = None;
    }
}

impl Drop for DropReservation {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            self.port.cancel_drop(id, &self.transfer);
        }
    }
}

enum Received {
    /// Text alone: a rich item whose formatting is not passed on.
    Text(String),
    Data(i32, Arc<Vec<u8>>),
    Files(Staged, u64),
}

struct Incoming {
    offer: GuestOffer,
    policy: Policy,
    cancelled: bool,
    change: i64,
    result: Receiver<Option<Received>>,
}

pub struct Bridge {
    port: Arc<Clipboard>,
    /// Read again for every command and receipt, including the end of a long fetch.
    settings: PathBuf,
    focused: bool,
    observed: Option<(i64, Policy, u64)>,
    announced: Option<Arc<Transfer>>,
    prepared: std::sync::Weak<Transfer>,
    seen: Option<i64>,
    incoming: Option<Incoming>,
    next_fetch: Instant,
    next_reply: Instant,
    clipboard_files: Option<Staged>,
    drag_files: Option<Staged>,
    pending_drag: Option<(GuestOffer, u64)>,
    notice: Option<&'static str>,
    pending_copy: Option<(i64, Arc<Transfer>)>,
    drop_settle_wait: Duration,
}

fn change() -> i64 {
    unsafe { gh_screen_pasteboard_change_count() }
}

impl Bridge {
    pub fn open(sock: &str, settings: PathBuf) -> Self {
        Self {
            port: Arc::new(Clipboard::open(sock.into(), settings.clone())),
            settings,
            focused: false,
            observed: None,
            announced: None,
            prepared: Default::default(),
            seen: None,
            incoming: None,
            next_fetch: Instant::now(),
            next_reply: Instant::now(),
            clipboard_files: None,
            drag_files: None,
            pending_drag: None,
            notice: None,
            pending_copy: None,
            drop_settle_wait: DROP_SETTLE_WAIT,
        }
    }

    pub fn take_notice(&mut self) -> Option<&'static str> {
        self.notice.take()
    }

    fn withdraw(&mut self) {
        if let Some(transfer) = self.announced.take() {
            transfer.cancel();
        }
    }

    pub fn set_focus(&mut self, focused: bool) {
        self.focused = focused;
        if !focused {
            self.withdraw();
            if let Some(transfer) = self.prepared.upgrade() {
                transfer.cancel();
            }
            self.observed = None;
            self.pending_drag = None;
            if let Some(incoming) = self.incoming.as_mut() {
                incoming.cancelled = true;
            }
        }
    }

    pub fn cancel(&mut self) {
        self.withdraw();
        // Drain any in-flight body before asking for another. A cancelled
        // reply must neither become pasteboard contents nor start a drag.
        if let Some(incoming) = self.incoming.as_mut() {
            incoming.cancelled = true;
        }
        self.pending_copy = None;
        self.pending_drag = None;
    }

    pub fn negotiating(&self) -> bool {
        self.port.guest_version() == 0
    }

    pub fn supports_drop(&self) -> bool {
        self.port.supports(DROP)
    }

    pub fn prepare(
        &mut self,
        paths: Vec<PathBuf>,
        copy: Option<i64>,
        to_desktop: bool,
        same_target: impl Fn() -> bool + Send + 'static,
    ) -> Result<Job, String> {
        if !self.focused || !policy(&self.settings).sends(if copy.is_some() { FILES } else { DROP }) {
            return Err("File sharing in this direction is off".into());
        }
        let (kind, transfer, reserved_id) = match copy {
            Some(cc) => {
                let Some((count, transfer)) = self.pending_copy.take() else {
                    return Err("File copy expired".into());
                };
                if cc != count || cc != change() {
                    return Err("Clipboard changed".into());
                }
                (FILES, transfer, None)
            }
            None => {
                let transfer = self.port.begin_transfer(Arc::default())?;
                // Settle Windows' target Explorer tab/folder before packing starts. An older helper
                // knows nothing of it and takes the window in front when the files come.
                let settles = self.port.settles_drops();
                let id = settles.then(|| self.port.reserve_drop(&transfer)).transpose()?;
                (DROP, transfer, id)
            }
        };
        let port = Arc::clone(&self.port);
        let settle_wait = self.drop_settle_wait;
        self.cancel();
        self.prepared = Arc::downgrade(&transfer);
        let done = if copy.is_some() {
            "Copied to Windows clipboard"
        } else if to_desktop {
            "Copied to Windows Desktop"
        } else {
            "Copied to Windows"
        };
        let target_watch = copy.is_none().then(|| Arc::new(DropTargetWatch::armed()));
        let watch_for_job = target_watch.clone();
        Ok(Job::new_with_watch(transfer, target_watch, move |transfer| {
            let mut reservation =
                DropReservation { port: Arc::clone(&port), transfer: Arc::clone(&transfer), id: reserved_id };
            let target_changed = || !same_target() || watch_for_job.as_ref().is_some_and(|w| w.changed());
            let cancelled =
                || transfer.cancelled() || !port.enabled() || copy.is_some_and(|count| change() != count);
            if target_changed() {
                return Err("The drop target changed".into());
            }
            if cancelled() {
                return Err("File transfer cancelled".into());
            }
            if let Some(id) = reservation.id {
                let settled = port.wait_drop(id, &transfer, settle_wait);
                if target_changed() {
                    return Err("The drop target changed".into());
                }
                if let Some(w) = watch_for_job.as_ref()
                    && !w.disarm()
                {
                    return Err("The drop target changed".into());
                }
                settled?;
            }
            if target_changed() {
                return Err("The drop target changed".into());
            }
            if cancelled() {
                return Err("File transfer cancelled".into());
            }
            let data = bundle::pack_cancellable(&paths, || transfer.cancelled() || target_changed())
                .map_err(
                    |e| if target_changed() { "The drop target changed".into() } else { e.to_string() },
                )?;
            if target_changed() {
                return Err("The drop target changed".into());
            }
            if cancelled() {
                return Err("File transfer cancelled".into());
            }
            let id = match reservation.id {
                Some(id) => port.send_transfer_with_id(id, kind, data, transfer.clone()),
                None => port.send_transfer(kind, data, transfer.clone()),
            }
            .map_err(|e| if target_changed() { "The drop target changed".into() } else { e })?;
            reservation.disarm();
            let delivered = transfer.wait(id, false, Duration::from_secs(30));
            if let Some(w) = watch_for_job.as_ref() {
                w.disarm();
            }
            match delivered {
                Ok(()) => Ok(done.into()),
                // The watch trips only while the drop can still be stopped.
                Err(_) if watch_for_job.as_ref().is_some_and(|w| w.changed()) => {
                    Err("The drop target changed".into())
                }
                Err(e) => Err(e),
            }
        }))
    }

    fn fetch(&mut self, ui: GHScreenUIPtr) {
        if self.incoming.is_some() || Instant::now() < self.next_fetch {
            return;
        }
        let (offer, drag) = if let Some(offer) = self.port.take_offer() {
            self.pending_drag = None;
            let drag = if offer.kind == DRAG { unsafe { gh_screen_drag_id(ui) } } else { 0 };
            (offer, drag)
        } else if let Some(pending) = self.pending_drag.take() {
            pending
        } else {
            return;
        };
        let settings = policy(&self.settings);
        let plain = settings.clipboard_plain_text;
        // With the plain-text limit an image or a file copy of the guest stays there.
        if !settings.receives(&offer.kind) {
            return;
        }
        if offer.kind == DRAG {
            if drag == 0 || drag != unsafe { gh_screen_drag_id(ui) } || !self.port.current(&offer) {
                return;
            }
            if !unsafe { gh_screen_drag_outside(ui, drag) } {
                self.pending_drag = Some((offer, drag));
                return;
            }
        }
        let (send, result) = mpsc::channel();
        let port = self.port.clone();
        self.incoming = Some(Incoming {
            offer: offer.clone(),
            policy: settings,
            cancelled: false,
            change: change(),
            result,
        });
        thread::spawn(move || {
            let kind = offer.kind.as_str();
            let value = port.fetch_offer(&offer, Duration::from_secs(30)).ok().and_then(|bytes| match kind {
                // The system's decoders read a PNG this end wrote, never the guest's bytes.
                PNG => png_from_guest(&bytes).map(|png| Received::Data(1, Arc::new(png))),
                // The guest's RTF never reaches a Mac program as it came: it is rewritten here,
                // and without a rewritten document the text goes alone.
                RICH => rich_from_guest(&bytes, plain).map(|(text, rich)| match rich {
                    Some(item) => Received::Data(2, Arc::new(item)),
                    None => Received::Text(text),
                }),
                FILES | DRAG => bundle::stage(&bytes).ok().map(|s| Received::Files(s, drag)),
                _ => None,
            });
            let _ = send.send(value);
        });
    }

    fn receive(&mut self, ui: GHScreenUIPtr) {
        let Some(incoming) = self.incoming.take() else { return };
        let received = match incoming.result.try_recv() {
            Ok(value) => value,
            Err(TryRecvError::Empty) => {
                self.incoming = Some(incoming);
                return;
            }
            Err(TryRecvError::Disconnected) => None,
        };
        // Include decoding, staging, cancellation and refused bodies in the pause.
        // Leave the latest offer on the port until it can actually be fetched.
        self.next_fetch = Instant::now() + FETCH_PAUSE;
        if incoming.cancelled
            || policy(&self.settings) != incoming.policy
            || !self.port.current(&incoming.offer)
            || incoming.change != change()
        {
            return;
        }
        let Some(received) = received else {
            if matches!(incoming.offer.kind.as_str(), FILES | DRAG) {
                self.notice = Some(REFUSED);
            }
            return;
        };
        let is_file = matches!(received, Received::Files(..));
        match received {
            Received::Text(text) => {
                if !unsafe { gh_screen_pasteboard_set_string(cstr(&text).as_ptr()) } {
                    return;
                }
            }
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
        if !is_file {
            self.clipboard_files = None;
        }
        self.seen = Some(change());
        self.notice = Some(REPLACED);
    }

    // Never finish a background fetch into another application's clipboard.
    pub fn sync(&mut self, ui: GHScreenUIPtr, focused: bool) {
        self.set_focus(focused);
        if self.clipboard_files.is_some() && self.seen != Some(change()) {
            self.clipboard_files = None;
        }
        if focused
            && let Some(text) = self.port.take()
            && unsafe { gh_screen_pasteboard_set_string(cstr(&text).as_ptr()) }
        {
            self.notice = Some(REPLACED);
            self.seen = Some(change());
            self.clipboard_files = None;
        }
        self.receive(ui);
        if focused {
            self.fetch(ui);
            self.update_offer();
        }
    }

    fn update_offer(&mut self) {
        let p = policy(&self.settings);
        let Some(epoch) = self
            .port
            .offer_epoch()
            .filter(|_| self.focused && p.clipboard && p.clipboard_to_guest == ToGuest::Automatic)
        else {
            self.withdraw();
            self.observed = None;
            return;
        };
        let cc = change();
        let state = (cc, p, epoch);
        if self.observed == Some(state) {
            return;
        }
        self.withdraw();
        self.observed = Some(state);
        if self.pending_copy.as_ref().is_some_and(|(at, _)| *at != cc) {
            self.pending_copy = None;
        }
        // Never echo a guest copy or prompt again while its confirmation sheet is up.
        if self.seen == Some(cc) || self.pending_copy.is_some() {
            return;
        }
        let formats = unsafe { gh_screen_board_formats() };
        let kinds: Vec<_> = [(1, "text"), (2, PNG), (4, RICH), (8, FILES)]
            .into_iter()
            .filter_map(|(bit, kind)| {
                (formats & bit != 0 && p.sends(kind) && (kind == "text" || self.port.supports(kind)))
                    .then_some(kind)
            })
            .collect();
        if !kinds.is_empty() && cc == change() {
            self.announced = self.port.announce(kinds, p, epoch, move || change() == cc);
        }
    }

    pub fn requested(&mut self, ui: GHScreenUIPtr) -> Result<Option<Job>, String> {
        if !self.focused || Instant::now() < self.next_reply {
            return Ok(None);
        }
        let Some(kind) = self.announced.as_ref().and_then(|a| a.take_request()) else { return Ok(None) };
        let transfer = self.announced.take().unwrap();
        let Some((cc, p, epoch)) = self.observed else { return Ok(None) };
        if cc != change() || p != policy(&self.settings) || self.port.offer_epoch() != Some(epoch) {
            return Ok(None);
        }
        self.next_reply = Instant::now() + FETCH_PAUSE;
        self.read_mac(ui, transfer, cc, Some(kind))
    }

    /// Called only by the viewer's explicit Send Mac Clipboard command.
    pub fn send_mac(&mut self, ui: GHScreenUIPtr) -> Result<Option<Job>, String> {
        if !self.focused {
            return Err("Focus this machine first".into());
        }
        self.cancel();
        let transfer = self.port.begin_transfer(Arc::default())?;
        self.read_mac(ui, transfer, change(), None)
    }

    fn read_mac(
        &mut self,
        ui: GHScreenUIPtr,
        transfer: Arc<Transfer>,
        cc: i64,
        requested: Option<&str>,
    ) -> Result<Option<Job>, String> {
        let mut kind = -1;
        let mut len = 0;
        let settings = policy(&self.settings);
        if !settings.sends("text") {
            return Err("Mac to guest clipboard sharing is off".into());
        }
        let plain = settings.clipboard_plain_text;
        let rich = requested.is_none_or(|k| k == RICH) && self.port.supports(RICH) && !plain;
        let images = requested.is_none_or(|k| k == PNG) && self.port.takes_images() && !plain;
        let raw = unsafe { gh_screen_read_item(rich, images, requested == Some(PNG), &mut kind, &mut len) };
        if raw.is_null() {
            if kind == 3 && plain {
                return Err("This machine's clipboard passes plain text only".into());
            }
            if kind == 3
                && requested.is_none_or(|k| k == FILES)
                && settings.sends(FILES)
                && self.port.supports(FILES)
                && cc == change()
            {
                self.pending_copy = Some((cc, transfer));
                unsafe { gh_screen_confirm_files(ui, cc) };
                return Ok(None);
            }
            return Err("No shareable item on the Mac clipboard".into());
        }
        let bytes = unsafe { std::slice::from_raw_parts(raw, len) }.to_vec();
        unsafe { libc::free(raw.cast()) };
        let format = match kind {
            0 => "text",
            1 => PNG,
            2 => RICH,
            _ => return Err("Unsupported clipboard format".into()),
        };
        if requested.is_some_and(|k| k != format) {
            return Err("Clipboard format changed".into());
        }
        let port = self.port.clone();
        self.prepared = Arc::downgrade(&transfer);
        Ok(Some(Job::new(transfer, move |transfer| {
            if cc != change() {
                return Err("Clipboard changed".into());
            }
            let id = port.send_transfer(format, bytes, transfer.clone())?;
            transfer.wait(id, format == "text", Duration::from_secs(30))?;
            Ok("Sent to guest clipboard".into())
        })))
    }
}

pub struct Job {
    desktop_stop: Option<Arc<AtomicBool>>,
    transfer: Option<Arc<Transfer>>,
    target_watch: Option<Arc<DropTargetWatch>>,
    run: Box<dyn FnOnce() -> Result<String, String> + Send>,
}

impl Job {
    fn new(
        transfer: Arc<Transfer>,
        run: impl FnOnce(Arc<Transfer>) -> Result<String, String> + Send + 'static,
    ) -> Self {
        Self::new_with_watch(transfer, None, run)
    }

    fn new_with_watch(
        transfer: Arc<Transfer>,
        target_watch: Option<Arc<DropTargetWatch>>,
        run: impl FnOnce(Arc<Transfer>) -> Result<String, String> + Send + 'static,
    ) -> Self {
        Self {
            desktop_stop: None,
            transfer: Some(transfer.clone()),
            target_watch,
            run: Box::new(move || run(transfer)),
        }
    }

    pub fn desktop(run: impl FnOnce(&dyn Fn() -> bool) -> Result<String, String> + Send + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        Self {
            desktop_stop: Some(stop.clone()),
            transfer: None,
            target_watch: None,
            run: Box::new(move || run(&|| stop.load(Ordering::Acquire))),
        }
    }
}

struct Running {
    desktop_stop: Option<Arc<AtomicBool>>,
    transfer: Option<Arc<Transfer>>,
    target_watch: Option<Arc<DropTargetWatch>>,
    result: Receiver<Result<String, String>>,
    shown: Option<u64>,
}

#[derive(Default)]
pub struct TransferStatus {
    running: Option<Running>,
    clear_at: Option<Instant>,
}

fn progress(sent: u64, total: u64) -> Option<String> {
    if total < 1 << 20 {
        return None;
    }
    if sent == total {
        return Some("Waiting for guest confirmation…".into());
    }
    Some(format!(
        "Sending to guest · {}% of {:.1} MiB · Esc to cancel",
        sent * 100 / total,
        total as f64 / 1048576.0
    ))
}

impl TransferStatus {
    pub fn can_start(&self, key_window: bool) -> bool {
        key_window && self.running.is_none()
    }

    #[cfg(test)]
    pub(crate) fn arm_drop_watch_for_test(&mut self) {
        let (_tx, rx) = mpsc::channel();
        self.running = Some(Running {
            desktop_stop: None,
            transfer: None,
            target_watch: Some(Arc::new(DropTargetWatch::armed())),
            result: rx,
            shown: None,
        });
    }

    #[cfg(test)]
    pub(crate) fn target_changed_for_test(&self) -> bool {
        self.running.as_ref().and_then(|r| r.target_watch.as_ref()).is_some_and(|w| w.changed())
    }

    pub fn cancel(&self) {
        if let Some(stop) = self.running.as_ref().and_then(|r| r.desktop_stop.as_ref()) {
            stop.store(true, Ordering::Release);
        }
        if let Some(transfer) = self.running.as_ref().and_then(|r| r.transfer.as_ref()) {
            transfer.cancel();
        }
    }

    /// Cancels an active drop whose destination has not yet settled (or, with an older helper,
    /// has not yet been packed and sent) when user input may switch Explorer tabs or folders.
    pub fn input_may_change_target(&self) {
        let Some(running) = self.running.as_ref() else { return };
        let Some(watch) = running.target_watch.as_ref() else { return };
        if let Some(transfer) = running.transfer.as_ref() {
            transfer.cancel_in_time(|| watch.trip());
        } else {
            watch.trip();
        }
    }

    pub fn note(&mut self, ui: GHScreenUIPtr, msg: &str) {
        unsafe { gh_screen_ui_set_pointer_note(ui, cstr(msg).as_ptr()) };
        self.clear_at = Some(Instant::now() + Duration::from_secs(4));
    }

    pub fn start(&mut self, ui: GHScreenUIPtr, job: Job) {
        let (send, result) = mpsc::channel();
        let note = if job.transfer.is_some() {
            "Sending to guest… · Esc to cancel"
        } else {
            "Sending files to guest Desktop…"
        };
        self.note(ui, note);
        self.clear_at = None;
        self.running = Some(Running {
            desktop_stop: job.desktop_stop,
            transfer: job.transfer,
            target_watch: job.target_watch,
            result,
            shown: None,
        });
        thread::spawn(move || {
            let _ = send.send((job.run)());
        });
    }

    // Only the session ticker touches the view. A worker can finish after the window closes.
    pub fn tick(&mut self, ui: GHScreenUIPtr) {
        let Some(running) = self.running.as_mut() else {
            if self.clear_at.is_some_and(|t| t <= Instant::now()) {
                self.clear_at = None;
                unsafe { gh_screen_ui_set_pointer_note(ui, std::ptr::null()) };
            }
            return;
        };
        let msg = match running.result.try_recv() {
            Ok(Ok(msg)) => msg,
            Ok(Err(msg)) => msg,
            Err(TryRecvError::Disconnected) => "Transfer interrupted".into(),
            Err(TryRecvError::Empty) => {
                if let Some(transfer) = &running.transfer {
                    let (sent, total) = transfer.progress();
                    if running.shown != Some(sent)
                        && let Some(msg) = progress(sent, total)
                    {
                        running.shown = Some(sent);
                        unsafe { gh_screen_ui_set_pointer_note(ui, cstr(&msg).as_ptr()) };
                    }
                }
                return;
            }
        };
        self.running = None;
        self.note(ui, &msg);
    }
}

impl Drop for TransferStatus {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests;
