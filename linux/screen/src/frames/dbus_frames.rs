//! QEMU's peer-to-peer D-Bus display listener using pure-Rust `zbus` (zero GTK/GIO).

use super::display_surface::{PIXMAN_A8R8G8B8, PIXMAN_X8R8G8B8, Surface};
use super::guest_cursor::CursorPicture;
use super::{CpuFrame, CursorUpdate, FrameSource};
use guesthouse_app_core::monitor::LONGEST_LINE;
use guesthouse_basics::capped_line::read_capped_line;
use rustix::net::{
    self, AddressFamily, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketFlags, SocketType,
};
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, ErrorKind, IoSlice};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use zbus::interface;
use zbus::zvariant::OwnedFd as ZbusFd;

const ANSWER_TIME: Duration = Duration::from_secs(5);
const DISPLAY_INTERFACE: &str = "org.qemu.Display1";
const CONSOLE: &str = "/org/qemu/Display1/Console_0";
const LISTENER_PATH: &str = "/org/qemu/Display1/Listener";
const LISTENER_MAP: &str = "org.qemu.Display1.Listener.Unix.Map";
const MOST_CURSOR_SIDE: i32 = 1024;

#[derive(Default)]
struct Shared {
    surface: Option<Surface>,
    dirty: bool,
    cursor: Option<CursorPicture>,
    cursor_on: Option<bool>,
    cursor_changed: bool,
}

struct Listener {
    shared: Arc<Mutex<Shared>>,
    wake: Option<calloop::ping::Ping>,
}

impl Listener {
    fn notify(&self) {
        if let Some(ping) = &self.wake {
            ping.ping();
        }
    }
}

#[interface(name = "org.qemu.Display1.Listener")]
impl Listener {
    #[zbus(property)]
    fn interfaces(&self) -> Vec<String> {
        vec![LISTENER_MAP.to_owned()]
    }

    // The pictures are taken as `&[u8]`, straight from the message: zbus fills a `Vec<u8>` one byte at
    // a time (serde's sequence path), about 55 ms for one 1920x1080 picture, which held a window drag
    // in QEMU's picture to 15 to 20 frames a second (issue 958).
    fn scanout(&self, width: u32, height: u32, stride: u32, pixman_format: u32, data: &[u8]) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.surface = Surface::new(width, height, stride, pixman_format, data.to_vec());
            shared.dirty = true;
        }
        self.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn update(&self, x: i32, y: i32, w: i32, h: i32, stride: u32, _flags: u32, data: &[u8]) {
        if let Ok(mut shared) = self.shared.lock()
            && let Some(surface) = shared.surface.as_mut()
        {
            surface.write(x, y, w, h, stride, data);
            shared.dirty = true;
        }
        self.notify();
    }

    fn disable(&self) {}

    fn mouse_set(&self, _x: i32, _y: i32, on: i32) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.cursor_on = Some(on != 0);
            shared.cursor_changed = true;
        }
        self.notify();
    }

    fn cursor_define(&self, width: i32, height: i32, hot_x: i32, hot_y: i32, data: Vec<u8>) {
        let sides = 1..=MOST_CURSOR_SIDE;
        if !sides.contains(&width)
            || !sides.contains(&height)
            || data.len() < width as usize * height as usize * 4
        {
            return;
        }
        if let Ok(mut shared) = self.shared.lock() {
            shared.cursor = Some(CursorPicture {
                width: width as u32,
                height: height as u32,
                pitch: width as u32 * 4,
                hot_x,
                hot_y,
                pixels: data,
            });
            shared.cursor_changed = true;
        }
        self.notify();
    }
}

struct MapListener {
    shared: Arc<Mutex<Shared>>,
    wake: Option<calloop::ping::Ping>,
}

#[interface(name = "org.qemu.Display1.Listener.Unix.Map")]
impl MapListener {
    fn scanout_map(
        &self,
        handle: ZbusFd,
        offset: u32,
        width: u32,
        height: u32,
        stride: u32,
        pixman_format: u32,
    ) {
        let file: OwnedFd = handle.into();
        if let Ok(mut shared) = self.shared.lock() {
            shared.surface = Surface::shared(width, height, stride, pixman_format, file, offset.into());
            shared.dirty = true;
        }
        if let Some(ping) = &self.wake {
            ping.ping();
        }
    }

    fn update_map(&self, _x: i32, _y: i32, _w: i32, _h: i32) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.dirty = true;
        }
        if let Some(ping) = &self.wake {
            ping.ping();
        }
    }
}

fn pair() -> io::Result<(OwnedFd, OwnedFd)> {
    Ok(net::socketpair(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::CLOEXEC, None)?)
}

fn write_with_fd(stream: &UnixStream, command: &Value, fd: Option<&OwnedFd>) -> io::Result<()> {
    let text = format!("{}\n", guesthouse_basics::json_text::compact(command));
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    let rights = fd.map(|fd| [fd.as_fd()]);
    if let Some(rights) = &rights {
        control.push(SendAncillaryMessage::ScmRights(rights));
    }
    net::sendmsg(stream, &[IoSlice::new(text.as_bytes())], &mut control, SendFlags::NOSIGNAL)?;
    Ok(())
}

fn ask(
    stream: &UnixStream,
    reader: &mut impl BufRead,
    command: Value,
    fd: Option<&OwnedFd>,
) -> io::Result<()> {
    write_with_fd(stream, &command, fd)?;
    loop {
        let Some(line) = read_capped_line(reader, LONGEST_LINE)? else {
            return Err(ErrorKind::UnexpectedEof.into());
        };
        let answer: Value = serde_json::from_str(&line).map_err(io::Error::other)?;
        if answer.get("return").is_some() {
            return Ok(());
        }
        if let Some(error) = answer.get("error") {
            return Err(io::Error::other(error["desc"].to_string()));
        }
    }
}

