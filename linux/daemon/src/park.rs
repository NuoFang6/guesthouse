//! Parking: the app pauses the VM's processors with QEMU's `stop`, and tells the daemon so, which
//! then lets none of the guest's deadlines run out until it is unparked (`Session::pause`). QEMU and
//! the daemon stay alive meanwhile, however long that is.
//!
//! The app says it over the control socket, [`CONTROL_SOCKET`], in the control folder beside the run
//! folder ([`crate::slot::control_beside`]), which QEMU's jail does not reach: one line of JSON each
//! way, then the daemon closes the connection.
//!
//! ```text
//! {"op":"park"}    {"op":"unpark"}    {"op":"status"}
//! {"ok":true,"state":"parked","settled":true}
//! {"ok":true,"state":"running","settled":false}
//! {"ok":false,"error":"malformed"}
//! ```
//!
//! `settled` says whether every queue with work on the card has reached its last fence. While the
//! daemon is parked it also leaves [`PARKED_NOTE`] in the control folder, which holds its process id,
//! as a daemon that dies leaves its note behind.

use crate::slot::{CONTROL_SOCKET, PARKED_NOTE, control_beside};
use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

/// The longest line either side sends, with its newline. Every line here is far shorter.
pub const MOST_LINE_BYTES: usize = 256;

/// What the app asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Park,
    Unpark,
    Status,
}

impl Op {
    const ALL: [Self; 3] = [Self::Park, Self::Unpark, Self::Status];

    fn word(self) -> &'static str {
        match self {
            Self::Park => "park",
            Self::Unpark => "unpark",
            Self::Status => "status",
        }
    }

    /// The request, with its newline.
    pub fn line(self) -> String {
        format!("{{\"op\":\"{}\"}}\n", self.word())
    }

    /// Reads a request, without its newline. Space between the parts is allowed and nothing else.
    pub fn parse(line: &[u8]) -> Option<Self> {
        let packed = packed(line)?;
        Self::ALL.into_iter().find(|op| packed == format!("{{\"op\":\"{}\"}}", op.word()))
    }
}

/// What the daemon answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    pub parked: bool,
    /// Every queue with work on the card has reached its last fence.
    pub settled: bool,
}

impl State {
    fn word(parked: bool) -> &'static str {
        if parked { "parked" } else { "running" }
    }

    /// The answer, with its newline.
    pub fn line(self) -> String {
        format!("{{\"ok\":true,\"state\":\"{}\",\"settled\":{}}}\n", Self::word(self.parked), self.settled)
    }

    /// Reads an answer, without its newline. A refusal comes back as an error with its reason.
    pub fn parse(line: &[u8]) -> io::Result<Self> {
        let malformed = || io::Error::new(ErrorKind::InvalidData, "the daemon's answer makes no sense");
        let packed = packed(line).ok_or_else(malformed)?;
        if let Some(why) =
            packed.strip_prefix("{\"ok\":false,\"error\":\"").and_then(|rest| rest.strip_suffix("\"}"))
        {
            return Err(io::Error::other(format!("the daemon refused: {why}")));
        }
        let mut states = [false, true]
            .into_iter()
            .flat_map(|parked| [false, true].into_iter().map(move |settled| Self { parked, settled }));
        states.find(|state| state.line().trim_end() == packed).ok_or_else(malformed)
    }
}

/// A refusal, with its newline. `why` is one of the daemon's own words, with no quotes in it.
pub fn refusal(why: &str) -> String {
    format!("{{\"ok\":false,\"error\":\"{why}\"}}\n")
}

/// The line as text with the space between its parts taken out, if it is text. Space inside quotes
/// stays, so a word with space in it is no word here.
fn packed(line: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(line).ok()?;
    let mut quoted = false;
    let mut packed = String::with_capacity(text.len());
    for c in text.chars() {
        quoted ^= c == '"';
        if quoted || !c.is_ascii_whitespace() {
            packed.push(c);
        }
    }
    Some(packed)
}

