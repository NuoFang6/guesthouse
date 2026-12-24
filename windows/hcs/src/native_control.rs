//! A running machine asked through Guesthouse's own VMM, by the trait every host asks its own through
//! ([`VmmControl`]).
//!
//! The VMM's control pipe takes the JSON lines its socket does on Linux
//! (`shared/vmm/src/control/ops.rs`): `{"op":"status"}`, answered with `{"ok":true,...}` or
//! `{"ok":false,"error":"..."}`. Each question has a connection of its own, as the VMM lets go of one
//! that says nothing for a while. Nothing is asked before Windows names the VMM's process as the pipe's
//! server, and an answer has a time by which all of it must be there and a length it can't pass.

use crate::control::{Stop, VmmControl};
use crate::serial::{OpenError, SerialPort, Server};
use serde_json::{Value, json};
use std::io::{self, ErrorKind};
use std::time::{Duration, Instant};

#[cfg(test)]
mod tests;

const PATIENCE: Duration = Duration::from_secs(2);
/// `stop` waits for the guest's disks.
const STOP_PATIENCE: Duration = Duration::from_secs(30);
/// The longest answer, as on Linux.
const MOST_BYTES: usize = 64 * 1024;

pub struct NativeControl {
    pipe: String,
    /// The VMM's process, by its ID.
    process: u32,
}

impl NativeControl {
    /// `pipe` is its full name, and `process` the ID of the VMM's process.
    pub fn new(pipe: impl Into<String>, process: u32) -> Self {
        Self { pipe: pipe.into(), process }
    }

    /// Has the VMM do `operation`, which needs nothing else said.
    fn ask(&self, operation: &str) -> io::Result<Value> {
        self.exchange(&json!({"op": operation}), PATIENCE)
    }

    /// The answer to `request`. A refusal is an error with the VMM's words.
    fn exchange(&self, request: &Value, patience: Duration) -> io::Result<Value> {
        self.answer(request, patience).and_then(done)
    }

    /// The answer to `request`, be it a refusal.
    fn answer(&self, request: &Value, patience: Duration) -> io::Result<Value> {
        let end = Instant::now() + patience;
        let port = self.open(end)?;
        port.write_all_until(format!("{request}\n").as_bytes(), end)?;
        Ok(serde_json::from_slice(&line(&port, end)?)?)
    }

    fn open(&self, end: Instant) -> io::Result<SerialPort> {
        SerialPort::open_by(&self.pipe, &[Server::Process(self.process)], end).map_err(|error| match error {
            OpenError::Io(error) => error,
            other => io::Error::new(ErrorKind::PermissionDenied, other.to_string()),
        })
    }

    fn count(&self, name: &str) -> io::Result<Option<u64>> {
        Ok(self.ask("blockstats")?[name].as_u64())
    }
}

/// `answer`, if it says that the VMM did as asked.
fn done(answer: Value) -> io::Result<Value> {
    match answer["ok"].as_bool() {
        Some(true) => Ok(answer),
        Some(false) => {
            let why = answer["error"].as_str().unwrap_or("the VMM refused, and didn't say why");
            Err(io::Error::other(why.to_owned()))
        }
        None => Err(io::Error::new(ErrorKind::InvalidData, "the VMM's answer is neither yes nor no")),
    }
}

/// What comes before the first line end.
fn line(port: &SerialPort, end: Instant) -> io::Result<Vec<u8>> {
    let (mut line, mut piece) = (Vec::new(), [0; 4096]);
    loop {
        let read = port.read_until(&mut piece, end)?;
        if read == 0 {
            return Err(io::Error::new(ErrorKind::UnexpectedEof, "the VMM closed its pipe with no answer"));
        }
        let ends = piece[..read].iter().position(|byte| *byte == b'\n');
        line.extend_from_slice(&piece[..ends.unwrap_or(read)]);
        if line.len() > MOST_BYTES {
            return Err(io::Error::new(ErrorKind::InvalidData, "the VMM's answer is too long"));
        }
        if ends.is_some() {
            return Ok(line);
        }
    }
}

impl VmmControl for NativeControl {
    fn is_running(&self) -> io::Result<Option<bool>> {
        Ok(self.ask("status")?["running"].as_bool())
    }

    fn stop(&self) -> io::Result<Stop> {
        match self.answer(&json!({"op": "stop"}), STOP_PATIENCE) {
            Ok(answer) => {
                let held = answer["paused"] == true;
                match done(answer) {
                    Ok(_) => Ok(Stop::Held),
                    // A disk that couldn't be written out is a refusal, and leaves the guest held.
                    Err(error) if held => Ok(Stop::Unconfirmed(error)),
                    Err(error) => Err(error),
                }
            }
            // It was asked, and may be held all the same.
            Err(error) if error.kind() == ErrorKind::TimedOut => Ok(Stop::Unconfirmed(error)),
            Err(error) => Err(error),
        }
    }

    fn cont(&self) -> io::Result<()> {
        self.ask("cont").map(drop)
    }

    fn powerdown(&self) -> io::Result<()> {
        self.ask("powerdown").map(drop)
    }

    fn powerdown_by_force(&self) -> io::Result<()> {
        self.exchange(&json!({"op": "powerdown", "force": true}), PATIENCE).map(drop)
    }

    fn reset(&self) -> io::Result<()> {
        self.ask("reset").map(drop)
    }

    fn quit(&self) -> io::Result<()> {
        self.ask("quit").map(drop)
    }

    fn send_key(&self, qcode: &str) -> io::Result<()> {
        self.exchange(&json!({"op": "send_key", "qcode": qcode}), PATIENCE).map(drop)
    }

    fn last_key(&self) -> io::Result<Option<Duration>> {
        Ok(self.ask("status")?["last_key_ms"].as_u64().map(Duration::from_millis))
    }

    fn system_said(&self) -> io::Result<Option<bool>> {
        Ok(self.ask("status")?["system_said"].as_bool())
    }

    fn bytes_written(&self) -> io::Result<Option<u64>> {
        self.count("hd_wr_bytes")
    }

    fn disc_bytes_read(&self) -> io::Result<Option<u64>> {
        self.count("cd_rd_bytes")
    }
}
