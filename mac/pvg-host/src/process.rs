// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the process is started with, and what serving the guest needs on every path: the sockets,
//! the display's mode lists, and a picture as a file.

use crate::display::Mode;
use crate::export::Shown;
use crate::picture::{self, ModeText};
use crate::wire::Answer;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
#[cfg(test)]
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::Sender;

/// What the process is started with.
pub struct Options {
    /// Where QEMU's forwarding device connects.
    pub socket: PathBuf,
    /// Where a person or a script asks for a picture or sets the modes, if anywhere.
    pub control: Option<PathBuf>,
    pub name: String,
    pub modes: Vec<ModeText>,
    /// The bootstrap name to publish the guest's frames under, for other processes, if any.
    pub frames: Option<String>,
    /// The keeper's socket, for a process that takes the place of one that ended (`keep`).
    pub resume: Option<PathBuf>,
}

/// The frame export's thread, which also holds the display's picture: ended and joined before
/// Kosmodrom's library goes.
pub(crate) struct Exporter {
    shown: Sender<Shown>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Exporter {
    pub(crate) fn new(shown: Sender<Shown>, thread: std::thread::JoinHandle<()>) -> Self {
        Self { shown, thread: Some(thread) }
    }
}

impl Drop for Exporter {
    fn drop(&mut self) {
        let _ = self.shown.send(Shown::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A size's smallest side, what a guest's desktop can still use, and its largest: the largest mode
/// a display has been given so far (5120x2880, on 2026-11-27).
const SIZE_SMALLEST: u32 = 320;
const SIZE_LARGEST: (u32, u32) = guesthouse_helper_mac::modes::MOST_PIXELS;
const SIZE_HERTZ: u16 = 60;
/// A mode for a size is a whole number of these pixels wide: a picture whose width is no multiple
/// of 4 was seen sheared (macOS 27.2.1, by our Linux guest driver's tests); 8 keeps clear of that
/// with room. The height is the size's own.
const WIDTH_STEP: u32 = 8;

/// The mode list for a screen of this many pixels: that size, as the one a guest should choose,
/// and behind it those of the list the process was started with that are no larger. A guest's
/// driver may put the largest mode first whatever the order here, so no mode is offered that the
/// screen would have to scale down. The width is rounded down to [`WIDTH_STEP`].
fn modes_for_size(width: u32, height: u32, list: &[ModeText]) -> Vec<Mode> {
    let first = Mode {
        width: (width.clamp(SIZE_SMALLEST, SIZE_LARGEST.0) / WIDTH_STEP * WIDTH_STEP) as u16,
        height: height.clamp(SIZE_SMALLEST, SIZE_LARGEST.1) as u16,
        hertz: SIZE_HERTZ,
    };
    let rest = modes(list).into_iter().filter(|mode| {
        mode.width <= first.width
            && mode.height <= first.height
            && (mode.width, mode.height) != (first.width, first.height)
    });
    std::iter::once(first).chain(rest).take(guesthouse_helper_mac::modes::MAX_MODES).collect()
}

pub(crate) fn modes(list: &[ModeText]) -> Vec<Mode> {
    list.iter().map(|&(width, height, hertz)| Mode { width, height, hertz }).collect()
}

/// Modes as the control socket writes them: `1920x1080@60,1280x800@60`.
pub(crate) fn modes_text(list: &[Mode]) -> String {
    let each: Vec<_> =
        list.iter().map(|mode| format!("{}x{}@{}", mode.width, mode.height, mode.hertz)).collect();
    each.join(",")
}

pub(crate) fn send(to_qemu: &Mutex<UnixStream>, answer: Answer) -> io::Result<()> {
    let mut stream = to_qemu.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    stream.write_all(&answer.write())
}

/// A socket only this process's user may connect to: QEMU's and the control socket both.
pub(crate) fn bind_private(path: &Path) -> io::Result<UnixListener> {
    guesthouse_helper_mac::socket::bind_private(path)
}

/// Writes a picture to a PPM file, whole or not at all.
pub(crate) fn save_pixels(path: &Path, width: u32, height: u32, pixels: &[u8]) -> Result<(), String> {
    let partial = path.with_extension("partial");
    let written = File::create(&partial).and_then(|file| {
        let mut file = BufWriter::new(file);
        picture::write_ppm(&mut file, width, height, pixels)?;
        file.flush()?;
        fs::rename(&partial, path)
    });
    written.map_err(|error| format!("{}: {error}", path.display()))
}

/// The mode list for a control socket's `modes`: one mode is a size, as the app's screen asks for
/// a machine whose file names its modes, offered first with the started list's smaller modes
/// behind it; several are the list itself, as it asks for any other machine.
pub(crate) fn modes_asked(rest: &str, started: &[ModeText]) -> Result<Vec<Mode>, String> {
    match picture::read_modes(rest)?.as_slice() {
        &[(width, height, hertz)] => {
            let mut list = modes_for_size(width.into(), height.into(), started);
            list[0].hertz = hertz;
            Ok(list)
        }
        list => Ok(modes(list)),
    }
}

#[cfg(test)]
mod tests;
