// SPDX-License-Identifier: GPL-2.0-or-later
//! Text shared between the Mac's clipboard and a Linux or Windows machine's, while its screen is
//! open.
//!
//! The machine has a port of its own for it (`PORT_NAME`, a `virtserialport`), which QEMU gives
//! the Mac as a socket in the machine's run folder. A helper in the guest's desktop holds the
//! other end. Each way a line is one JSON object: `{"text":"..."}` is what was just copied, and
//! the guest says `{"hello":1}` when it starts listening, which it also does each time this end
//! connects. Nothing is sent to a guest that has not said hello: with no helper there QEMU would
//! keep it for whoever opens the port next.
//!
//! As with input, a thread of its own connects and writes, so the window never waits on QEMU or
//! on the guest. The window says what the Mac's clipboard holds (`offer`) and asks what the guest
//! copied (`take`); which text both ends already have is kept here, so nothing goes round twice.

use crate::link::connect_long;
use crate::store::{self, MACHINE_FILE};
use guesthouse_basics::json_file::write_json;
use guesthouse_clipboard_core::{Texts, passes, read_line};
use serde_json::Value;
use std::io::{BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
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

enum Message {
    /// The Mac's clipboard holds this.
    Offer(String),
    /// A line to write, from the thread that reads connection number `.0`.
    Answer(u64, String),
    /// Connection number `.0` ended.
    Gone(u64),
    Close,
}

/// The window's end. Dropping it closes the socket.
pub struct Clipboard {
    sender: Sender<Message>,
    texts: Arc<Mutex<Texts>>,
    settings: Arc<PathBuf>,
}

/// Whether the machine's `machine.json` has sharing on. Read at each call, so turning it off
/// stops text in both directions at once; a file that cannot be read means off.
fn switched_on(settings: &Path) -> bool {
    store::clipboard_enabled(settings)
}

fn locked(texts: &Mutex<Texts>) -> MutexGuard<'_, Texts> {
    texts.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Clipboard {
    /// `path` need not exist yet: it is tried every second. `settings` is the machine's
    /// `machine.json`, whose `clipboard` key says whether anything may pass.
    pub fn open(path: PathBuf, settings: PathBuf) -> Clipboard {
        let (sender, receiver) = mpsc::channel();
        let texts: Arc<Mutex<Texts>> = Arc::default();
        let settings = Arc::new(settings);
        let (on_thread, to_self, file) = (texts.clone(), sender.clone(), settings.clone());
        thread::Builder::new()
            .name("guesthouse-clipboard".into())
            .spawn(move || run(&path, &receiver, &to_self, &on_thread, &file))
            .expect("a thread for the clipboard socket");
        Clipboard { sender, texts, settings }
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
        let taken = locked(&self.texts).take_for_host();
        taken.filter(|_| self.enabled())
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
    texts: &Arc<Mutex<Texts>>,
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
                    if read_on_a_thread(&stream, number, to_self, texts, settings).is_ok() {
                        socket = Some(stream);
                    }
                }
                Err(_) => next_try = Instant::now() + RETRY,
            }
        }
        let line = match receiver.recv_timeout(RETRY) {
            Ok(Message::Offer(text)) => switched_on(settings).then(|| locked(texts).offered(&text)).flatten(),
            Ok(Message::Answer(from, line)) if from == number => Some(line),
            Ok(Message::Gone(from)) if from == number => {
                hang_up(&mut socket, texts);
                next_try = Instant::now() + RETRY;
                None
            }
            Ok(Message::Answer(..) | Message::Gone(_)) | Err(RecvTimeoutError::Timeout) => None,
            Ok(Message::Close) | Err(RecvTimeoutError::Disconnected) => {
                hang_up(&mut socket, texts);
                return;
            }
        };
        if let (Some(stream), Some(line)) = (socket.as_mut(), line)
            && stream.write_all(line.as_bytes()).is_err()
        {
            // Part of a line may be on its way; the guest drops a line it cannot read.
            hang_up(&mut socket, texts);
            next_try = Instant::now() + RETRY;
        }
    }
}

fn connect(path: &Path) -> std::io::Result<UnixStream> {
    let stream = connect_long(path)?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    Ok(stream)
}

/// Closes the socket both ways, which also ends the thread that reads it.
fn hang_up(socket: &mut Option<UnixStream>, texts: &Mutex<Texts>) {
    if let Some(socket) = socket.take() {
        let _ = socket.shutdown(Shutdown::Both);
    }
    locked(texts).hung_up();
}

/// Reads the guest's lines until the connection ends, and says so then.
fn read_on_a_thread(
    stream: &UnixStream,
    number: u64,
    to_writer: &Sender<Message>,
    texts: &Arc<Mutex<Texts>>,
    settings: &Arc<PathBuf>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let (to_writer, texts, settings) = (to_writer.clone(), texts.clone(), settings.clone());
    thread::Builder::new().name("guesthouse-clipboard-read".into()).spawn(move || {
        // A line too long or not UTF-8 ends the connection, and the next one starts clean.
        while let Ok(Some(line)) = read_line(&mut reader) {
            if let Some(answer) = locked(&texts).arrived(&line, switched_on(&settings)) {
                let _ = to_writer.send(Message::Answer(number, answer));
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
        while locked(&clipboard.texts).last_text() != Some("while nobody listened") {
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
}
