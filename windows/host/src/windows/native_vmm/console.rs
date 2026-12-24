//! What the guest writes on its serial port, read from the file that the VMM keeps it in. What remoteman answers
//! there isn't in the file, and is read from the port itself.

use crate::events::Sink;
use crate::guest_ctl::{GuestCtl, read_answers, read_lines};
use crate::windows::boot::{Reading, Writing, relay};
use crate::windows::reader::{GRACE, read_to_the_end};
use guesthouse_hcs::serial::{SerialPort, Server};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

/// How often the file is looked at.
const POLL: Duration = Duration::from_millis(200);
/// What the VMM writes where it left something out, in `shared/vmm/src/devices/capped_log.rs`.
const LEFT_OUT: &[u8] =
    b"\n[Guesthouse: this log reached its size, so what came between here and its start was left out.]\n";
/// How much of the file is looked through at a time for that.
const PART: u64 = 1 << 20;

pub(super) fn read_guest(
    console: Following,
    jail: bool,
    on_line: &mut impl FnMut(&str),
    sink: &dyn Sink,
    ctl: &GuestCtl,
) {
    if !jail {
        return read_lines(console, on_line, sink, ctl);
    }
    let over = Arc::clone(&console.over);
    match relay(console) {
        Ok((jailed, lines)) => {
            read_to_the_end(&jailed, &over, GRACE, || read_lines(lines, on_line, sink, ctl));
        }
        Err(error) => sink.problem(format!(
            "What the guest writes on its serial port isn't shown, as its reader couldn't be jailed: {error}"
        )),
    }
}

/// Gives `ctl` the guest's serial port once the VMM serves it, to ask remoteman there as on Hyper-V, and reads
/// the answers there until the VMM ends. It's nobody's fault if that is before. Only a Windows guest answers.
pub(super) fn lets_ask(
    pipe: &str,
    process: u32,
    (windows, jail): (bool, bool),
    ctl: &GuestCtl,
    sink: &dyn Sink,
    over: &AtomicBool,
) {
    let port = loop {
        if over.load(Ordering::SeqCst) {
            return;
        }
        match SerialPort::open(pipe, &[Server::Process(process)]) {
            Ok(port) => break Arc::new(port),
            Err(_) => thread::sleep(POLL),
        }
    };
    let writer = Arc::new(Writing(Arc::clone(&port)));
    if !windows {
        return ctl.attach(writer, false);
    }
    if !jail {
        ctl.attach(writer, true);
        return read_answers(Reading(port), ctl);
    }
    match relay(Reading(port)) {
        Ok((jailed, lines)) => {
            // Not before there is somebody to read what it answers.
            ctl.attach(writer, true);
            read_to_the_end(&jailed, over, GRACE, || read_answers(lines, ctl));
        }
        Err(error) => sink.problem(format!(
            "remoteman in the guest can't be asked, as the reader of its answers couldn't be jailed: {error}"
        )),
    }
}

/// The file at `path` with nothing in it, open to be read. What an earlier run left would be shown as
/// this one's.
#[allow(clippy::disallowed_methods)] // the host's own file beside the machine's disk
pub(super) fn empty(path: &Path) -> std::io::Result<File> {
    File::create(path)?;
    File::open(path)
}

/// A file another process writes, read as it grows until `over`.
pub(super) struct Following {
    pub(super) file: File,
    pub(super) over: Arc<AtomicBool>,
}

impl Read for Following {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        loop {
            // Asked before the read, so nothing written before the end is missed.
            let over = self.over.load(Ordering::SeqCst);
            let read = self.file.read(buffer)?;
            if read > 0 || over || buffer.is_empty() {
                return Ok(read);
            }
            // The VMM cuts the file short when it's full, and goes on from there.
            let length = self.file.metadata()?.len();
            if length < self.file.stream_position()? {
                let goes_on = left_out_at(&mut self.file)?.unwrap_or(length);
                self.file.seek(SeekFrom::Start(goes_on))?;
                continue;
            }
            thread::sleep(POLL);
        }
    }
}

/// Where the VMM says in `file` that it left something out. What is before that was read before the cut, and
/// what is behind it wasn't. It's nowhere yet if the VMM has only cut the file. A guest that writes the same
/// words only has some of its own lines shown twice or not at all.
pub(super) fn left_out_at(file: &mut File) -> std::io::Result<Option<u64>> {
    let (mut found, mut at) = (None, 0);
    // With the end of what was read before, as the words can lie across two parts.
    let mut part = Vec::new();
    file.seek(SeekFrom::Start(0))?;
    while file.by_ref().take(PART).read_to_end(&mut part)? > 0 {
        if let Some(last) = part.windows(LEFT_OUT.len()).rposition(|words| words == LEFT_OUT) {
            found = Some(at + last as u64);
        }
        let gone = part.len().saturating_sub(LEFT_OUT.len() - 1);
        part.drain(..gone);
        at += gone as u64;
    }
    Ok(found)
}