fn attach_and_run(
    monitor: &Path,
    shared: Arc<Mutex<Shared>>,
    alive: Arc<AtomicBool>,
    wake: Option<calloop::ping::Ping>,
) -> io::Result<()> {
    let stream = UnixStream::connect(monitor)?;
    stream.set_read_timeout(Some(ANSWER_TIME))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    read_capped_line(&mut reader, LONGEST_LINE)?;
    let (ours, theirs) = pair()?;
    let (listener_ours, listener_theirs) = pair()?;
    ask(&stream, &mut reader, json!({"execute": "qmp_capabilities"}), None)?;
    ask(
        &stream,
        &mut reader,
        json!({"execute": "getfd", "arguments": {"fdname": "display"}}),
        Some(&theirs),
    )?;
    ask(
        &stream,
        &mut reader,
        json!({"execute": "add_client", "arguments": {"protocol": "@dbus-display", "fdname": "display"}}),
        None,
    )?;

    let control_stream = UnixStream::from(ours);
    let control = zbus::blocking::connection::Builder::async_io_unix_stream(control_stream)
        .p2p()
        .build()
        .map_err(io::Error::other)?;
    let zfd = ZbusFd::from(listener_theirs);
    let iface = format!("{DISPLAY_INTERFACE}.Console");
    control
        .call_method(Option::<&str>::None, CONSOLE, Some(iface.as_str()), "RegisterListener", &(zfd,))
        .map_err(io::Error::other)?;

    let listener_stream = UnixStream::from(listener_ours);
    let _listener_conn = zbus::blocking::connection::Builder::async_io_unix_stream(listener_stream)
        .p2p()
        .serve_at(LISTENER_PATH, Listener { shared: shared.clone(), wake: wake.clone() })
        .map_err(io::Error::other)?
        .serve_at(LISTENER_PATH, MapListener { shared, wake })
        .map_err(io::Error::other)?
        .build()
        .map_err(io::Error::other)?;
    drop(control);
    while alive.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

pub struct DbusFrames {
    shared: Arc<Mutex<Shared>>,
    alive: Arc<AtomicBool>,
}

impl DbusFrames {
    pub fn connect(monitor: PathBuf, wake: Option<calloop::ping::Ping>) -> Self {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let alive = Arc::new(AtomicBool::new(true));
        let (s, a) = (shared.clone(), alive.clone());
        thread::spawn(move || {
            let _ = attach_and_run(&monitor, s, a.clone(), wake);
            a.store(false, Ordering::Relaxed);
        });
        Self { shared, alive }
    }
}

impl Drop for DbusFrames {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
    }
}

impl FrameSource for DbusFrames {
    fn newest_cpu(&mut self) -> Option<CpuFrame> {
        let mut shared = self.shared.lock().ok()?;
        if !std::mem::take(&mut shared.dirty) {
            return None;
        }
        let surface = shared.surface.as_mut()?;
        surface.refresh();
        if !matches!(surface.format, PIXMAN_X8R8G8B8 | PIXMAN_A8R8G8B8) {
            return None;
        }
        Some(CpuFrame {
            width: surface.width,
            height: surface.height,
            stride: surface.stride,
            bgra: surface.pixels.clone(),
        })
    }

    fn alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    fn take_cursor_update(&mut self) -> Option<CursorUpdate> {
        let mut shared = self.shared.lock().ok()?;
        if !std::mem::take(&mut shared.cursor_changed) {
            return None;
        }
        match (shared.cursor_on, &shared.cursor) {
            (Some(false), _) => Some(CursorUpdate::Hidden),
            (_, Some(cursor)) => Some(CursorUpdate::Picture(cursor.clone())),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// QEMU's side of the listener's socket: a zbus peer that calls the listener's methods.
    fn listener_and_qemu() -> (Arc<Mutex<Shared>>, zbus::blocking::Connection, zbus::blocking::Connection) {
        let (ours, qemu) = UnixStream::pair().unwrap();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let listener = Listener { shared: shared.clone(), wake: None };
        let guid = zbus::Guid::generate();
        let served = thread::spawn(move || {
            zbus::blocking::connection::Builder::async_io_unix_stream(ours)
                .server(guid)
                .unwrap()
                .p2p()
                .serve_at(LISTENER_PATH, listener)
                .unwrap()
                .build()
                .unwrap()
        });
        let qemu = zbus::blocking::connection::Builder::async_io_unix_stream(qemu).p2p().build().unwrap();
        (shared, served.join().unwrap(), qemu)
    }

    const LISTENER: Option<&str> = Some("org.qemu.Display1.Listener");

    #[test]
    fn a_scanout_then_an_update_through_dbus_land_in_the_picture() {
        let (shared, _ours, qemu) = listener_and_qemu();
        let picture: Vec<u8> = (0..32).collect();
        let scanout = (4u32, 2u32, 16u32, PIXMAN_X8R8G8B8, picture.clone());
        qemu.call_method(None::<&str>, LISTENER_PATH, LISTENER, "Scanout", &scanout).unwrap();
        let update = (1i32, 1i32, 2i32, 1i32, 8u32, 0u32, vec![9u8; 8]);
        qemu.call_method(None::<&str>, LISTENER_PATH, LISTENER, "Update", &update).unwrap();
        let shared = shared.lock().unwrap();
        let surface = shared.surface.as_ref().unwrap();
        assert_eq!((surface.width, surface.height, surface.stride), (4, 2, 16));
        assert_eq!(surface.pixels[..20], picture[..20]);
        assert_eq!(surface.pixels[20..28], [9; 8]);
        assert_eq!(surface.pixels[28..], picture[28..]);
        assert!(shared.dirty);
    }
}
