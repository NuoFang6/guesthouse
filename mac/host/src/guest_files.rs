// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Drag-and-drop file transfer over the guest agent (`run_dir/agent.sock`), with a multi-GB/s
//! Kosm-Bus BAR 4 shared-memory fast-path (`run_dir/kosm-stream.shm`, Ch 2 RX ring) when
//! advertised by the guest (`drop_shm: 1`), and automatic fallback to binary framing
//! (`drop_bin: 1`), base64 streaming (`drop_stream: 1`), and legacy per-chunk RPC.

pub mod bundle;
mod shm;
#[cfg(test)]
mod tests;

use crate::guest_channel::{self, RPC_TIMEOUT};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use shm::{DropShmChannel, transfer_files_shm};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub const MAX_FILES: usize = 100;
pub const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
pub const CHUNK_RAW_BYTES: usize = 48 * 1024;
const STREAM_CHUNK_BYTES: usize = 192 * 1024;
const BIN_CHUNK_BYTES: usize = 256 * 1024;
const DROP_TIMEOUT: Duration = Duration::from_secs(60);

/// Run-dir files for the Kosm-Bus BAR 4 stream service (12 MiB slice).
pub const KOSM_STREAM_SHM_FILE: &str = "kosm-stream.shm";
pub const KOSM_STREAM_WAKE_FILE: &str = "kosm-stream.wake";
pub const KOSM_DROP_SPACE_WAKE_FILE: &str = "kosm-drop-space.wake";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TransferReport {
    pub sent: Vec<String>,
    pub bytes: u64,
}

#[derive(Debug)]
struct Entry {
    source: PathBuf,
    guest_name: String,
    bytes: u64,
}

static NEXT_TRANSFER_ID: AtomicU64 = AtomicU64::new(1);

/// Validates a leaf filename for safe placement on a guest Desktop (Windows or Linux).
pub fn safe_guest_filename(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err("Dropped file has an empty or invalid name.".to_owned());
    }
    if trimmed.len() > 200 {
        return Err(format!("Filename is too long for the guest Desktop: {trimmed}"));
    }
    if trimmed.ends_with(['.', ' ']) {
        return Err(format!("Invalid filename for guest Desktop: {trimmed}"));
    }
    for ch in trimmed.chars() {
        if ch.is_control() || matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            return Err(format!("Filename contains unsupported character '{ch}': {trimmed}"));
        }
    }
    Ok(trimmed.to_owned())
}

fn dedup_guest_name(base: &str, used_lower: &mut HashSet<String>) -> String {
    if used_lower.insert(base.to_ascii_lowercase()) {
        return base.to_owned();
    }
    let (stem, ext) = match base.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, Some(e)),
        _ => (base, None),
    };
    for idx in 2.. {
        let candidate = match ext {
            Some(e) => format!("{stem} ({idx}).{e}"),
            None => format!("{stem} ({idx})"),
        };
        if used_lower.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    unreachable!()
}

fn walk_path(
    path: &Path,
    used_names: &mut HashSet<String>,
    total_bytes: &mut u64,
    out: &mut Vec<Entry>,
) -> Result<(), String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("Cannot inspect {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("Symlinks cannot be transferred for safety: {}", path.display()));
    }
    if meta.is_dir() {
        let mut children: Vec<PathBuf> = fs::read_dir(path)
            .map_err(|e| format!("Cannot open folder {}: {e}", path.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Cannot read folder {}: {e}", path.display()))?
            .into_iter()
            .map(|e| e.path())
            .collect();
        children.sort();
        for child in children {
            walk_path(&child, used_names, total_bytes, out)?;
        }
        return Ok(());
    }
    if !meta.is_file() {
        return Err(format!("Only regular files or folders can be dropped: {}", path.display()));
    }
    if out.len() >= MAX_FILES {
        return Err(format!("Too many files dropped at once (limit is {MAX_FILES})."));
    }
    let size = meta.len();
    *total_bytes = total_bytes.checked_add(size).ok_or_else(|| "Total dropped size overflows.".to_owned())?;
    if *total_bytes > MAX_TOTAL_BYTES {
        return Err(format!(
            "Dropped files exceed the {} MiB per-drop limit.",
            MAX_TOTAL_BYTES / (1024 * 1024)
        ));
    }
    let raw_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("Unsupported filename encoding: {}", path.display()))?;
    let safe = safe_guest_filename(raw_name)?;
    let guest_name = dedup_guest_name(&safe, used_names);
    out.push(Entry { source: path.to_path_buf(), guest_name, bytes: size });
    Ok(())
}

