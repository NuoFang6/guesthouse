// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! The agent's own use of a machine's QMP socket: one short conversation at a time. QEMU takes
//! one client per socket, so the agent never holds the connection; it comes, asks and leaves.

use crate::link::{CAPABILITIES, HANDSHAKE_TIMEOUT, WRITE_TIMEOUT, connect_long, read_line, refused};
use serde_json::{Value, json};
use std::io::{self, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

/// A stop drains outstanding disk I/O. Only its reply needs longer than the handshake.
const STOP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub enum Stop {
    Held,
    /// The command reached the socket but we could not establish whether QEMU stopped.
    Unconfirmed(io::Error),
}

/// Never retry a lost stop reply blindly. A subsequent status request runs after QEMU
/// finishes draining its disks, even if the original client has already disconnected.
pub(crate) fn stop(socket: &Path) -> io::Result<Stop> {
    let session = Session::open(socket)?;
    session.stream.set_read_timeout(Some(STOP_TIMEOUT))?;
    match session.stop()? {
        Stop::Held => Ok(Stop::Held),
        Stop::Unconfirmed(error) => {
            match call(socket, "query-status", None).ok().and_then(|v| v["running"].as_bool()) {
                Some(false) => Ok(Stop::Held),
                Some(true) => Err(error),
                None => Ok(Stop::Unconfirmed(error)),
            }
        }
    }
}

/// Connects, does the handshake, and runs `command` (a QMP command name such as
/// `system_powerdown`) if there is one. With `None` it only proves the socket answers.
pub fn talk(socket: &Path, command: Option<&str>) -> io::Result<()> {
    exchange(socket, command.map(|name| json!({ "execute": name }))).map(|_| ())
}

/// Presses and lets go of the key `qcode` names (`spc` for the space bar) in the guest, as QMP's
/// `send-key`: what a person at the keyboard would do, before any guest software runs.
pub fn send_key(socket: &Path, qcode: &str) -> io::Result<()> {
    let keys =
        json!({ "execute": "send-key", "arguments": { "keys": [{ "type": "qcode", "data": qcode }] } });
    exchange(socket, Some(keys)).map(|_| ())
}

/// Runs a QMP `command` with optional JSON `arguments` and returns its `return` value.
pub fn call(socket: &Path, command: &str, arguments: Option<Value>) -> io::Result<Value> {
    let req = match arguments {
        Some(args) => json!({ "execute": command, "arguments": args }),
        None => json!({ "execute": command }),
    };
    Ok(exchange(socket, Some(req))?.unwrap_or(Value::Null))
}

/// The bytes the machine has written to its drive `hd`, from `query-blockstats`: none when QEMU
/// does not say.
pub fn bytes_written(socket: &Path) -> io::Result<Option<u64>> {
    let stats = exchange(socket, Some(json!({ "execute": "query-blockstats" })))?;
    Ok(stats.and_then(|value| drive_bytes(&value, "hd", "wr_bytes")))
}

/// The bytes the machine has read from its installer disc, the drive `cd`, from
/// `query-blockstats`: none when QEMU does not say.
pub fn disc_bytes_read(socket: &Path) -> io::Result<Option<u64>> {
    let stats = exchange(socket, Some(json!({ "execute": "query-blockstats" })))?;
    Ok(stats.and_then(|value| drive_bytes(&value, "cd", "rd_bytes")))
}

/// The count `field` (`wr_bytes`, `rd_bytes`) of the drive called `device` in a
/// `query-blockstats` answer.
fn drive_bytes(stats: &Value, device: &str, field: &str) -> Option<u64> {
    stats
        .as_array()?
        .iter()
        .find(|entry| entry.get("device").and_then(Value::as_str) == Some(device))?
        .get("stats")?
        .get(field)?
        .as_u64()
}

/// A conversation kept open for several requests in turn: for input that must reach the guest as
/// separate calls, where a new connection for each would find QEMU not yet listening again (a
/// for example a pointer click as three calls). Dropped, it leaves.
pub struct Session {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
}

impl Session {
    /// Connects and does the greeting and the capabilities.
    pub fn open(socket: &Path) -> io::Result<Self> {
        let stream = connect_long(socket)?;
        stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
        stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
        let mut reader = BufReader::new(stream.try_clone()?);
        if !read_line(&mut reader)?.contains("\"QMP\"") {
            return Err(refused("no QMP greeting"));
        }
        (&stream).write_all(CAPABILITIES.as_bytes())?;
        answer(&mut reader)?;
        Ok(Self { stream, reader })
    }

    /// Distinguish a refused stop from a lost reply. During sleep preparation
    /// the caller has a single short session and must defer recovery until wake.
    pub(crate) fn stop(mut self) -> io::Result<Stop> {
        self.stream.write_all(b"{\"execute\":\"stop\"}\r\n")?;
        match response(&mut self.reader) {
            Ok(line) => parse_answer(&line).map(|_| Stop::Held),
            Err(error) => Ok(Stop::Unconfirmed(error)),
        }
    }

    /// Runs `command` with optional `arguments` and returns its `return` value.
    pub fn call(&mut self, command: &str, arguments: Option<Value>) -> io::Result<Value> {
        let request = match arguments {
            Some(args) => json!({ "execute": command, "arguments": args }),
            None => json!({ "execute": command }),
        };
        self.send(&request)
    }

    fn send(&mut self, request: &Value) -> io::Result<Value> {
        (&self.stream).write_all(format!("{request}\r\n").as_bytes())?;
        answer(&mut self.reader)
    }
}

/// A distinct refusal the app can offer to override on a second click.
pub const DISC_LOCKED: &str = "The guest has locked the disc. Unmount it in the guest or choose Force Eject.";

impl Session {
    /// Fedora's optical driver polls for the eject button every two seconds.
    /// A successful QMP reply only means the request reached the drive.
    pub(crate) fn ask_guest_to_eject(&mut self) -> Result<(), String> {
        self.call("blockdev-open-tray", Some(json!({"id":"disc", "force":false}))).map_err(disc_error)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let blocks = self.call("query-block", None).map_err(disc_error)?;
            let drive = disc_drive(&blocks)?.ok_or("The live disc drive is missing.")?;
            if drive["tray_open"] == true {
                return self
                    .call("blockdev-remove-medium", Some(json!({"id":"disc"})))
                    .map(|_| ())
                    .map_err(disc_error);
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return Err(DISC_LOCKED.into());
            };
            std::thread::sleep(left.min(Duration::from_millis(100)));
        }
    }

    /// A USB mass-storage bridge is invisible on hotplug until its CD is ready. Keep the
    /// drive after eject so the guest receives a media change and can lock its tray.
    pub(crate) fn change_disc(&mut self, path: Option<&str>, force: bool) -> Result<(), String> {
        let blocks = self.call("query-block", None).map_err(disc_error)?;
        let drive = disc_drive(&blocks)?;
        if !force && drive.is_some_and(|block| block["locked"] == true) {
            return Err(DISC_LOCKED.into());
        }
        let Some(path) = path else {
            if drive.is_none() {
                return Err("The live disc drive is missing.".into());
            }
            return self
                .call("eject", Some(json!({"id":"disc", "force":force})))
                .map(|_| ())
                .map_err(disc_error);
        };
        let medium = json!({"id":"disc", "filename":path, "format":"raw", "read-only-mode":"read-only"});
        if drive.is_some() {
            return self.call("blockdev-change-medium", Some(medium)).map(|_| ()).map_err(disc_error);
        }
        self.call("device_add", Some(json!({"driver":"usb-bot", "bus":"xhci.0", "id":"disc-usb"})))
            .map_err(disc_error)?;
        let result = (|| {
            self.call(
                "device_add",
                Some(json!({
                    "driver":"scsi-cd", "bus":"disc-usb.0", "id":"disc", "lun":0
                })),
            )?;
            self.call("blockdev-change-medium", Some(medium))?;
            self.call(
                "qom-set",
                Some(json!({
                    "path":"/machine/peripheral/disc-usb", "property":"attached", "value":true
                })),
            )?;
            Ok(())
        })();
        if result.is_err() {
            let _ = self.call("device_del", Some(json!({"id":"disc-usb"})));
        }
        result.map_err(disc_error)
    }
}

