// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Single-instance Unix domain socket coordinator for second-launch handoff.

use std::io::{BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use guesthouse_basics::capped_line::read_capped_line;

use crate::args::SecondLaunchAsk;

/// Guard holding the listening instance socket until the app exits.
pub struct InstanceGuard {
    socket_path: PathBuf,
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl SecondLaunchAsk {
    fn encode(&self) -> String {
        match self {
            Self::Focus => "focus".to_string(),
            Self::Start(id) => format!("start:{id}"),
            Self::ShutDown(id) => format!("shut_down:{id}"),
            Self::ForceOff(id) => format!("force_off:{id}"),
            Self::Osmose(machine, program) => format!("osmose:{machine}:{program}"),
            Self::Screen(id) => format!("screen:{id}"),
            Self::Import(path) => format!("import:{}", path.display()),
        }
    }

    /// Parses one encoded single-instance message line.
    pub fn decode(line: &str) -> Option<Self> {
        let trimmed = line.trim();
        if trimmed == "focus" {
            return Some(Self::Focus);
        }
        if let Some(rest) = trimmed.strip_prefix("start:") {
            return (!rest.is_empty()).then(|| Self::Start(rest.to_string()));
        }
        if let Some(rest) = trimmed.strip_prefix("shut_down:") {
            return (!rest.is_empty()).then(|| Self::ShutDown(rest.to_string()));
        }
        if let Some(rest) = trimmed.strip_prefix("force_off:") {
            return (!rest.is_empty()).then(|| Self::ForceOff(rest.to_string()));
        }
        if let Some(rest) = trimmed.strip_prefix("osmose:") {
            let (machine, program) = crate::args::osmose_ids(rest)?;
            return Some(Self::Osmose(machine, program));
        }
        if let Some(rest) = trimmed.strip_prefix("screen:") {
            return (!rest.is_empty()).then(|| Self::Screen(rest.to_string()));
        }
        if let Some(rest) = trimmed.strip_prefix("import:") {
            return (!rest.is_empty()).then(|| Self::Import(PathBuf::from(rest)));
        }
        None
    }
}

/// Returns the socket path `<support_dir>/Run/app.sock`.
pub fn socket_path(support_dir: &Path) -> PathBuf {
    support_dir.join("Run").join("app.sock")
}

/// Attempts to forward an ask to an already-running primary instance.
/// Returns `Ok(true)` if delivered to a live instance, `Ok(false)` if none is listening.
pub fn try_forward(support_dir: &Path, ask: &SecondLaunchAsk) -> Result<bool, String> {
    let sock = socket_path(support_dir);
    let Ok(mut stream) = UnixStream::connect(&sock) else {
        return Ok(false);
    };
    let line = format!("{}\n", ask.encode());
    stream.write_all(line.as_bytes()).map_err(|e| format!("failed to contact running instance: {e}"))?;
    let _ = stream.flush();
    Ok(true)
}

/// How long a second launch has to say what it wants. It writes its one line at once; a client
/// that connects and stays silent must not hold up the launches after it.
const ASK_WAIT: Duration = Duration::from_secs(2);

/// Claims the single-instance socket and spawns a reader thread forwarding asks to `tx`.
pub fn claim(support_dir: &Path, tx: Sender<SecondLaunchAsk>) -> Result<InstanceGuard, String> {
    claim_with(support_dir, tx, ASK_WAIT)
}

fn claim_with(
    support_dir: &Path,
    tx: Sender<SecondLaunchAsk>,
    wait: Duration,
) -> Result<InstanceGuard, String> {
    let sock = socket_path(support_dir);
    if let Some(parent) = sock.parent() {
        // The folder is what keeps the socket this user's: the app can be its first maker.
        guesthouse_core::store::make_private_folder(parent)
            .map_err(|e| format!("create Run directory failed: {e}"))?;
    }
    if sock.exists() {
        if UnixStream::connect(&sock).is_ok() {
            return Err("another Guesthouse instance is already listening".to_string());
        }
        let _ = std::fs::remove_file(&sock);
    }
    let listener =
        UnixListener::bind(&sock).map_err(|e| format!("bind single-instance socket failed: {e}"))?;
    // An ask starts, stops or imports a machine. A second launch has written its line and gone
    // before it is read, and macOS then no longer says who it was, so the modes keep others out.
    std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("close single-instance socket failed: {e}"))?;
    thread::Builder::new()
        .name("instance-listener".into())
        .spawn(move || {
            for conn in listener.incoming().flatten() {
                // A second launch that has gone already makes macOS refuse the option, and its
                // line is there to read without waiting.
                let _ = conn.set_read_timeout(Some(wait));
                let mut reader = BufReader::new(conn);
                if let Ok(Some(line)) = read_capped_line(&mut reader, 64 * 1024)
                    && let Some(ask) = SecondLaunchAsk::decode(&line)
                {
                    let _ = tx.send(ask);
                }
            }
        })
        .map_err(|e| format!("spawn instance listener failed: {e}"))?;
    Ok(InstanceGuard { socket_path: sock })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn a_silent_client_does_not_hold_up_the_next_ask_and_the_folder_is_private() {
        let support = tempfile::tempdir_in("/tmp").unwrap();
        let (tx, asks) = mpsc::channel();
        let _guard = claim_with(support.path(), tx, Duration::from_millis(100)).unwrap();
        let run = support.path().join("Run");
        assert_eq!(std::fs::metadata(&run).unwrap().permissions().mode() & 0o777, 0o700);
        let socket = std::fs::metadata(socket_path(support.path())).unwrap();
        assert_eq!(socket.permissions().mode() & 0o777, 0o600);

        let _silent = UnixStream::connect(socket_path(support.path())).unwrap();
        // As a second launch does: one line, then gone before the first client's wait is over.
        assert!(try_forward(support.path(), &SecondLaunchAsk::Start("fedora".into())).unwrap());
        let ask = asks.recv_timeout(Duration::from_secs(5)).expect("the ask behind the silent client");
        assert!(matches!(ask, SecondLaunchAsk::Start(id) if id == "fedora"));
    }
}
