//! Publish an immutable tmpfs file by rename, then wake just the intended feed.
use super::{Font, HEARTBEAT, load_font};
use crate::monitor::{feed, hud};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::PathBuf;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{ConnectionExt, GrabMode, ModMask};
use x11rb::rust_connection::RustConnection;

pub(super) fn font() -> Option<Font> {
    let path = std::process::Command::new("fc-match").args(["-f", "%{file}", "sans"]).output().ok();
    path.and_then(|out| load_font(String::from_utf8(out.stdout).ok()?)).or_else(|| {
        [
            "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ]
        .into_iter()
        .find_map(load_font)
    })
}

pub(super) struct Writer {
    feed: File,
    path: PathBuf,
}

impl Writer {
    pub(super) fn open(pid: u32, api: u32) -> Option<Self> {
        let dir = hud::dir()?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(dir.join(format!("feed-{pid}-{api}")))
            .ok()?;
        let meta = file.metadata().ok()?;
        let mut head = [0; feed::HEAD];
        file.read_exact_at(&mut head, 0).ok()?;
        if !meta.is_file()
            || meta.len() != feed::SIZE as u64
            || feed::frames_of(&head).is_none()
            || head[16..20] != pid.to_le_bytes()
            || head[20..24] != api.to_le_bytes()
        {
            return None;
        }
        Some(Self { feed: file, path: dir.join(format!("overlay-{pid}-{api}")) })
    }

    pub(super) fn publish(&self, bytes: &[u8]) -> bool {
        let temp = self.path.with_extension("new");
        let _ = fs::remove_file(&temp);
        let write = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temp)
            .and_then(|mut file| file.write_all(bytes))
            .and_then(|()| fs::rename(&temp, &self.path));
        let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: now is writable for the one timespec clock_gettime returns.
        if write.is_err() || unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) } != 0 {
            return false;
        }
        let stamp = (now.tv_sec * 1000 + now.tv_nsec / 1_000_000) as u32;
        self.feed.write_all_at(&stamp.to_le_bytes(), HEARTBEAT as u64).is_ok()
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.feed.write_all_at(&[0; 4], HEARTBEAT as u64);
        let _ = fs::remove_file(&self.path);
    }
}

// Wayland shortcuts belong to the compositor. It can run --toggle-overlay.
fn grab() -> Option<RustConnection> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return None;
    }
    let (conn, screen) = x11rb::connect(None).ok()?;
    let setup = conn.setup();
    let first = setup.min_keycode;
    let keys = conn.get_keyboard_mapping(first, setup.max_keycode - first + 1).ok()?.reply().ok()?;
    let code = keys
        .keysyms
        .chunks(usize::from(keys.keysyms_per_keycode.max(1)))
        .position(|group| group.contains(&0xffc7))? as u8
        + first; // F10
    let mask = ModMask::CONTROL | ModMask::SHIFT;
    for mods in [mask, mask | ModMask::LOCK, mask | ModMask::M2, mask | ModMask::LOCK | ModMask::M2] {
        conn.grab_key(false, setup.roots[screen].root, mods, code, GrabMode::ASYNC, GrabMode::ASYNC)
            .ok()?
            .check()
            .ok()?;
    }
    Some(conn)
}

pub(super) fn shortcut() -> impl Fn() -> bool {
    let conn = grab();
    move || conn.as_ref().is_some_and(|c| matches!(c.poll_for_event(), Ok(Some(Event::KeyPress(_)))))
}