fn disc_drive(blocks: &Value) -> Result<Option<&Value>, String> {
    let drives = blocks.as_array().ok_or("QEMU did not list its drives.")?;
    Ok(drives.iter().find(|block| block["qdev"] == "disc"))
}

fn disc_error(error: io::Error) -> String {
    let detail = error.to_string();
    let answer = serde_json::from_str::<Value>(&detail).unwrap_or_default();
    let why = answer["error"]["desc"].as_str().unwrap_or(&detail);
    if why.contains("is locked and force") {
        DISC_LOCKED.into()
    } else {
        format!("Cannot change the disc: {why}")
    }
}

/// One conversation: the greeting, the capabilities, and the one `request` if there is one;
/// the `return` it is answered with comes back.
fn exchange(socket: &Path, request: Option<Value>) -> io::Result<Option<Value>> {
    let mut session = Session::open(socket)?;
    let Some(request) = request else {
        return Ok(None);
    };
    let quitting = request["execute"] == "quit";
    // `quit` may close the socket before it answers, which is as good as an answer.
    match session.send(&request) {
        Err(error) if quitting && error.kind() == io::ErrorKind::ConnectionRefused => Ok(None),
        other => other.map(Some),
    }
}

/// Reads until QEMU's `return` or `error`, skipping the events it sends meanwhile.
fn answer(reader: &mut impl io::BufRead) -> io::Result<Value> {
    parse_answer(&response(reader)?)
}

