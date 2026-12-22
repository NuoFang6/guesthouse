// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Live VM screen thumbnail snapshots polled from `guesthouse-frame-snap` or agent screenshots.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use guesthouse_core::{probe, process, store, tools};
use guesthouse_mcp_core::encode::{EncodeOptions, FrameView, PixelFormat, encode_screenshot};
use guesthouse_ui::{UiImage, png_image};

use crate::app::message::AppMsg;

const RMFS_MAGIC: u32 = 0x5346_4D52;

// A new reader itself increases "published". Only "shown" counts guest flips,
// and only while Kosmodrom owns the display (the firmware has no such counter).
#[derive(PartialEq, Eq)]
struct Frame {
    host: process::Pid,
    shown: u64,
    cursor: u64,
}

fn desktop_frame(support_dir: &Path, id: &str) -> Option<Frame> {
    let run = store::run_folder(&support_dir.join("Machines"), id);
    let host = process::read_file(&run.join("host.pid"))?;
    let status = probe::graphics_status(&run.join("control.sock")).ok()?;
    if status["kosm"] != true {
        return None;
    }
    Some(Frame { host, shown: status["shown"].as_u64()?, cursor: status["cursor"].as_u64()? })
}

#[derive(Clone, Default)]
pub(super) struct Frames {
    previous: Arc<Mutex<HashMap<String, Frame>>>,
    generation: Arc<AtomicU64>,
    hidden_at: Option<Instant>,
}

impl Frames {
    // Each hide ends the preceding visible interval, including a reveal waiting for the pass lock.
    pub(super) fn hidden(&mut self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.hidden_at = Some(Instant::now());
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    fn begin_pass(&self, reveal: Option<u64>) -> Option<MutexGuard<'_, HashMap<String, Frame>>> {
        let Some(generation) = reveal else {
            return self.previous.try_lock().ok();
        };
        let mut previous = self.previous.lock().ok()?;
        if self.generation() != generation {
            return None;
        }
        previous.clear();
        Some(previous)
    }

    pub(super) fn fetch_async(
        &self,
        running_ids: Vec<String>,
        support_dir: PathBuf,
        tx: Sender<AppMsg>,
        just_shown: bool,
        trace: bool,
    ) {
        if running_ids.is_empty() {
            if trace {
                eprintln!("preview skip=no-running-machine");
            }
            return;
        }
        let reveal = just_shown.then(|| self.generation());
        let frames = self.clone();
        thread::Builder::new()
            .name("thumb-snap".into())
            .spawn(move || {
                // Fast captures can finish between two Space changes. After a short hide,
                // let a passing reveal expire before launching a helper. Startup and a
                // return after a longer absence still capture immediately.
                if just_shown && frames.hidden_at.is_some_and(|at| at.elapsed() < Duration::from_secs(1)) {
                    thread::sleep(Duration::from_millis(400));
                }
                let Some(mut previous) = frames.begin_pass(reveal) else {
                    if trace {
                        eprintln!("preview skip={}", if just_shown { "superseded" } else { "busy" });
                    }
                    return;
                };
                previous.retain(|id, _| running_ids.contains(id));
                let mut out = Vec::new();
                let snap_bin = locate_frame_snap();
                for id in running_ids {
                    let frame = desktop_frame(&support_dir, &id);
                    if frame.is_some() && previous.get(&id) == frame.as_ref() {
                        if trace {
                            eprintln!("preview {id} skip=unchanged");
                        }
                        continue;
                    }
                    // Only a successful live capture can satisfy this frame. A fallback
                    // or failed capture must be retried even when the desktop is still.
                    previous.remove(&id);
                    if let Some(bytes) = capture_one(&id, snap_bin.as_deref()) {
                        if trace {
                            eprintln!(
                                "preview {id} captured={} shown={:?}",
                                bytes.len(),
                                frame.as_ref().map(|f| f.shown)
                            );
                        }
                        if let Some(frame) = frame {
                            previous.insert(id.clone(), frame);
                        }
                        out.push((id, bytes));
                    } else {
                        if trace {
                            eprintln!("preview {id} failed, retry next pass");
                        }
                        if let Some(bytes) = fallback(&support_dir, &id) {
                            out.push((id, bytes));
                        }
                    }
                }
                if !out.is_empty() {
                    let _ = tx.send(AppMsg::Thumbnails(out));
                }
            })
            .ok();
    }
}

fn locate_frame_snap() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(helpers) = tools::helpers_beside(&exe) {
            let helper = helpers.join("guesthouse-frame-snap");
            if helper.is_file() {
                return Some(helper);
            }
        }
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("guesthouse-frame-snap");
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    if guesthouse_core::environment::isolated() {
        return None;
    }
    let bundled = PathBuf::from("/Applications/Guesthouse.app/Contents/Helpers/guesthouse-frame-snap");
    bundled.is_file().then_some(bundled)
}

