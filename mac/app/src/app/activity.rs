// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! The Activity Log on a machine's Overview (#997): the last lines of what was written about the
//! machine, the agent's lines for it from `Run/agent.log` and the VMM's own from
//! `Run/<id>/vmm.log` (native `guesthouse-vmm`) or `Run/<id>/qemu.log`, beside the graphics
//! process's `host.out` and the screen's `screen.log`, which the card's Show in Finder reaches.
//!
//! Cheap on purpose: only the shown machine's files are read, only while its Overview is shown,
//! only the end of each (a bounded number of bytes, never the whole file), and only again when a
//! file's length or time changed; otherwise it is a `stat` per file. Nothing here runs by itself:
//! it is read when the window's model is built, which happens on the app's own events.

use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// How much of the end of QEMU's log is read.
pub const QEMU_TAIL_BYTES: u64 = 16 * 1024;
/// How much of the end of the agent's log is read; its lines are about every machine.
pub const AGENT_TAIL_BYTES: u64 = 64 * 1024;
/// How many of QEMU's last lines are shown.
pub const QEMU_LINES: usize = 40;
/// How many of the agent's last lines for the machine are shown.
pub const AGENT_LINES: usize = 20;
/// A line longer than this is cut, so one runaway line does not fill the card.
const LINE_CHARS: usize = 300;

/// What was read of one file, and how it stood then.
struct Tail {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    text: String,
}

/// The ends of the files last shown, each kept until its file changes.
#[derive(Default)]
pub struct ActivityTails {
    kept: RefCell<Vec<Tail>>,
    /// How many times a file was read, for a test to count.
    reads: Cell<usize>,
}

/// Picks the active VM log file in `run_dir` and its Activity Log prefix (`"VMM"` or `"QEMU"`).
/// Prefers `vmm.log` when `vmm.backend` names `guesthouse-vmm` or when `vmm.log` exists,
/// falling back to `qemu.log` when `vmm.backend` says `qemu` or only `qemu.log` exists.
pub fn vm_log_path(run_dir: &Path) -> (PathBuf, &'static str) {
    let vmm_log = run_dir.join(guesthouse_core::vmm::NATIVE_LOG_FILE);
    let qemu_log = run_dir.join(guesthouse_core::vmm::QEMU_LOG_FILE);
    if let Ok(marker) = std::fs::read_to_string(run_dir.join(guesthouse_core::vmm::BACKEND_MARKER_FILE)) {
        match marker.trim().to_ascii_lowercase().as_str() {
            "guesthouse-vmm" | "native" => return (vmm_log, "VMM"),
            "qemu" => {
                if qemu_log.is_file() || !vmm_log.is_file() {
                    return (qemu_log, "QEMU");
                }
                return (vmm_log, "VMM");
            }
            _ => {}
        }
    }
    if vmm_log.is_file() { (vmm_log, "VMM") } else { (qemu_log, "QEMU") }
}

/// Picks the file to reveal in Finder for a machine's run folder: the active VM log (`vmm.log` or
/// `qemu.log`) when present, otherwise `run_dir` itself.
pub fn reveal_vm_log_path(run_dir: &Path) -> PathBuf {
    let (primary, _) = vm_log_path(run_dir);
    if primary.is_file() {
        return primary;
    }
    for name in [guesthouse_core::vmm::NATIVE_LOG_FILE, guesthouse_core::vmm::QEMU_LOG_FILE] {
        let candidate = run_dir.join(name);
        if candidate.is_file() {
            return candidate;
        }
    }
    run_dir.to_path_buf()
}

impl ActivityTails {
    /// The Activity Log's lines for machine `id`: the agent's lines for it, then the VMM's.
    pub fn lines(&self, support: &Path, run_dir: &Path, id: &str) -> Vec<String> {
        let agent_log = guesthouse_core::agent_log::path(support);
        let (vm_log, vm_label) = vm_log_path(run_dir);
        let agent = self.tail(&agent_log, AGENT_TAIL_BYTES);
        let vm = self.tail(&vm_log, QEMU_TAIL_BYTES);
        // Only the two files shown now are kept.
        self.kept.borrow_mut().retain(|tail| tail.path == agent_log || tail.path == vm_log);

        let mut out = Vec::new();
        if let Some(text) = agent {
            out.extend(last(agent_lines(&text, id), AGENT_LINES).map(|line| format!("Agent: {line}")));
        }
        if let Some(text) = vm {
            let lines = text.lines().map(str::trim_end).filter(|line| !line.trim().is_empty());
            out.extend(last(lines, QEMU_LINES).map(|line| format!("{vm_label}: {}", cut(line))));
        }
        out
    }