fn response(reader: &mut impl io::BufRead) -> io::Result<String> {
    loop {
        let line = read_line(reader)?;
        if line.contains("\"return\"") || line.contains("\"error\"") {
            return Ok(line);
        }
    }
}

fn parse_answer(line: &str) -> io::Result<Value> {
    if line.contains("\"return\"") {
        let value: Value = serde_json::from_str(line).unwrap_or(Value::Null);
        Ok(value.get("return").cloned().unwrap_or(Value::Null))
    } else {
        Err(refused(line.trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Write};
    use std::os::unix::net::UnixListener;
    use std::thread;

    /// A QMP server that answers the one request it is sent with `reply`, and hands back what it
    /// was asked.
    fn serve(name: &str, reply: &'static str) -> (std::path::PathBuf, thread::JoinHandle<String>) {
        let socket = std::env::temp_dir().join(format!("gh-ctl-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            writeln!(writer, r#"{{"QMP": {{"version": {{}}, "capabilities": []}}}}"#).unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            writeln!(writer, r#"{{"return": {{}}}}"#).unwrap();
            line.clear();
            reader.read_line(&mut line).unwrap();
            writeln!(writer, "{reply}").unwrap();
            line
        });
        (socket, handle)
    }

    #[test]
    fn a_key_goes_as_send_key_with_its_qcode() {
        let (socket, asked) = serve("key", r#"{"return": {}}"#);
        send_key(&socket, "spc").unwrap();
        let request: Value = serde_json::from_str(&asked.join().unwrap()).unwrap();
        assert_eq!(request["execute"], "send-key");
        assert_eq!(request["arguments"]["keys"][0], json!({"type": "qcode", "data": "spc"}));
        let _ = std::fs::remove_file(socket);
    }

    #[test]
    fn what_the_disk_has_written_is_read_from_the_block_statistics() {
        let reply = r#"{"return": [{"device": "other", "stats": {"wr_bytes": 5}}, {"device": "hd", "stats": {"wr_bytes": 1457000000}}]}"#;
        let (socket, asked) = serve("stats", reply);
        assert_eq!(bytes_written(&socket).unwrap(), Some(1_457_000_000));
        assert!(asked.join().unwrap().contains("query-blockstats"));
        let _ = std::fs::remove_file(socket);
        assert_eq!(drive_bytes(&json!([]), "hd", "wr_bytes"), None);
    }

    #[test]
    fn what_the_installer_disc_has_read_is_the_cd_drives_rd_bytes() {
        let reply = r#"{"return": [{"device": "cd-sata", "stats": {"rd_bytes": 7}}, {"device": "cd", "stats": {"rd_bytes": 642500000, "wr_bytes": 0}}]}"#;
        let (socket, asked) = serve("disc", reply);
        assert_eq!(disc_bytes_read(&socket).unwrap(), Some(642_500_000));
        assert!(asked.join().unwrap().contains("query-blockstats"));
        let _ = std::fs::remove_file(socket);
    }
}
