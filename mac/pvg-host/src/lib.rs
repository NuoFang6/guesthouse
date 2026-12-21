// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! One process per VM on a macOS host: it serves the guest's graphics device, Kosmodrom.
//!
//! As on a Linux host, QEMU is the machine and moves bytes, and the device's other half is a
//! process of Guesthouse's. QEMU's `pvg-fwd` device with `kosm-only=on` shows the guest a PCI
//! function with Kosmodrom's BAR 4, hands this process the guest's memory and Kosmodrom's doorbell
//! over a socket, and raises the interrupts that come back. The guest's drivers write their
//! records into memory that `libkosm_host.dylib` reads in place and runs on Metal 4 (Mesa's
//! `src/kosmickrisp/bridge/remote/PROTOCOL.md`).
//!
//! ```sh
//! guesthouse-pvg-host --socket vm.sock --frames guesthouse.vm --control vm-control.sock
//! qemu-system-aarch64 -M virt,memory-backend=ram -object memory-backend-shm,id=ram,size=4G \
//!     -device pvg-fwd,socket=vm.sock,kosm-only=on,romfile=kosmfb.rom ...
//! ```
//!
//! The process starts first and waits for QEMU. It serves one guest and ends when QEMU goes. The
//! control socket takes one line a connection: `frame PATH` writes the guest's picture to a PPM
//! file, `modes 1920x1080@60,1280x800@60` gives the display a new mode list, `status` says what
//! has happened so far, `gpu-busy` the GPU's share Kosmodrom took.
//!
//! `--frames NAME` publishes each picture the guest shows under the bootstrap name NAME, for up to
//! four processes on the Mac to read at once with no copy: the Guesthouse app's screen
//! (`guesthouse.<machine id>`) and remoteman's `rmhost`. It is the only way the picture leaves the
//! process.
//!
//! - `wire`: the messages on QEMU's socket.
//! - `guest_ram` and `guest_memory`: the guest's memory, mapped from the files QEMU hands over.
//! - `process`: what the process is started with, its sockets and the display's mode lists.
//! - `kosm_only`: the loop that serves QEMU and the control socket.
//! - `bypass`: Kosmodrom itself, `libkosm_host.dylib` from beside this program.
//! - `display`: the display's modes, surfaces and cursor, as Kosmodrom hands them over.
//! - `export` and `own`: the guest's pictures for other processes, from a thread of their own.
//! - `picture`: a picture as a file, and a mode list as text.
//! - `keep`: a child that holds QEMU's connection and what QEMU said once, so that a process
//!   started with `--resume PATH` can take the place of one that died while the guest runs on.
//!
//! The program is a thin `main` over this library, and the library is there for a daemon that
//! takes the program's place: [`options`] reads the program's arguments, [`serve`] serves one
//! guest as the program does, with the program's lines on standard error and its control socket;
//! [`USAGE`] and [`DEFAULT_MODES`] are its texts.

// Tests read their own sockets with plain `read_line`.
#![cfg_attr(test, allow(clippy::disallowed_methods))]

#[cfg(target_os = "macos")]
mod bypass;
#[cfg(target_os = "macos")]
mod display;
#[cfg(target_os = "macos")]
mod export;
#[cfg(target_os = "macos")]
mod guest_memory;
#[cfg(target_os = "macos")]
mod guest_ram;
/// What outlives the process, for one that takes its place.
#[cfg(target_os = "macos")]
mod keep;
/// The process's work: Kosmodrom's device for one guest.
#[cfg(target_os = "macos")]
mod kosm_only;
/// Surfaces Kosmodrom's library keeps itself, copied for the frame export.
#[cfg(target_os = "macos")]
mod own;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod picture;
#[cfg(target_os = "macos")]
mod process;
#[cfg(target_os = "macos")]
pub mod sandbox;
#[cfg(target_os = "macos")]
pub mod vdec_import;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod wire;

pub use picture::{ModeText, read_modes};
#[cfg(target_os = "macos")]
pub use process::Options;

/// The display's modes when the arguments name none.
#[cfg(target_os = "macos")]
pub const DEFAULT_MODES: &str = "1920x1080@60,1280x800@60,1024x768@60,640x480@60";
/// What the program says to arguments it can't take, after `pvg-host: `: what the Mac app
/// expects, byte for byte, as the app and the daemon's checks read it.
#[cfg(target_os = "macos")]
pub const USAGE: &str = "usage: guesthouse-pvg-host --socket PATH --frames NAME [--control PATH] [--modes WxH@R,...] [--name NAME] [--resume PATH]";

/// Reads the program's arguments, its name left out. A mistake is what the program says before
/// it ends.
#[cfg(target_os = "macos")]
pub fn options(arguments: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let mut arguments = arguments.into_iter();
    let (mut socket, mut control, mut name) = (None, None, "Guesthouse".to_owned());
    let (mut frames, mut resume) = (None, None);
    let mut modes = picture::read_modes(DEFAULT_MODES)?;
    while let Some(argument) = arguments.next() {
        let mut value = || arguments.next().ok_or_else(|| format!("{argument} wants a value\n{USAGE}"));
        match argument.as_str() {
            "--socket" => socket = Some(value()?.into()),
            "--control" => control = Some(value()?.into()),
            "--name" => name = value()?,
            "--modes" => modes = picture::read_modes(&value()?)?,
            "--frames" => frames = Some(value()?),
            "--resume" => resume = Some(value()?.into()),
            _ => return Err(USAGE.to_owned()),
        }
    }
    let (Some(socket), Some(_)) = (socket, &frames) else {
        return Err(USAGE.to_owned());
    };
    Ok(Options { socket, control, name, modes, frames, resume })
}

/// Serves one guest until QEMU goes. The process's lines go to standard error, as the program's.
#[cfg(target_os = "macos")]
pub fn serve(options: Options) -> Result<(), String> {
    kosm_only::run(&options).map_err(|error| error.to_string())
}

/// The keeper (`--keep PATH`): holds QEMU's connection for a process that takes this one's place.
#[cfg(target_os = "macos")]
pub fn keep(path: &std::path::Path) -> Result<(), String> {
    keep::run(path).map_err(|error| error.to_string())
}