fn capture_one(id: &str, snap_bin: Option<&Path>) -> Option<Vec<u8>> {
    if let Some(bin) = snap_bin {
        let tmp = std::env::temp_dir().join(format!("gh-thumb-{id}-{}.raw", std::process::id()));
        let service = format!("guesthouse.{id}");
        let status = guesthouse_core::environment::Child::Tool
            .command(bin)
            .args([service.as_str(), &tmp.to_string_lossy(), "1500"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .ok();
        let raw = std::fs::read(&tmp);
        let _ = std::fs::remove_file(&tmp);
        if status.is_some_and(|s| s.success())
            && let Ok(bytes) = raw
            && let Ok(png) = decode_rmfs_to_png(&bytes)
        {
            return Some(png);
        }
    }
    None
}

fn fallback(support_dir: &Path, id: &str) -> Option<Vec<u8>> {
    let fallback = support_dir.join("Machines").join(id).join("thumbnail.png");
    std::fs::read(fallback).ok().filter(|b| !b.is_empty())
}

/// Decodes a `guesthouse-frame-snap` `RMFS` buffer into a PNG thumbnail (max width 960 px).
pub(crate) fn decode_rmfs_to_png(raw: &[u8]) -> Result<Vec<u8>, String> {
    if raw.len() < 20 {
        return Err("truncated rmframes snapshot".into());
    }
    let u32_at = |off: usize| u32::from_le_bytes(raw[off..off + 4].try_into().unwrap());
    if u32_at(0) != RMFS_MAGIC {
        return Err("invalid rmframes snapshot magic".into());
    }
    let width = u32_at(4);
    let height = u32_at(8);
    let stride = u32_at(12) as usize;
    let format = match u32_at(16) {
        0 => PixelFormat::Bgra8,
        1 => PixelFormat::Rgba16F,
        other => return Err(format!("unsupported rmframes snapshot format {other}")),
    };
    let need = stride.checked_mul(height as usize).ok_or("snapshot size overflow")?;
    if raw.len() - 20 < need {
        return Err("truncated rmframes pixel body".into());
    }
    let opts = EncodeOptions { format: "png", quality: 85, max_width: Some(960) };
    let encoded =
        encode_screenshot(FrameView { pixels: &raw[20..20 + need], width, height, stride, format }, opts)?;
    Ok(encoded.bytes)
}

pub fn apply_batch(
    cache: &mut HashMap<String, (Vec<u8>, Arc<UiImage>)>,
    batch: Vec<(String, Vec<u8>)>,
) -> bool {
    let mut changed = false;
    for (id, bytes) in batch {
        if cache.get(&id).is_none_or(|(prev, _)| prev != &bytes) {
            let image = png_image(bytes.clone());
            cache.insert(id, (bytes, image));
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;

    #[test]
    fn reveal_captures_even_an_unchanged_frame_after_a_short_hide() {
        let frames = Frames::default();
        let host = process::Pid { pid: 7, started: "1.0".into() };
        let mut first = frames.begin_pass(Some(frames.generation())).unwrap();
        first.insert("vm".into(), Frame { host, shown: 9, cursor: 2 });
        assert!(frames.begin_pass(None).is_none());
        drop(first);
        assert!(frames.begin_pass(None).unwrap().contains_key("vm"));
        assert!(frames.begin_pass(Some(frames.generation())).unwrap().is_empty());
    }

    #[test]
    fn only_the_last_reveal_can_clear_the_cache_and_capture() {
        let mut frames = Frames::default();
        let worker = frames.clone();
        let mut active = worker.begin_pass(None).unwrap();
        let host = process::Pid { pid: 7, started: "1.0".into() };
        active.insert("vm".into(), Frame { host, shown: 9, cursor: 2 });

        let mut queued = Vec::new();
        for _ in 0..5 {
            frames.hidden();
            queued.push((frames.clone(), frames.generation()));
        }
        drop(active);
        let (last, current) = queued.pop().unwrap();
        for (worker, stale) in queued {
            assert!(worker.begin_pass(Some(stale)).is_none());
        }
        assert!(frames.begin_pass(None).unwrap().contains_key("vm"));
        assert!(last.begin_pass(Some(current)).unwrap().is_empty());
        frames.hidden();
        assert!(last.begin_pass(Some(current)).is_none());
    }

    #[test]
    fn only_a_live_desktop_has_a_reusable_frame() {
        let tmp = tempfile::tempdir().unwrap();
        let run = tmp.path().join("Run/vm");
        std::fs::create_dir_all(&run).unwrap();
        let host = run.join("host.pid");
        std::fs::write(&host, "7 1.0").unwrap();
        let socket = UnixListener::bind(run.join("control.sock")).unwrap();
        let server = thread::spawn(move || {
            for status in [
                "kosm on shown 9 published 1 cursor 2",
                "kosm on shown 9 published 2 cursor 2",
                "kosm on shown 10 published 3 cursor 2",
                "kosm on shown 9 published 4 cursor 2",
                "kosm off shown 9 published 5 cursor 2",
                "published 6",
            ] {
                let (mut client, _) = socket.accept().unwrap();
                client.read_exact(&mut [0; 7]).unwrap();
                writeln!(client, "ok {status}").unwrap();
            }
        });
        let frame = || desktop_frame(tmp.path(), "vm");
        let first = frame().unwrap();
        assert!(frame().unwrap() == first);
        assert!(frame().unwrap() != first);
        std::fs::write(host, "7 2.0").unwrap();
        assert!(frame().unwrap() != first);
        assert!(frame().is_none());
        assert!(frame().is_none());
        server.join().unwrap();
    }
}
