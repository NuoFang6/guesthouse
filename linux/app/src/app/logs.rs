//! Reads the tail of a machine's actual QEMU and Guesthouse daemon logs for the Overview
//! Activity Log (#997). Reads safely without following symlinks and caps per-file bytes so the
//! 1-second refresh loop stays fast.

use guesthouse_app_core::context::Context;
use guesthouse_app_core::daemon;
use guesthouse_app_core::kept_logs;
use guesthouse_app_core::machine::Machine;
use guesthouse_app_core::run_files::{open_run_file, run_of};
use guesthouse_app_core::slots;
use guesthouse_app_core::tasks::Status;
use guesthouse_app_core::vm_args;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const TAIL_BYTES: u64 = 16 * 1024;
const MAX_LINES: usize = 120;

/// Returns recent tagged lines from this machine's QEMU and Guesthouse daemon logs: from its
/// live run folder while active (or still in its slot), otherwise from its kept-runs folder.
pub fn tail_for_machine(context: &Context, machine: &Machine, status: &Status) -> Vec<String> {
    let live_folder = status
        .slot
        .map(|slot| context.run_folder(Some(slots::number(slot))))
        .filter(|folder| run_of(folder, &machine.id).is_some());
    let folder = live_folder.unwrap_or_else(|| kept_logs::kept_folder(context, &machine.id));
    if !folder.is_dir() {
        return Vec::new();
    }

    let sources = [("qemu", "qemu.log"), ("qemu", vm_args::OUTPUT_FILE), ("daemon", daemon::OUTPUT_FILE)];
    let mut out = Vec::new();
    for (tag, name) in sources {
        let path = folder.join(name);
        if let Some(chunk) = read_tail(&path) {
            for line in chunk.lines().map(str::trim).filter(|l| !l.is_empty()) {
                out.push(format!("[{tag}] {}", guesthouse_basics::text::shown(line, true)));
            }
        }
    }
    if out.len() > MAX_LINES {
        out.drain(..out.len() - MAX_LINES);
    }
    out
}

fn read_tail(path: &Path) -> Option<String> {
    let mut file = open_run_file(path).ok()?;
    let size = file.metadata().ok()?.len();
    if size == 0 {
        return None;
    }
    let start = size.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let trimmed = if start > 0 { text.find('\n').map_or("", |idx| &text[idx + 1..]) } else { text.as_ref() };
    Some(trimmed.to_owned())
}