/// Asks the daemon whose run folder this is, at the control folder beside it, and gives its answer,
/// waiting no longer than `patience` in all. A daemon that is busy on its one thread, as with a run on
/// the card it waits for, may not answer in that time.
pub fn ask(run_folder: &Path, op: Op, patience: Duration) -> io::Result<State> {
    let end = Instant::now() + patience;
    let left = || {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() { Err(io::Error::from(ErrorKind::TimedOut)) } else { Ok(left) }
    };
    let mut stream = UnixStream::connect(control_beside(run_folder).join(CONTROL_SOCKET))?;
    stream.set_write_timeout(Some(left()?))?;
    stream.write_all(op.line().as_bytes())?;
    let mut line = Vec::new();
    let mut chunk = [0; MOST_LINE_BYTES];
    loop {
        stream.set_read_timeout(Some(left()?))?;
        let read = match stream.read(&mut chunk) {
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::WouldBlock => return Err(ErrorKind::TimedOut.into()),
            Err(error) => return Err(error),
        };
        if read == 0 {
            return Err(io::Error::new(ErrorKind::UnexpectedEof, "the daemon closed without an answer"));
        }
        line.extend_from_slice(&chunk[..read]);
        if let Some(end) = line.iter().position(|&byte| byte == b'\n') {
            return State::parse(&line[..end]);
        }
        if line.len() >= MOST_LINE_BYTES {
            return Err(io::Error::new(ErrorKind::InvalidData, "the daemon's answer is too long"));
        }
    }
}

/// Leaves the note in the control folder beside `run_folder` while parked, with the process id of the
/// daemon that wrote it, or takes it away.
pub fn write_note(run_folder: &Path, parked: bool) -> io::Result<()> {
    let path = control_beside(run_folder).join(PARKED_NOTE);
    if parked {
        return fs::write(path, format!("{}\n", std::process::id()));
    }
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The process id in the note of the daemon whose run folder this is, if there is one. Whether that
/// daemon still runs is the reader's to see.
pub fn read_note(run_folder: &Path) -> Option<u32> {
    crate::note_file::read_capped(&control_beside(run_folder).join(PARKED_NOTE))?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_request_reads_back_and_space_between_parts_is_allowed() {
        for op in Op::ALL {
            let line = op.line();
            assert_eq!(Op::parse(line.trim_end().as_bytes()), Some(op), "{line}");
        }
        assert_eq!(Op::parse(b" { \"op\" : \"park\" } \r"), Some(Op::Park));
    }

    #[test]
    fn anything_else_is_no_request() {
        for line in [
            &b""[..],
            b"park",
            b"{\"op\":\"Park\"}",
            b"{\"op\":\"park\",\"more\":1}",
            b"{\"op\":\"pa rk\"}",
            b"{\"op\":\"park\"}{\"op\":\"park\"}",
            b"\xff\xfe",
        ] {
            assert_eq!(Op::parse(line), None, "{}", String::from_utf8_lossy(line));
        }
    }

    #[test]
    fn each_answer_reads_back() {
        for parked in [false, true] {
            for settled in [false, true] {
                let state = State { parked, settled };
                assert_eq!(State::parse(state.line().trim_end().as_bytes()).unwrap(), state);
            }
        }
        assert_eq!(
            State::parse(br#"{"ok":true,"state":"parked","settled":true}"#).unwrap(),
            State { parked: true, settled: true }
        );
    }

    #[test]
    fn a_refusal_is_an_error_with_its_reason() {
        let error = State::parse(refusal("too long").trim_end().as_bytes()).unwrap_err();
        assert!(error.to_string().contains("too long"), "{error}");
        assert_eq!(State::parse(b"{\"ok\":true}").unwrap_err().kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn the_note_is_there_only_while_parked() {
        let folder = std::env::temp_dir().join(format!("guesthouse-parked-note-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir_all(control_beside(&folder)).unwrap();
        write_note(&folder, false).unwrap();
        assert_eq!(read_note(&folder), None);
        write_note(&folder, true).unwrap();
        assert_eq!(read_note(&folder), Some(std::process::id()));
        assert!(!folder.join(PARKED_NOTE).exists(), "not in the run folder, which QEMU writes in");
        write_note(&folder, false).unwrap();
        assert_eq!(read_note(&folder), None);
        fs::remove_dir_all(control_beside(&folder)).unwrap();
        fs::remove_dir_all(folder).unwrap();
    }
}