fn collect_entries(paths: &[PathBuf]) -> Result<Vec<Entry>, String> {
    if paths.is_empty() {
        return Err("No files were dropped.".to_owned());
    }
    let mut out = Vec::new();
    let mut used_names = HashSet::new();
    let mut total_bytes = 0u64;
    for path in paths {
        walk_path(path, &mut used_names, &mut total_bytes, &mut out)?;
    }
    if out.is_empty() {
        return Err("The dropped folder contains no files to send.".to_owned());
    }
    Ok(out)
}

/// Sends `paths` onto the guest's Desktop over `socket`.
pub fn send_files(socket: &Path, paths: &[PathBuf]) -> Result<TransferReport, String> {
    send_files_while(socket, paths, || true)
}

/// The viewer can lose focus or revoke a drop between any two agent requests.
pub fn send_files_while(
    socket: &Path,
    paths: &[PathBuf],
    allowed: impl Fn() -> bool,
) -> Result<TransferReport, String> {
    let check = || allowed().then_some(()).ok_or_else(|| "File transfer cancelled".to_owned());
    check()?;
    let entries = collect_entries(paths)?;
    let mut connection = guest_channel::connect(socket, RPC_TIMEOUT)?;
    let hello = guest_channel::exchange(&mut connection, &json!({ "op": "hello" }))?;
    if hello["drop_shm"].as_u64() == Some(1)
        && let Some(run_dir) = socket.parent()
        && let Some(mut shm) = DropShmChannel::try_open(run_dir)
    {
        connection
            .get_ref()
            .set_read_timeout(Some(DROP_TIMEOUT))
            .map_err(|e| format!("Could not set the guest transfer timeout: {e}"))?;
        let _ = connection.get_ref().set_write_timeout(Some(DROP_TIMEOUT));
        return transfer_files_shm(entries, &mut connection, &mut shm, check);
    }
    if hello["drop_bin"].as_u64() == Some(1) {
        connection
            .get_ref()
            .set_read_timeout(Some(DROP_TIMEOUT))
            .map_err(|e| format!("Could not set the guest transfer timeout: {e}"))?;
        let _ = connection.get_ref().set_write_timeout(Some(DROP_TIMEOUT));
        return transfer_files_binary(entries, &mut connection, check);
    }
    if hello["drop_stream"].as_u64() == Some(1) {
        connection
            .get_ref()
            .set_read_timeout(Some(DROP_TIMEOUT))
            .map_err(|e| format!("Could not set the guest transfer timeout: {e}"))?;
        return transfer_files(entries, true, |request, _| {
            check()?;
            guest_channel::exchange(&mut connection, request)
        });
    }

    drop(connection);
    transfer_files(entries, false, |request, timeout| {
        check()?;
        guest_channel::call(socket, request, timeout)
    })
}