    /// How many times a file was read since this was made.
    pub fn reads(&self) -> usize {
        self.reads.get()
    }

    /// The end of `path`, at most `bytes` of it, from what was kept while the file has the same
    /// length and time. None when there is no such file.
    fn tail(&self, path: &Path, bytes: u64) -> Option<String> {
        let meta = std::fs::metadata(path).ok()?;
        let (len, modified) = (meta.len(), meta.modified().ok());
        if let Some(kept) = self.kept.borrow().iter().find(|tail| tail.path == path)
            && kept.len == len
            && kept.modified == modified
        {
            return Some(kept.text.clone());
        }
        let text = read_end(path, len, bytes).ok()?;
        self.reads.set(self.reads.get() + 1);
        let mut kept = self.kept.borrow_mut();
        kept.retain(|tail| tail.path != path);
        kept.push(Tail { path: path.to_path_buf(), len, modified, text: text.clone() });
        Some(text)
    }
}

/// The last `bytes` of a file `len` long, starting at a whole line when it does not start at the
/// beginning.
fn read_end(path: &Path, len: u64, bytes: u64) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let from = len.saturating_sub(bytes);
    file.seek(SeekFrom::Start(from))?;
    let mut raw = Vec::with_capacity(bytes.min(len) as usize);
    file.take(bytes).read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    Ok(match text.find('\n') {
        Some(end) if from > 0 => text[end + 1..].to_owned(),
        _ => text.into_owned(),
    })
}

/// The agent's lines about machine `id`, without the words that say so.
fn agent_lines<'a>(text: &'a str, id: &str) -> impl Iterator<Item = &'a str> {
    let prefix = format!("guesthouse-agent: {id}: ");
    text.lines().filter_map(move |line| line.strip_prefix(prefix.as_str())).map(cut)
}

/// The last `n` of `lines`.
fn last<'a>(lines: impl Iterator<Item = &'a str>, n: usize) -> impl Iterator<Item = &'a str> {
    let all: Vec<&str> = lines.collect();
    let skip = all.len().saturating_sub(n);
    all.into_iter().skip(skip)
}

fn cut(line: &str) -> &str {
    match line.char_indices().nth(LINE_CHARS) {
        Some((at, _)) => &line[..at],
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn the_end_of_a_long_log_starts_at_a_whole_line_and_is_bounded() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("qemu.log");
        let text: String = (0..5000).map(|n| format!("line {n}\n")).collect();
        fs::write(&path, &text).unwrap();
        let end = read_end(&path, text.len() as u64, 1024).unwrap();
        assert!(end.len() <= 1024);
        assert!(end.starts_with("line "), "{end:.20}");
        assert!(end.ends_with("line 4999\n"));
        // A short file is read whole.
        assert_eq!(read_end(&path, text.len() as u64, 1 << 20).unwrap(), text);
    }

    #[test]
    fn a_runaway_line_is_cut() {
        let long = "x".repeat(LINE_CHARS + 50);
        assert_eq!(cut(&long).chars().count(), LINE_CHARS);
        assert_eq!(cut("short"), "short");
        assert_eq!(cut(&"é".repeat(LINE_CHARS + 1)).chars().count(), LINE_CHARS);
    }

    #[test]
    fn vm_log_path_prefers_vmm_log_and_respects_backend_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let run = tmp.path();
        assert_eq!(vm_log_path(run), (run.join("qemu.log"), "QEMU"));
        assert_eq!(reveal_vm_log_path(run), run);

        fs::write(run.join("qemu.log"), "q\n").unwrap();
        assert_eq!(vm_log_path(run), (run.join("qemu.log"), "QEMU"));
        assert_eq!(reveal_vm_log_path(run), run.join("qemu.log"));

        fs::write(run.join("vmm.log"), "v\n").unwrap();
        assert_eq!(vm_log_path(run), (run.join("vmm.log"), "VMM"));
        assert_eq!(reveal_vm_log_path(run), run.join("vmm.log"));

        fs::write(run.join("vmm.backend"), "qemu\n").unwrap();
        assert_eq!(vm_log_path(run), (run.join("qemu.log"), "QEMU"));
        assert_eq!(reveal_vm_log_path(run), run.join("qemu.log"));

        fs::write(run.join("vmm.backend"), "guesthouse-vmm\n").unwrap();
        assert_eq!(vm_log_path(run), (run.join("vmm.log"), "VMM"));
        assert_eq!(reveal_vm_log_path(run), run.join("vmm.log"));
    }
}
