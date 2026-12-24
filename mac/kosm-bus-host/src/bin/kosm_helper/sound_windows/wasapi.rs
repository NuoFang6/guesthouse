// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The PC's sound through WASAPI, in shared mode, so other programs go on being heard.
//!
//! Both ways are 16-bit stereo at 48 kHz, as the guest has it, and Windows converts that to and from what the
//! device does.

use super::{Device, Signals, Stream};
use crate::pace::{FRAME_BYTES, RATE};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::slice;
use std::sync::Arc;
use std::time::Duration;

use windows::Win32::Foundation::{HANDLE, PROPERTYKEY};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE, EDataFlow,
    ERole, IAudioCaptureClient, IAudioClient, IAudioRenderClient, IAudioSessionControl, IMMDeviceEnumerator,
    IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX,
    eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Threading::{
    AvSetMmThreadCharacteristicsW, CreateEventW, INFINITE, SetEvent, WaitForSingleObject,
};
use windows::core::{GUID, HSTRING, PCWSTR, Result, w};
use windows_core::implement;

/// Two of the 10 ms that Windows mixes at a time: one that plays, and one to be late by. Windows rounds it
/// up to what the device needs. What the guest is late by is in the ring before it.
const SPEAKER_BUFFER: Duration = Duration::from_millis(20);
/// Samples are taken from it as soon as they are there, so its length is no delay. The VMM keeps no more
/// than this either.
const MICROPHONE_BUFFER: Duration = Duration::from_millis(100);

/// An event of Windows' that lets one wait through each time it is set.
pub(super) struct Event(OwnedHandle);

impl Event {
    pub(super) fn new() -> io::Result<Self> {
        // SAFETY: no attributes and no name. The new handle is owned at once.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(CreateEventW(None, false, false, None)?.0) }))
    }

    fn raw(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }

    pub(super) fn set(&self) {
        // SAFETY: our own event. Setting it can't fail.
        let _ = unsafe { SetEvent(self.raw()) };
    }

    pub(super) fn wait(&self, at_most: Option<Duration>) {
        let at_most = at_most.map_or(INFINITE, |time| time.as_millis() as u32);
        // SAFETY: our own event.
        unsafe { WaitForSingleObject(self.raw(), at_most) };
    }
}

/// Has Windows run this thread in time for its sound, also on a busy PC. It ends with the thread.
pub(super) fn hurry() {
    let mut task = 0;
    // SAFETY: the task is one that every Windows has, and the place for its number outlives the call.
    let _ = unsafe { AvSetMmThreadCharacteristicsW(w!("Audio"), &raw mut task) };
}

/// COM on this thread.
struct Com;

impl Com {
    fn new() -> Self {
        // SAFETY: the thread is ours, and nothing on it has set up COM. Should that fail, so does all below.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: matches the call in `new`, on the same thread, as this isn't `Send`.
        unsafe { CoUninitialize() };
    }
}

/// Hears from Windows that there is another default device, or the first one again.
#[implement(IMMNotificationClient)]
struct Watcher {
    flow: EDataFlow,
    signals: Arc<Signals>,
}

impl IMMNotificationClient_Impl for Watcher_Impl {
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if flow == self.flow && role == eConsole {
            self.signals.has_new_device();
        }
        Ok(())
    }

    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        Ok(())
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }

    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

/// The PC's devices.
struct Devices {
    all: IMMDeviceEnumerator,
    /// If Windows is to say which one is the default, for as long as this is there.
    watcher: Option<IMMNotificationClient>,
}

impl Devices {
    fn new(watcher: Option<Watcher>) -> Result<Self> {
        let watcher: Option<IMMNotificationClient> = watcher.map(Into::into);
        // SAFETY: COM is set up on this thread, and the watcher lives until it is taken out again.
        unsafe {
            let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)?;
            if let Some(watcher) = &watcher {
                all.RegisterEndpointNotificationCallback(watcher)?;
            }
            Ok(Self { all, watcher })
        }
    }
}

impl Drop for Devices {
    fn drop(&mut self) {
        if let Some(watcher) = &self.watcher {
            // SAFETY: it was put in with these two.
            let _ = unsafe { self.all.UnregisterEndpointNotificationCallback(watcher) };
        }
    }
}

/// Windows keeps the volume of a session with this number, so each machine has its own (FNV-1a).
fn session_of(machine: &str) -> GUID {
    const PRIME: u128 = 0x0100_0000_0000_0000_0000_013b;
    let start = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    GUID::from_u128(machine.bytes().fold(start, |hash, byte| (hash ^ u128::from(byte)).wrapping_mul(PRIME)))
}

