// SPDX-License-Identifier: GPL-2.0-or-later
//! Text, images and files shared between the Mac's clipboard and a Linux or Windows machine's, while its
//! screen is open.
//!
//! The machine has a port of its own for it (`PORT_NAME`, a `virtserialport`), which QEMU gives
//! the Mac as a socket in the machine's run folder. A helper in the guest's desktop holds the
//! other end. Each way a line is one JSON object: `{"text":"..."}` is what was just copied, and
//! the guest says `{"hello":1}` when it starts listening, which it also does each time this end
//! connects. Nothing is sent to a guest that has not said hello: with no helper there QEMU would
//! keep it for whoever opens the port next.
//!
//! A helper of version 2 says `{"hello":2,"kinds":[...]}` and is answered with this end's hello;
//! then PNG images cross too, as raw bytes after a header (`guesthouse_clipboard_core::wire`):
//! the Mac sends on change. The viewer fetches guest offers on a worker and checks the
//! pasteboard generation before publishing them. Windows advertises extra RTF, file and drag
//! kinds on this port. An older helper is sent nothing of version 2.
//!
//! As with input, a thread of its own connects and writes, so the window never waits on QEMU or
//! on the guest, except in `fetch`, which waits for the guest's bytes by design. The window says
//! what the Mac's clipboard holds (`offer`, `offer_image`) and asks what the guest copied (`take`,
//! `take_image_offer`); which text or image both ends already have is kept here, so nothing goes
//! round twice.

use crate::link::connect_long;
use crate::store::{self, MACHINE_FILE};
use guesthouse_basics::json_file::write_json;
pub use guesthouse_clipboard_core::wire::{DRAG, DROP, FILES, MOST_DATA, PNG, RICH};
use guesthouse_clipboard_core::{Arrival, Out, Session, passes, read_line, wire};
pub use guesthouse_clipboard_core::{FetchError, GuestOffer, ImageRefused};
use serde_json::Value;
use std::io::{BufReader, ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

/// Turns the machine's clipboard sharing on or off: the `clipboard` key of its `machine.json`, off
/// unless the person turned it on, as on the Linux host. Every other setting in the file stays.
pub fn set_enabled(machines: &Path, id: &str, on: bool) -> Result<(), String> {
    let machine = store::find(machines, id)?;
    let path = Path::new(&machine.folder).join(MACHINE_FILE);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("Cannot read {MACHINE_FILE}: {e}"))?;
    let mut settings: Value =
        serde_json::from_str(&text).map_err(|e| format!("{MACHINE_FILE} is not valid: {e}"))?;
    settings["clipboard"] = on.into();
    write_json(&path, &settings).map_err(|e| format!("Cannot write {MACHINE_FILE}: {e}"))
}

/// The port's name in the guest: `/dev/virtio-ports/NAME` in Linux, `\\.\Global\NAME` in Windows.
pub const PORT_NAME: &str = "com.ruxn.guesthouse.clipboard";
/// How long to wait between tries to reach QEMU.
const RETRY: Duration = Duration::from_millis(250);
/// How long a text may take to write before the socket is given up on.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the guest may leave a body it is sending without a byte, and how long a whole body may
/// take: 64 MiB took about 2 s on the port (around 31 MiB/s measured), so a guest that
/// sends slower than about 2 MiB/s is cut off and the port is free again.
const BODY_IDLE: Duration = Duration::from_secs(5);
const BODY_WHOLE: Duration = Duration::from_secs(30);
/// What a body's buffer starts at: it grows with the bytes that came, not with what the header
/// said, so a header alone makes the Mac hold no more than this.
const BODY_START: usize = 1 << 20;