fn transfer_files_binary(
    entries: Vec<Entry>,
    connection: &mut BufReader<UnixStream>,
    check: impl Fn() -> Result<(), String>,
) -> Result<TransferReport, String> {
    let mut sent = Vec::with_capacity(entries.len());
    let mut total_sent = 0u64;
    let mut frame = vec![0u8; 4 + BIN_CHUNK_BYTES];

    for entry in entries {
        check()?;
        let mut file =
            File::open(&entry.source).map_err(|e| format!("Cannot read {}: {e}", entry.source.display()))?;
        let tid = format!("drop-{}-{}", std::process::id(), NEXT_TRANSFER_ID.fetch_add(1, Ordering::Relaxed));
        let begin = json!({
            "op": "drop_begin",
            "id": tid,
            "name": entry.guest_name,
            "bytes": entry.bytes,
            "drop_bin": 1,
        });
        guest_channel::exchange(connection, &begin)?;

        let mut remaining = entry.bytes;
        let mut hasher = Sha256::new();
        while remaining != 0 {
            if let Err(err) = check() {
                let _ = connection.get_mut().write_all(&0u32.to_le_bytes());
                let _ = connection.get_mut().flush();
                return Err(err);
            }
            let n = remaining.min(BIN_CHUNK_BYTES as u64) as usize;
            let payload = &mut frame[4..4 + n];
            if let Err(e) = file.read_exact(payload) {
                let _ = connection.get_mut().write_all(&0u32.to_le_bytes());
                let _ = connection.get_mut().flush();
                return Err(format!("Failed reading {}: {e}", entry.source.display()));
            }
            hasher.update(&*payload);
            frame[..4].copy_from_slice(&(n as u32).to_le_bytes());
            connection
                .get_mut()
                .write_all(&frame[..4 + n])
                .map_err(|e| format!("Could not send dropped file chunk to guest agent: {e}"))?;
            remaining -= n as u64;
        }
        let mut extra = [0u8; 1];
        match file.read(&mut extra) {
            Ok(0) => {}
            Ok(_) => {
                let _ = connection.get_mut().write_all(&0u32.to_le_bytes());
                let _ = connection.get_mut().flush();
                return Err(format!("Dropped file grew while being sent: {}", entry.source.display()));
            }
            Err(e) => {
                let _ = connection.get_mut().write_all(&0u32.to_le_bytes());
                let _ = connection.get_mut().flush();
                return Err(format!("Failed reading {}: {e}", entry.source.display()));
            }
        }
        connection
            .get_mut()
            .write_all(&0u32.to_le_bytes())
            .map_err(|e| format!("Could not terminate binary file transfer: {e}"))?;

        let checksum: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let end = json!({ "op": "drop_end", "id": tid, "sha256": checksum });
        let reply = guest_channel::exchange(connection, &end)?;
        sent.push(reply["name"].as_str().map(str::to_owned).unwrap_or(entry.guest_name));
        total_sent += entry.bytes;
    }

    Ok(TransferReport { sent, bytes: total_sent })
}

fn transfer_files(
    entries: Vec<Entry>,
    stream: bool,
    mut exchange: impl FnMut(&Value, Duration) -> Result<Value, String>,
) -> Result<TransferReport, String> {
    let mut sent = Vec::with_capacity(entries.len());
    let mut total_sent = 0u64;
    let mut buf = vec![0u8; if stream { STREAM_CHUNK_BYTES } else { CHUNK_RAW_BYTES }];

    for entry in entries {
        let mut file =
            File::open(&entry.source).map_err(|e| format!("Cannot read {}: {e}", entry.source.display()))?;
        let tid = format!("drop-{}-{}", std::process::id(), NEXT_TRANSFER_ID.fetch_add(1, Ordering::Relaxed));
        let mut begin = json!({ "op": "drop_begin", "id": tid, "name": entry.guest_name });
        if stream {
            begin["bytes"] = json!(entry.bytes);
        }
        exchange(&begin, RPC_TIMEOUT)?;

        let mut remaining = entry.bytes;
        let mut hasher = Sha256::new();
        while remaining != 0 {
            let n = remaining.min(buf.len() as u64) as usize;
            let chunk = &mut buf[..n];
            file.read_exact(chunk).map_err(|e| format!("Failed reading {}: {e}", entry.source.display()))?;
            if stream {
                hasher.update(&*chunk);
            }
            exchange(&json!({ "op": "drop_chunk", "id": tid, "data": encode_base64(chunk) }), DROP_TIMEOUT)?;
            remaining -= n as u64;
        }
        if file.read(&mut buf[..1]).map_err(|e| format!("Failed reading {}: {e}", entry.source.display()))?
            != 0
        {
            return Err(format!("Dropped file grew while being sent: {}", entry.source.display()));
        }
        let mut end = json!({ "op": "drop_end", "id": tid });
        if stream {
            let checksum: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
            end["sha256"] = json!(checksum);
        }
        let reply = exchange(&end, DROP_TIMEOUT)?;
        sent.push(reply["name"].as_str().map(str::to_owned).unwrap_or(entry.guest_name));
        total_sent += entry.bytes;
    }

    Ok(TransferReport { sent, bytes: total_sent })
}

pub(crate) fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((triple >> 6) & 0x3f) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(triple & 0x3f) as usize] as char } else { '=' });
    }
    out
}