/// One way of the PC's sound, before it is opened.
struct Way {
    // Before COM, which it needs.
    devices: Option<Devices>,
    _com: Com,
    flow: EDataFlow,
    machine: String,
    signals: Arc<Signals>,
    /// Whether the signals say when there is another default device.
    watches: bool,
}

impl Way {
    fn new(flow: EDataFlow, machine: &str, signals: Arc<Signals>) -> Self {
        Self { devices: None, _com: Com::new(), flow, machine: machine.to_owned(), signals, watches: true }
    }

    fn devices(&mut self) -> Result<&Devices> {
        let watcher = || Watcher { flow: self.flow, signals: Arc::clone(&self.signals) };
        Ok(match &mut self.devices {
            Some(devices) => devices,
            none => none.insert(Devices::new(self.watches.then(watcher))?),
        })
    }

    /// The default device, ready to be started.
    fn open(&mut self, buffer: Duration, more_flags: u32) -> Result<IAudioClient> {
        let (flow, session, ready) = (self.flow, session_of(&self.machine), self.signals.ready.raw());
        // Not before the first use, as the audio service may still be starting.
        let devices = self.devices()?;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: RATE as u32,
            nAvgBytesPerSec: (RATE * FRAME_BYTES) as u32,
            nBlockAlign: FRAME_BYTES as u16,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
            | more_flags;
        // In units of 100 ns.
        let buffer = buffer.as_nanos() as i64 / 100;
        // SAFETY: the format and the session outlive the calls, and the event outlives the client: the line
        // that has the client has the signals too, and drops the client first.
        unsafe {
            let device = devices.all.GetDefaultAudioEndpoint(flow, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                buffer,
                0,
                &raw const format,
                Some(&raw const session),
            )?;
            client.SetEventHandle(ready)?;
            Ok(client)
        }
    }
}

/// A client that runs until it is dropped.
struct Running(IAudioClient);

impl Running {
    fn new(client: IAudioClient) -> Result<Self> {
        let running = Self(client);
        running.start()?;
        Ok(running)
    }

    fn start(&self) -> Result<()> {
        // SAFETY: the client is whole.
        unsafe { self.0.Start() }
    }

    fn stop(&self) -> Result<()> {
        // SAFETY: as above.
        unsafe { self.0.Stop() }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // A device that is gone has stopped by itself.
        let _ = self.stop();
    }
}

pub(super) struct Speaker {
    way: Way,
    /// For tests on a PC that somebody uses: at no volume, and not shown in the mixer.
    #[cfg(test)]
    pub(super) is_muted: bool,
}

impl Speaker {
    pub(super) fn new(machine: &str, signals: Arc<Signals>) -> Self {
        Self {
            way: Way::new(eRender, machine, signals),
            #[cfg(test)]
            is_muted: false,
        }
    }

    /// Does what comes before a device is opened, for a program that has the right to only for a moment. Without it
    /// Windows shows it no device, and tells it that there is no default one any more. So it isn't asked to.
    pub(super) fn prepare(&mut self) -> std::result::Result<(), String> {
        self.way.watches = false;
        self.way.devices().map(|_| ()).map_err(|error| format!("Windows' sound: {error}"))
    }

    fn try_open(&mut self) -> Result<Playing> {
        #[cfg(not(test))]
        let more_flags = 0;
        #[cfg(test)]
        let more_flags = if self.is_muted { tests::UNSEEN } else { 0 };
        let client = self.way.open(SPEAKER_BUFFER, more_flags)?;
        // SAFETY: the client is set up, and the name outlives the call that takes it.
        unsafe {
            #[cfg(test)]
            if self.is_muted {
                tests::mute(&client)?;
            }
            let session: IAudioSessionControl = client.GetService()?;
            // The mixer is no worse without it.
            let title = HSTRING::from(format!("Guesthouse {}", self.way.machine));
            let _ = session.SetDisplayName(&title, std::ptr::null());
            let (frames, buffer) = (client.GetBufferSize()?, client.GetService::<IAudioRenderClient>()?);
            // Silence, so that it isn't empty when it starts.
            buffer.GetBuffer(frames)?;
            buffer.ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
            Ok(Playing { client: Running::new(client)?, buffer, frames })
        }
    }
}

impl Device for Speaker {
    type Stream = Playing;

    fn open(&mut self) -> std::result::Result<Playing, String> {
        self.try_open().map_err(|error| format!("the speaker: {error}"))
    }
}

pub(super) struct Playing {
    client: Running,
    buffer: IAudioRenderClient,
    frames: u32,
}

impl Stream for Playing {
    fn rest(&mut self) -> bool {
        self.client.stop().is_ok()
    }

    fn go_on(&mut self) -> std::result::Result<(), String> {
        self.client.start().map_err(|error| error.to_string())
    }

