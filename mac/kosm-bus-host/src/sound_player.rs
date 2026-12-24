// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! How the program that plays a machine's sound is started, for whoever runs the machine, and how it ends.
//!
//! The starter serves the VMM's pipe and keeps it, and the player reads from it. So the VMM sees nothing of a
//! player that ends and of the next one, which may belong to another user or have another speaker. The player is in a
//! jail and never gets a microphone, see [`Jail::for_sound`].

use crate::packet_pipe::PacketPipe;
use guesthouse_jail::windows::{Handles, Jail, Jailed, ToPlay, name_handles, take_named};
use std::ffi::OsStr;
use std::io::{self, PipeReader};
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::sync::Arc;
use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};

/// The first word of the program's command line.
pub const MODE: &str = "sound-player";
/// What it is handed: the machine's sound, and what it opens the speaker by.
const HANDLES: [&str; 2] = ["sound", "speaker"];

/// Why a player ended. Any other exit code is of one that went wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The VMM has gone.
    Machine = 0,
    /// Its speaker isn't there any more. The next player has another one, if there is one.
    NoLongerThere = 10,
    /// The guest has played nothing for a while.
    Silence = 11,
    /// There was no speaker to open.
    NoSpeaker = 12,
}

impl End {
    pub fn of(code: u32) -> Option<Self> {
        [Self::Machine, Self::NoLongerThere, Self::Silence, Self::NoSpeaker]
            .into_iter()
            .find(|end| *end as u32 == code)
    }
}

/// The PC's default speaker, by the name that Windows has for it, or none if there is no speaker. A player can't see
/// that another one was chosen, so whoever started it asks this now and then and starts the next.
pub struct DefaultSpeaker {
    // Before COM, which it needs.
    devices: IMMDeviceEnumerator,
    _com: Com,
}

/// COM on this thread, if it wasn't there in another way, which does as well.
struct Com(bool);

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: matches the call that said yes, on the same thread, as whoever has this isn't `Send`.
            unsafe { CoUninitialize() };
        }
    }
}

impl DefaultSpeaker {
    /// For this thread, on which it stays.
    pub fn new() -> io::Result<Self> {
        // SAFETY: plain calls.
        unsafe {
            let com = Com(CoInitializeEx(None, COINIT_MULTITHREADED).is_ok());
            let devices = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)?;
            Ok(Self { devices, _com: com })
        }
    }

    pub fn now(&self) -> io::Result<Option<String>> {
        // SAFETY: a plain call, and the name is Windows' own, which is copied and then given back.
        unsafe {
            let device = match self.devices.GetDefaultAudioEndpoint(eRender, eConsole) {
                Err(error) if error.code() == ERROR_NOT_FOUND.to_hresult() => return Ok(None),
                device => device?,
            };
            let name = device.GetId()?;
            let copy = name.to_string();
            CoTaskMemFree(Some(name.0.cast()));
            copy.map(Some).map_err(io::Error::other)
        }
    }
}

/// Starts `program`, which is `guesthouse-kosm-helper`, for the machine `id` that is called `name`. It runs as `user`,
/// or as this process's own. What it says as its errors can be read. It ends when what this gives is dropped.
pub fn start(
    program: &Path,
    (id, name): (u128, &str),
    user: Option<Arc<OwnedHandle>>,
    pipe: &PacketPipe,
) -> io::Result<(Jailed, PipeReader)> {
    let jail = Jail::for_sound(id, user);
    let given = [pipe.for_a_reader()?, jail.to_play()?];
    let named = name_handles(HANDLES, &given);
    let line = [MODE, "--handles", &named, "--name", name].map(OsStr::new);
    let (errors, write) = io::pipe()?;
    let handles = Handles { stderr: Some(write.into()), ..Handles::default() };
    let player = jail.spawn_with(program, &line, handles, given.into())?;
    // Windows' own word for it.
    if player.container()? != Some(jail.sid()?) {
        let _ = player.kill();
        return Err(io::Error::other("it isn't in its container, so it was ended"));
    }
    Ok((player, errors))
}

/// What the player was handed, by the option of its command line.
///
/// # Safety
/// As for [`take_named`].
pub unsafe fn take(option: &str) -> io::Result<(PacketPipe, ToPlay)> {
    // SAFETY: the caller's promise.
    let [sound, speaker] = unsafe { take_named("sound", HANDLES, option)? };
    Ok((PacketPipe::handed_down(sound)?, ToPlay::new(speaker)))
}