enum Message {
    /// The Mac's clipboard holds this.
    Offer(String),
    /// The Mac's clipboard holds this PNG, numbered by `Clipboard::offer_image`.
    OfferImage(u64, Arc<Vec<u8>>),
    /// The `want` line of a fetch.
    Want(Out),
    Extended(u64, &'static str, Arc<Vec<u8>>, Arc<AtomicBool>),
    /// What to write, from the thread that reads connection number `.0`.
    Answer(u64, Vec<Out>),
    /// Connection number `.0` ended.
    Gone(u64),
    Close,
}

/// The state both threads and the window share, and the bell `fetch` waits on.
#[derive(Default)]
struct Shared {
    session: Mutex<Session>,
    changed: Condvar,
}

/// The window's end. Dropping it closes the socket.
pub struct Clipboard {
    sender: Sender<Message>,
    shared: Arc<Shared>,
    settings: Arc<PathBuf>,
    next_image: AtomicU64,
}

/// Whether the machine's `machine.json` has sharing on. Read at each call, so turning it off
/// stops text and images in both directions at once; a file that cannot be read means off.
fn switched_on(settings: &Path) -> bool {
    store::clipboard_enabled(settings)
}

fn locked(shared: &Shared) -> MutexGuard<'_, Session> {
    shared.session.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Clipboard {
    /// `path` need not exist yet: it is tried every second. `settings` is the machine's
    /// `machine.json`, whose `clipboard` key says whether anything may pass.
    pub fn open(path: PathBuf, settings: PathBuf) -> Clipboard {
        let (sender, receiver) = mpsc::channel();
        let shared: Arc<Shared> = Arc::default();
        let settings = Arc::new(settings);
        let (on_thread, to_self, file) = (shared.clone(), sender.clone(), settings.clone());
        thread::Builder::new()
            .name("guesthouse-clipboard".into())
            .spawn(move || run(&path, &receiver, &to_self, &on_thread, &file))
            .expect("a thread for the clipboard socket");
        Clipboard { sender, shared, settings, next_image: AtomicU64::new(1) }
    }

    /// Whether sharing is on for the machine.
    pub fn enabled(&self) -> bool {
        switched_on(&self.settings)
    }

    /// The Mac's clipboard holds `text`. It goes to the guest unless both ends have it already,
    /// or sharing is off.
    pub fn offer(&self, text: &str) {
        if passes(text) && self.enabled() {
            let _ = self.sender.send(Message::Offer(text.to_string()));
        }
    }

    /// What the guest copied since the last call, if anything.
    pub fn take(&self) -> Option<String> {
        let taken = locked(&self.shared).take_text();
        taken.filter(|_| self.enabled())
    }

    pub fn supports(&self, kind: &str) -> bool {
        locked(&self.shared).supports(kind)
    }

    pub fn send_item(&self, kind: &'static str, data: Vec<u8>) -> Result<u64, String> {
        self.send_cancellable(kind, data, Arc::default())
    }

    pub fn send_cancellable(
        &self,
        kind: &'static str,
        data: Vec<u8>,
        cancel: Arc<AtomicBool>,
    ) -> Result<u64, String> {
        if !self.enabled() || !self.supports(kind) || !wire::EXTRA.contains(&kind) || kind == DRAG {
            return Err("Clipboard sharing unavailable".into());
        }
        if data.len() as u64 > MOST_DATA {
            return Err("Transfer exceeds 64 MiB".into());
        }
        // Keep the helper's low offer numbers distinct from outbound file acknowledgements.
        let id = (1 << 32) + self.next_image.fetch_add(1, Ordering::Relaxed);
        self.sender.send(Message::Extended(id, kind, Arc::new(data), cancel)).map_err(|_| "Disconnected")?;
        Ok(id)
    }

    /// Wait on the file worker, without holding the viewer input lock.
    pub fn wait_delivery(&self, id: u64, wait: Duration) -> Result<(), String> {
        let (session, _) = self
            .shared
            .changed
            .wait_timeout_while(locked(&self.shared), wait, |s| s.version() != 0 && s.delivery(id).is_none())
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        session.delivery(id).unwrap_or_else(|| Err("File transfer was not confirmed".into()))
    }

    pub fn current(&self, id: u64) -> bool {
        locked(&self.shared).current_offer().is_some_and(|o| o.id == id)
    }

    /// The version the guest's helper said hello with on this connection, 0 before it did.
    pub fn guest_version(&self) -> u64 {
        locked(&self.shared).version()
    }

    /// Whether the guest's helper takes images (version 2). One that does not is sent text only;
    /// the window need not read an image off the Mac's clipboard for it.
    pub fn takes_images(&self) -> bool {
        locked(&self.shared).takes_images()
    }

    /// The Mac's clipboard holds the PNG `png` (a TIFF is the window's to turn into PNG first).
    /// It goes to the guest unless both ends have it already: now if its helper takes images, else
    /// at its next hello if it does then. Its number is for `delivery`.
    pub fn offer_image(&self, png: Vec<u8>) -> Result<u64, ImageRefused> {
        if !self.enabled() {
            return Err(ImageRefused::Off);
        }
        wire::image_passes(&png)?;
        let id = self.next_image.fetch_add(1, Ordering::Relaxed);
        let _ = self.sender.send(Message::OfferImage(id, Arc::new(png)));
        Ok(id)
    }

    /// What the guest said of image `id`: on its clipboard, or why not. `None` while it said
    /// nothing (it may be an old helper, which says nothing).
    pub fn delivery(&self, id: u64) -> Option<Result<(), String>> {
        locked(&self.shared).delivery(id)
    }

    /// One offer from the helper. The caller chooses whether to fetch it.
    pub fn take_offer(&self) -> Option<GuestOffer> {
        let taken = locked(&self.shared).take_offer();
        taken.filter(|_| self.enabled())
    }

    /// The image-only interface used by the Linux clipboard probe.
    pub fn take_image_offer(&self) -> Option<GuestOffer> {
        self.take_offer().filter(|o| o.kind == PNG)
    }

    /// The bytes of the guest's offer `id`, waiting at most `wait` for them. Asks the guest only
    /// now, and only for its current offer.
    pub fn fetch(&self, id: u64, wait: Duration) -> Result<Arc<Vec<u8>>, FetchError> {
        if !self.enabled() {
            return Err(FetchError::Off);
        }
        let want = locked(&self.shared).want(id)?;
        let _ = self.sender.send(Message::Want(want));
        let until = Instant::now() + wait;
        let mut session = locked(&self.shared);
        loop {
            if let Some(result) = session.take_fetched(id) {
                return result;
            }
            let now = Instant::now();
            if now >= until {
                session.gave_up(id);
                return Err(FetchError::Timeout);
            }
            session = self
                .shared
                .changed
                .wait_timeout(session, until - now)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        let _ = self.sender.send(Message::Close);
    }
}

fn run(
    path: &Path,
    receiver: &Receiver<Message>,
    to_self: &Sender<Message>,
    shared: &Arc<Shared>,
    settings: &Arc<PathBuf>,
) {
    let mut socket: Option<UnixStream> = None;
    let mut number = 0u64;
    let mut next_try = Instant::now();
    loop {
        if socket.is_none() && Instant::now() >= next_try {
            // A machine that is off, or one started before it had the port, has no socket: not
            // worth a line in the log every second.
            match connect(path) {
                Ok(stream) => {
                    number += 1;
                    if read_on_a_thread(&stream, number, to_self, shared, settings).is_ok() {
                        socket = Some(stream);
                    }
                }
                Err(_) => next_try = Instant::now() + RETRY,
            }
        }
        let mut stop = None;
        let outs = match receiver.recv_timeout(RETRY) {
            Ok(Message::Offer(text)) => switched_on(settings)
                .then(|| locked(shared).offered(&text))
                .flatten()
                .map(Out::Line)
                .into_iter()
                .collect(),
            Ok(Message::OfferImage(id, png)) => {
                let out = switched_on(settings).then(|| locked(shared).offered_image(id, png).ok().flatten());
                out.flatten().into_iter().collect()
            }
            Ok(Message::Extended(id, kind, data, cancel)) => {
                stop = Some(cancel);
                if switched_on(settings) {
                    locked(shared).extended(id, kind, data).into_iter().collect()
                } else {
                    Vec::new()
                }
            }
            Ok(Message::Want(out)) => vec![out],
            Ok(Message::Answer(from, outs)) if from == number => outs,
            Ok(Message::Gone(from)) if from == number => {
                hang_up(&mut socket, shared);
                next_try = Instant::now() + RETRY;
                Vec::new()
            }
            Ok(Message::Answer(..) | Message::Gone(_)) | Err(RecvTimeoutError::Timeout) => Vec::new(),
            Ok(Message::Close) | Err(RecvTimeoutError::Disconnected) => {
                hang_up(&mut socket, shared);
                return;
            }
        };
        if let Some(stream) = socket.as_mut()
            && outs.iter().any(|out| write_out(stream, out, settings, stop.as_deref()).is_err())
        {
            // Part of a line or a body may be on its way; the guest drops what it cannot read.
            hang_up(&mut socket, shared);
            next_try = Instant::now() + RETRY;
        }
    }
}

fn write_out(
    stream: &mut UnixStream,
    out: &Out,
    settings: &Path,
    cancel: Option<&AtomicBool>,
) -> std::io::Result<()> {
    let stopped = || cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) || !switched_on(settings);
    if stopped() && !matches!(out, Out::Line(s) if s == &wire::hello_line() || s == &wire::extended_hello()) {
        return Err(std::io::Error::other("Sharing stopped"));
    }
    match out {
        Out::Line(line) => stream.write_all(line.as_bytes()),
        Out::Data { header, body } => {
            stream.write_all(header.as_bytes())?;
            // Never append another header to a cancelled frame. The receiver
            // publishes only after reading and verifying the entire body.
            for chunk in body.chunks(256 * 1024) {
                if stopped() {
                    return Err(std::io::Error::other("Transfer cancelled"));
                }
                stream.write_all(chunk)?;
            }
            Ok(())
        }
    }
}

fn connect(path: &Path) -> std::io::Result<UnixStream> {
    let stream = connect_long(path)?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    Ok(stream)
}

/// Closes the socket both ways, which also ends the thread that reads it.
fn hang_up(socket: &mut Option<UnixStream>, shared: &Shared) {
    if let Some(socket) = socket.take() {
        let _ = socket.shutdown(Shutdown::Both);
    }
    locked(shared).hung_up();
    shared.changed.notify_all();
}

/// Reads the `bytes` raw bytes of a body, giving up when the guest leaves it idle or slow.
fn read_body(reader: &mut BufReader<UnixStream>, bytes: u64) -> Result<Vec<u8>, FetchError> {
    let until = Instant::now() + BODY_WHOLE;
    let _ = reader.get_ref().set_read_timeout(Some(BODY_IDLE));
    let mut body = Vec::with_capacity((bytes as usize).min(BODY_START));
    let mut chunk = vec![0u8; 1 << 16];
    let result = loop {
        let left = bytes - body.len() as u64;
        if left == 0 {
            break Ok(body);
        }
        if Instant::now() >= until {
            break Err(FetchError::Timeout);
        }
        let most = chunk.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        match reader.read(&mut chunk[..most]) {
            Ok(0) => break Err(FetchError::Ended),
            Ok(read) => body.extend_from_slice(&chunk[..read]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                break Err(FetchError::Timeout);
            }
            Err(_) => break Err(FetchError::Ended),
        }
    };
    let _ = reader.get_ref().set_read_timeout(None);
    result
}

/// Reads the guest's lines and bodies until the connection ends, and says so then.
fn read_on_a_thread(
    stream: &UnixStream,
    number: u64,
    to_writer: &Sender<Message>,
    shared: &Arc<Shared>,
    settings: &Arc<PathBuf>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let (to_writer, shared, settings) = (to_writer.clone(), shared.clone(), settings.clone());
    thread::Builder::new().name("guesthouse-clipboard-read".into()).spawn(move || {
        // A line too long or not UTF-8, a body cut off or a header not asked for ends the
        // connection, and the next one starts clean.
        while let Ok(Some(line)) = read_line(&mut reader) {
            let arrival = locked(&shared).arrived(&line, switched_on(&settings));
            shared.changed.notify_all();
            match arrival {
                Arrival::Answer(outs) if !outs.is_empty() => {
                    let _ = to_writer.send(Message::Answer(number, outs));
                }
                Arrival::Answer(_) => {}
                Arrival::Body { id, bytes } => {
                    let body = read_body(&mut reader, bytes);
                    let ended = body.is_err();
                    locked(&shared).body_read(id, body, switched_on(&settings));
                    shared.changed.notify_all();
                    if ended {
                        break;
                    }
                }
                Arrival::Broken => break,
            }
        }
        let _ = to_writer.send(Message::Gone(number));
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Read};
    use std::os::unix::net::UnixListener;

    /// The guest's end, as QEMU hands it on: a socket that is listened on before or after.
    #[test]
    fn the_socket_is_found_when_it_comes_and_again_after_it_went() {
        let path = std::env::temp_dir().join(format!("guesthouse-clip-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let clipboard = Clipboard::open(path.clone(), on_file());
        clipboard.offer("early");
        let listener = UnixListener::bind(&path).unwrap();
        let (mut guest, _) = listener.accept().unwrap();
        guest.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        guest.write_all(b"{\"hello\":1}\n").unwrap();
        let mut lines = BufReader::new(guest.try_clone().unwrap());
        let mut line = String::new();
        lines.read_line(&mut line).unwrap();
        assert_eq!(line, "{\"text\":\"early\"}\n");
        guest.write_all("{\"text\":\"gr\u{fc}\u{df}e\"}\n".as_bytes()).unwrap();
        let waited = Instant::now();
        let taken = loop {
            if let Some(text) = clipboard.take() {
                break text;
            }
            assert!(waited.elapsed() < Duration::from_secs(10), "nothing came from the guest");
            thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(taken, "gr\u{fc}\u{df}e");
        assert_eq!(clipboard.take(), None);
        // The guest restarts: the port closes, and the next connection gets what there is.
        drop(lines);
        guest.shutdown(Shutdown::Both).unwrap();
        let (mut guest, _) = listener.accept().unwrap();
        guest.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        clipboard.offer("while nobody listened");
        // The offer is looked at on the clipboard's thread, which the guest's hello must not beat:
        // once it is held, the hello is answered with it. Wait for that, not for a guessed time.
        let waited = Instant::now();
        while locked(&clipboard.shared).texts().last_text() != Some("while nobody listened") {
            assert!(waited.elapsed() < Duration::from_secs(10), "the offer was never looked at");
            thread::sleep(Duration::from_millis(5));
        }
        guest.write_all(b"{\"hello\":1}\n").unwrap();
        let mut lines = BufReader::new(guest.try_clone().unwrap());
        line.clear();
        lines.read_line(&mut line).unwrap();
        assert_eq!(line, "{\"text\":\"while nobody listened\"}\n");
        drop(clipboard);
        let mut rest = Vec::new();
        lines.read_to_end(&mut rest).unwrap();
        assert!(rest.is_empty(), "closing sends nothing more");
        let _ = std::fs::remove_file(&path);
    }

    /// A settings file with sharing on, for tests of the socket alone.
    fn on_file() -> PathBuf {
        let file = std::env::temp_dir().join(format!("guesthouse-clip-{}.json", std::process::id()));
        std::fs::write(&file, r#"{"clipboard":true}"#).unwrap();
        file
    }

    /// A machine's folder made as the app makes one, with the clipboard key left alone.
    fn a_machine() -> (PathBuf, PathBuf) {
        use crate::create::{self, NewMachine};
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("gh-clip-{}-{number}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let machines = root.join("Machines");
        std::fs::create_dir_all(&machines).unwrap();
        let source = |file: &str| {
            let path = root.join(file);
            std::fs::write(&path, file).unwrap();
            path
        };
        let request = NewMachine {
            name: "m".into(),
            cores: 2,
            memory_mb: 4096,
            disk: source("disk"),
            firmware_code: source("code"),
            firmware_vars: source("vars"),
            disk_folder: None,
            host_memory_mb: 16384,
            host_cores: 8,
        };
        create::create(&machines, &request).unwrap();
        (root, machines)
    }

    #[test]
    fn sharing_is_off_when_the_key_is_absent_and_reads_back_what_was_set() {
        let (root, machines) = a_machine();
        let file = store::default_folder_of(&machines, "m").join(MACHINE_FILE);
        assert!(!store::find(&machines, "m").unwrap().clipboard_shared);
        assert!(!store::clipboard_enabled(&file));
        assert!(!store::clipboard_enabled(&root.join("nothing.json")), "no file is off");
        set_enabled(&machines, "m", true).unwrap();
        assert!(store::find(&machines, "m").unwrap().clipboard_shared);
        assert!(store::clipboard_enabled(&file));
        let kept: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(kept["clipboard"], true);
        assert_eq!(kept["cores"], 2, "every other setting stays");
        set_enabled(&machines, "m", false).unwrap();
        assert!(!store::find(&machines, "m").unwrap().clipboard_shared);
        assert!(set_enabled(&machines, "nobody", true).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn while_off_nothing_is_offered_or_taken_and_it_goes_on_when_turned_on() {
        let (root, machines) = a_machine();
        let file = store::default_folder_of(&machines, "m").join(MACHINE_FILE);
        let path = root.join("clip.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let clipboard = Clipboard::open(path, file);
        let (mut guest, _) = listener.accept().unwrap();
        guest.set_read_timeout(Some(Duration::from_millis(700))).unwrap();
        let mut lines = BufReader::new(guest.try_clone().unwrap());
        assert!(!clipboard.enabled());
        // The guest says hello and copies something; the Mac copies something.
        guest.write_all(b"{\"hello\":1}\n{\"text\":\"from the guest\"}\n").unwrap();
        thread::sleep(Duration::from_millis(300));
        clipboard.offer("from the Mac");
        let mut line = String::new();
        assert!(lines.read_line(&mut line).is_err(), "nothing was sent while off: {line:?}");
        assert_eq!(clipboard.take(), None);
        // On: what the Mac copies goes, as the guest's hello was noted while off.
        set_enabled(&machines, "m", true).unwrap();
        clipboard.offer("from the Mac");
        guest.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        line.clear();
        lines.read_line(&mut line).unwrap();
        assert_eq!(line, "{\"text\":\"from the Mac\"}\n");
        // What the guest copied while off was not kept, and what it copies now comes.
        assert_eq!(clipboard.take(), None);
        guest.write_all(b"{\"text\":\"now\"}\n").unwrap();
        let waited = Instant::now();
        while clipboard.take().as_deref() != Some("now") {
            assert!(waited.elapsed() < Duration::from_secs(10), "nothing came from the guest");
            thread::sleep(Duration::from_millis(20));
        }
        // Off again: what is waiting is not given.
        guest.write_all(b"{\"text\":\"late\"}\n").unwrap();
        thread::sleep(Duration::from_millis(300));
        set_enabled(&machines, "m", false).unwrap();
        assert_eq!(clipboard.take(), None);
        drop(clipboard);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A guest's end of version 2 on a socket the clipboard connects to, as QEMU hands it on.
    struct Guest {
        socket: UnixStream,
        lines: BufReader<UnixStream>,
    }

    impl Guest {
        fn accept(listener: &UnixListener, hello: &[u8]) -> Guest {
            let (socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut guest = Guest { lines: BufReader::new(socket.try_clone().unwrap()), socket };
            guest.send(hello);
            guest
        }

        fn send(&mut self, bytes: &[u8]) {
            self.socket.write_all(bytes).unwrap();
        }

        fn line(&mut self) -> String {
            let mut line = String::new();
            self.lines.read_line(&mut line).unwrap();
            line
        }

        fn body(&mut self, bytes: usize) -> Vec<u8> {
            let mut body = vec![0; bytes];
            self.lines.read_exact(&mut body).unwrap();
            body
        }

        /// The next data header's length and checksum, and its body.
        fn data(&mut self) -> (u64, Vec<u8>) {
            let line = self.line();
            let wire::Word::Data { id, bytes, sha256, .. } = wire::word(line.trim_end()) else {
                panic!("{line}")
            };
            let body = self.body(bytes as usize);
            assert_eq!(wire::sha256(&body), sha256);
            (id, body)
        }

        /// Answers the Mac's `want` with these bytes, under this checksum.
        fn answer(&mut self, body: &[u8], sum: &[u8; 32]) {
            let line = self.line();
            let wire::Word::Want { id, .. } = wire::word(line.trim_end()) else { panic!("{line}") };
            self.send(wire::data_line(id, wire::PNG, body.len() as u64, sum).as_bytes());
            self.send(body);
        }
    }

    const NEW_HELLO: &[u8] = b"{\"hello\":2,\"kinds\":[\"text\",\"image/png\"]}\n";

    fn png(fill: u8, len: usize) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.resize(len, fill);
        bytes
    }

    /// A folder with a socket path and a settings file of its own, so one test can turn it off.
    fn a_port(on: bool) -> (PathBuf, UnixListener, PathBuf) {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("gh-clip2-{}-{number}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let settings = root.join("machine.json");
        std::fs::write(&settings, format!("{{\"clipboard\":{on}}}")).unwrap();
        let listener = UnixListener::bind(root.join("clip.sock")).unwrap();
        (root, listener, settings)
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let waited = Instant::now();
        while !done() {
            assert!(waited.elapsed() < Duration::from_secs(10), "{what}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn images_go_both_ways_with_a_new_helper_and_not_round_again() {
        let (root, listener, settings) = a_port(true);
        let clipboard = Clipboard::open(root.join("clip.sock"), settings);
        clipboard.offer("before");
        until("the offer is looked at", || locked(&clipboard.shared).texts().last_text() == Some("before"));
        let mut guest = Guest::accept(&listener, NEW_HELLO);
        assert_eq!(guest.line(), wire::hello_line());
        assert_eq!(guest.line(), "{\"text\":\"before\"}\n");
        until("the hello is heard", || clipboard.takes_images());
        // Mac → guest, eager, with the guest's word that it took it.
        let image = png(7, 3 << 20);
        let id = clipboard.offer_image(image.clone()).unwrap();
        let (sent, body) = guest.data();
        assert_eq!((sent, &body), (id, &image));
        guest.send(format!("{{\"took\":{id}}}\n").as_bytes());
        until("the guest's word", || clipboard.delivery(id).is_some());
        assert_eq!(clipboard.delivery(id), Some(Ok(())));
        // The same image again (the guest's echo, or the Mac's clipboard read again) does not go.
        assert!(clipboard.offer_image(image).is_ok());
        clipboard.offer("after");
        assert_eq!(guest.line(), "{\"text\":\"after\"}\n", "no image went before the text");
        // Guest → Mac, lazy: an offer, then the bytes when asked.
        guest.send(b"{\"offer\":{\"id\":40,\"kind\":\"image/png\"}}\n");
        let mut offer = None;
        until("the offer", || {
            offer = clipboard.take_image_offer();
            offer.is_some()
        });
        assert_eq!(offer.unwrap().id, 40);
        let theirs = png(9, 1 << 20);
        let answering = {
            let theirs = theirs.clone();
            thread::spawn(move || {
                guest.answer(&theirs, &wire::sha256(&theirs));
                guest
            })
        };
        assert_eq!(*clipboard.fetch(40, Duration::from_secs(10)).unwrap(), theirs);
        let mut guest = answering.join().unwrap();
        // It is on the Mac's clipboard now: offering it back sends nothing, the next text does.
        assert!(clipboard.offer_image(theirs).is_ok());
        clipboard.offer("last");
        assert_eq!(guest.line(), "{\"text\":\"last\"}\n");
        drop(clipboard);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_old_helper_gets_text_alone_and_no_word_of_version_2() {
        let (root, listener, settings) = a_port(true);
        let clipboard = Clipboard::open(root.join("clip.sock"), settings);
        let mut guest = Guest::accept(&listener, b"{\"hello\":1}\n");
        until("the hello is heard", || clipboard.guest_version() == 1);
        clipboard.offer("t");
        assert_eq!(guest.line(), "{\"text\":\"t\"}\n");
        assert!(!clipboard.takes_images());
        let id = clipboard.offer_image(png(1, 100)).unwrap();
        clipboard.offer("u");
        assert_eq!(guest.line(), "{\"text\":\"u\"}\n", "the image was not sent");
        assert_eq!(clipboard.delivery(id), None);
        // The old helper's offers are not heard; the Mac asks nothing.
        guest.send(b"{\"offer\":{\"id\":1,\"kind\":\"image/png\"}}\n{\"text\":\"g\"}\n");
        until("the text", || clipboard.take().as_deref() == Some("g"));
        assert_eq!(clipboard.take_image_offer(), None);
        assert_eq!(clipboard.fetch(1, Duration::from_millis(100)), Err(FetchError::NoOffer));
        drop(clipboard);
        guest.socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut rest = Vec::new();
        let _ = guest.lines.read_to_end(&mut rest);
        assert!(rest.is_empty(), "nothing more: {:?}", String::from_utf8_lossy(&rest));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_wrong_checksum_fails_the_fetch_and_the_port_goes_on() {
        let (root, listener, settings) = a_port(true);
        let clipboard = Clipboard::open(root.join("clip.sock"), settings);
        let mut guest = Guest::accept(&listener, NEW_HELLO);
        assert_eq!(guest.line(), wire::hello_line());
        guest.send(b"{\"offer\":{\"id\":1,\"kind\":\"image/png\"}}\n");
        until("the offer", || clipboard.take_image_offer().is_some());
        let theirs = png(3, 5000);
        let answering = thread::spawn(move || {
            guest.answer(&theirs, &wire::sha256(b"something else"));
            guest
        });
        assert_eq!(clipboard.fetch(1, Duration::from_secs(10)), Err(FetchError::BadSum));
        let mut guest = answering.join().unwrap();
        clipboard.offer("still here");
        assert_eq!(guest.line(), "{\"text\":\"still here\"}\n", "same connection");
        drop(clipboard);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_header_above_the_cap_or_a_body_cut_off_ends_only_that_connection() {
        let (root, listener, settings) = a_port(true);
        let clipboard = Clipboard::open(root.join("clip.sock"), settings);
        let mut guest = Guest::accept(&listener, NEW_HELLO);
        assert_eq!(guest.line(), wire::hello_line());
        // Above the cap: the Mac reads no body and hangs up.
        guest.send(b"{\"offer\":{\"id\":1,\"kind\":\"image/png\"}}\n");
        until("the offer", || clipboard.take_image_offer().is_some());
        let answering = thread::spawn(move || {
            let line = guest.line();
            assert!(line.starts_with("{\"want\""), "{line}");
            let header = format!(
                "{{\"data\":{{\"id\":1,\"kind\":\"image/png\",\"bytes\":{},\"sha256\":\"{}\"}}}}\n",
                MOST_DATA + 1,
                "0".repeat(64)
            );
            guest.send(header.as_bytes());
            let _ = guest.socket.write_all(&vec![0; 1 << 20]);
            let mut rest = Vec::new();
            let _ = guest.lines.read_to_end(&mut rest);
            rest
        });
        let started = Instant::now();
        assert_eq!(clipboard.fetch(1, Duration::from_secs(10)), Err(FetchError::Ended));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(answering.join().unwrap().is_empty(), "the Mac hung up and sent nothing more");
        // The next connection works, text first.
        clipboard.offer("again");
        let mut guest = Guest::accept(&listener, NEW_HELLO);
        assert_eq!(guest.line(), wire::hello_line());
        assert_eq!(guest.line(), "{\"text\":\"again\"}\n");
        // A body cut off in the middle: the connection ends at once, not at a timeout.
        guest.send(b"{\"offer\":{\"id\":2,\"kind\":\"image/png\"}}\n");
        until("the offer", || clipboard.take_image_offer().is_some());
        let answering = thread::spawn(move || {
            let line = guest.line();
            assert!(line.starts_with("{\"want\""), "{line}");
            let theirs = png(1, 100_000);
            guest.send(wire::data_line(2, wire::PNG, 100_000, &wire::sha256(&theirs)).as_bytes());
            guest.send(&theirs[..50_000]);
            guest.socket.shutdown(Shutdown::Both).unwrap();
        });
        let started = Instant::now();
        assert_eq!(clipboard.fetch(2, Duration::from_secs(10)), Err(FetchError::Ended));
        assert!(started.elapsed() < Duration::from_secs(5));
        answering.join().unwrap();
        // The guest's image was newer than "again", so the next hello gets no text; a new one goes.
        let mut guest = Guest::accept(&listener, NEW_HELLO);
        assert_eq!(guest.line(), wire::hello_line());
        until("the hello is heard", || clipboard.takes_images());
        clipboard.offer("third");
        assert_eq!(guest.line(), "{\"text\":\"third\"}\n");
        drop(clipboard);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_guest_that_never_answers_is_given_up_on_and_its_late_answer_is_read_past() {
        let (root, listener, settings) = a_port(true);
        let clipboard = Clipboard::open(root.join("clip.sock"), settings);
        let mut guest = Guest::accept(&listener, NEW_HELLO);
        assert_eq!(guest.line(), wire::hello_line());
        guest.send(b"{\"offer\":{\"id\":3,\"kind\":\"image/png\"}}\n");
        until("the offer", || clipboard.take_image_offer().is_some());
        let started = Instant::now();
        assert_eq!(clipboard.fetch(3, Duration::from_millis(300)), Err(FetchError::Timeout));
        assert!(started.elapsed() < Duration::from_secs(2));
        let theirs = png(2, 70_000);
        guest.answer(&theirs, &wire::sha256(&theirs));
        clipboard.offer("same connection");
        assert_eq!(guest.line(), "{\"text\":\"same connection\"}\n");
        drop(clipboard);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn while_off_no_image_goes_or_is_fetched() {
        let (root, listener, settings) = a_port(false);
        let clipboard = Clipboard::open(root.join("clip.sock"), settings.clone());
        let mut guest = Guest::accept(&listener, NEW_HELLO);
        assert_eq!(guest.line(), wire::hello_line(), "the hello says nothing of the clipboard");
        assert_eq!(clipboard.offer_image(png(1, 100)), Err(ImageRefused::Off));
        guest.send(b"{\"offer\":{\"id\":1,\"kind\":\"image/png\"}}\n");
        thread::sleep(Duration::from_millis(200));
        assert_eq!(clipboard.take_image_offer(), None);
        assert_eq!(clipboard.fetch(1, Duration::from_secs(1)), Err(FetchError::Off));
        // On: an offer made now is heard and fetched; then off while the bytes come: dropped.
        std::fs::write(&settings, r#"{"clipboard":true}"#).unwrap();
        guest.send(b"{\"offer\":{\"id\":2,\"kind\":\"image/png\"}}\n");
        until("the offer", || clipboard.take_image_offer().is_some());
        let line_and_off = {
            let settings = settings.clone();
            thread::spawn(move || {
                let line = guest.line();
                std::fs::write(&settings, r#"{"clipboard":false}"#).unwrap();
                let theirs = png(5, 1000);
                let wire::Word::Want { id, .. } = wire::word(line.trim_end()) else { panic!("{line}") };
                guest.send(wire::data_line(id, wire::PNG, 1000, &wire::sha256(&theirs)).as_bytes());
                guest.send(&theirs);
            })
        };
        assert_eq!(clipboard.fetch(2, Duration::from_secs(10)), Err(FetchError::Off));
        line_and_off.join().unwrap();
        assert_eq!(clipboard.offer_image(png(1, 100)), Err(ImageRefused::Off));
        drop(clipboard);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cancelled_drop_cannot_complete_or_replay_and_new_drop_is_acked() {
        let (root, listener, settings) = a_port(true);
        let clipboard = Clipboard::open(root.join("clip.sock"), settings);
        let hello = wire::extended_hello();
        let mut guest = Guest::accept(&listener, hello.as_bytes());
        assert_eq!(guest.line(), hello);
        let stop = Arc::new(AtomicBool::new(false));
        let size = 4 << 20;
        clipboard.send_cancellable(DROP, vec![1; size], stop.clone()).unwrap();
        assert!(matches!(wire::word(&guest.line()), wire::Word::Data { .. }));
        stop.store(true, Ordering::Release);
        let mut partial = Vec::new();
        guest.lines.read_to_end(&mut partial).unwrap();
        assert!(partial.len() < size);
        let mut guest = Guest::accept(&listener, hello.as_bytes());
        assert_eq!(guest.line(), hello);
        let id = clipboard.send_item(DROP, vec![2; 300_000]).unwrap();
        assert_eq!(guest.data(), (id, vec![2; 300_000]));
        guest.send(format!("{{\"took\":{id}}}\n").as_bytes());
        assert_eq!(clipboard.wait_delivery(id, Duration::from_secs(2)), Ok(()));
        drop(clipboard);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_cap_is_kept_on_the_macs_side_before_anything_moves() {
        let (root, _listener, settings) = a_port(true);
        let clipboard = Clipboard::open(root.join("clip.sock"), settings);
        let mut big = png(0, 8);
        big.resize(MOST_DATA as usize + 1, 0);
        assert_eq!(clipboard.offer_image(big), Err(ImageRefused::TooLarge));
        assert_eq!(clipboard.offer_image(b"GIF89a".to_vec()), Err(ImageRefused::NotPng));
        drop(clipboard);
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod windows_acceptance;