    fn exchange(&mut self, with: &mut dyn FnMut(&mut [u8])) -> std::result::Result<(), String> {
        let mut fill = || -> Result<()> {
            // SAFETY: Windows hands out `room` frames, which are ours until they are given back.
            unsafe {
                let room = self.frames.saturating_sub(self.client.0.GetCurrentPadding()?);
                if room != 0 {
                    let samples = self.buffer.GetBuffer(room)?;
                    with(slice::from_raw_parts_mut(samples, room as usize * FRAME_BYTES));
                    self.buffer.ReleaseBuffer(room, 0)?;
                }
            }
            Ok(())
        };
        fill().map_err(|error| error.to_string())
    }
}

/// The PC's microphone. Windows asks nobody before it is opened, so it is opened only while the guest records.
pub(super) struct Microphone(Way);

impl Microphone {
    pub(super) fn new(machine: &str, signals: Arc<Signals>) -> Self {
        Self(Way::new(eCapture, machine, signals))
    }

    fn try_open(&mut self) -> Result<Recording> {
        let client = self.0.open(MICROPHONE_BUFFER, 0)?;
        // SAFETY: the client is set up.
        let buffer = unsafe { client.GetService::<IAudioCaptureClient>()? };
        Ok(Recording { buffer, _client: Running::new(client)?, samples: Vec::new() })
    }
}

impl Device for Microphone {
    type Stream = Recording;

    fn open(&mut self) -> std::result::Result<Recording, String> {
        self.try_open().map_err(|error| format!("the microphone: {error}"))
    }
}

pub(super) struct Recording {
    buffer: IAudioCaptureClient,
    _client: Running,
    samples: Vec<u8>,
}

impl Stream for Recording {
    fn exchange(&mut self, with: &mut dyn FnMut(&mut [u8])) -> std::result::Result<(), String> {
        let mut take = || -> Result<()> {
            // SAFETY: Windows hands out `frames` frames, which are copied before they are given back.
            unsafe {
                while self.buffer.GetNextPacketSize()? != 0 {
                    let (mut heard, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                    self.buffer.GetBuffer(&raw mut heard, &raw mut frames, &raw mut flags, None, None)?;
                    let bytes = frames as usize * FRAME_BYTES;
                    self.samples.clear();
                    if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || heard.is_null() {
                        self.samples.resize(bytes, 0);
                    } else {
                        self.samples.extend_from_slice(slice::from_raw_parts(heard, bytes));
                    }
                    self.buffer.ReleaseBuffer(frames)?;
                    with(&mut self.samples);
                }
            }
            Ok(())
        };
        take().map_err(|error| error.to_string())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use windows::Win32::Media::Audio::{
        AUDCLNT_SESSIONFLAGS_DISPLAY_HIDE, AUDCLNT_STREAMFLAGS_NOPERSIST, IAudioStreamVolume, eCommunications,
    };

    pub(super) const UNSEEN: u32 = AUDCLNT_SESSIONFLAGS_DISPLAY_HIDE | AUDCLNT_STREAMFLAGS_NOPERSIST;

    /// This one stream's volume, which is no entry in the mixer.
    pub(super) fn mute(client: &IAudioClient) -> Result<()> {
        // SAFETY: the client is set up, and there is a volume for each of its channels, which are the device's
        // where Windows converts.
        unsafe {
            let volume: IAudioStreamVolume = client.GetService()?;
            let channels = volume.GetChannelCount()?;
            volume.SetAllVolumes(&vec![0.0; channels as usize])?;
            for channel in 0..channels {
                assert_eq!(volume.GetChannelVolume(channel)?, 0.0);
            }
            Ok(())
        }
    }

    #[test]
    fn only_another_default_device_of_its_own_kind_wakes_a_line() {
        let signals = Arc::new(Signals::new(Duration::ZERO).unwrap());
        let watcher: IMMNotificationClient = Watcher { flow: eRender, signals: Arc::clone(&signals) }.into();
        // As Windows calls it.
        let says = |flow, role| {
            // SAFETY: the watcher is whole, and the device's name ends in a zero.
            unsafe { watcher.OnDefaultDeviceChanged(flow, role, w!("a device")).unwrap() };
            signals.has_new_device.swap(false, Ordering::AcqRel)
        };
        assert!(says(eRender, eConsole));
        assert!(!says(eCapture, eConsole));
        assert!(!says(eRender, eCommunications));
    }

    #[test]
    fn each_machine_has_a_volume_of_its_own_that_stays_its_own() {
        assert_eq!(session_of(""), GUID::from_u128(0x6c62272e_07bb_0142_62b8_21756295c58d));
        assert_eq!(session_of("a"), GUID::from_u128(0xd228cb69_6f1a_8caf_7891_2b704e4a8964));
        assert_ne!(session_of("Work"), session_of("Games"));
    }
}
