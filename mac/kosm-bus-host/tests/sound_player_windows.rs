// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The sound player in its jail, on this PC's own sound, with nothing but silence. And a stand-in for it, this
//! test itself in the same jail, that tries what the player must not be able to: to hear anything.

#![cfg(windows)]

use guesthouse_jail::windows::{Handles, Jail, Jailed, ToPlay, applied, name_handles, take_named};
use kosm_bus_host::packet_pipe::PacketPipe;
use kosm_bus_host::sound_player::{DefaultSpeaker, End, start};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Write};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr::null;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_NOPERSIST, AudioSessionStateActive, EDataFlow,
    IAudioCaptureClient, IAudioClient, IAudioRenderClient, IAudioSessionControl2, IAudioSessionManager2,
    IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX, eCapture, eConsole,
    eRender,
};
use windows::Win32::Security::{TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{Interface, Result};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_UILIMIT_READCLIPBOARD,
    JOBOBJECT_BASIC_UI_RESTRICTIONS, JobObjectBasicUIRestrictions, SetInformationJobObject,
};

const PLAYER: &str = env!("CARGO_BIN_EXE_guesthouse-kosm-helper");
/// The option of the stand-in, which is this program again.
const INSIDE: &str = "GH_TEST_SOUND_INSIDE";
/// The option of one that asks the mixer, with the ID of the process that it asks about.
const ASKS: &str = "GH_TEST_SOUND_ASKS";
/// The option of a program that starts a player where that can't have a job of its own.
const WITHOUT_A_JOB: &str = "GH_TEST_SOUND_WITHOUT_A_JOB";
/// The option of one that hangs, with the name of its pipe.
const HANGS: &str = "GH_TEST_SOUND_HANGS";
const LIMIT: Duration = Duration::from_secs(30);
const PLAY: u8 = 1;
/// 10 ms of 16-bit stereo at 48 kHz.
const PERIOD: Duration = Duration::from_millis(10);
const SILENCE: [u8; 4 + 1920] = {
    let mut packet = [0; 4 + 1920];
    packet[0] = PLAY;
    packet
};

/// Lets every container run a program of the test's own, as Windows does with one that is installed.
fn for_every_container(program: &Path) {
    let done = Command::new("icacls").arg(program).args(["/grant", "*S-1-15-2-2:(RX)"]).output().unwrap();
    assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stdout));
}

fn own_token() -> Arc<OwnedHandle> {
    let mut token = Default::default();
    // SAFETY: the pseudo-handle needs no closing, and the token is owned at once.
    Arc::new(unsafe {
        let rights = TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY;
        OpenProcessToken(GetCurrentProcess(), rights, &raw mut token).unwrap();
        OwnedHandle::from_raw_handle(token.0)
    })
}

fn devices() -> Result<IMMDeviceEnumerator> {
    // SAFETY: plain calls. COM may be there already, and goes with the process.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
    }
}

fn default(devices: &IMMDeviceEnumerator, flow: EDataFlow) -> Result<IMMDevice> {
    // SAFETY: a plain call.
    unsafe { devices.GetDefaultAudioEndpoint(flow, eConsole) }
}

fn has_a_speaker() -> bool {
    let has = devices().and_then(|devices| default(&devices, eRender)).is_ok();
    if !has {
        let _ = writeln!(io::stderr(), "skipped: this PC has no speaker");
    }
    has
}

/// Whether Windows has a sound of that process's running now, and what the mixer calls it.
fn in_the_mixer(process: u32) -> Result<Option<String>> {
    // SAFETY: plain calls on what Windows gave, whose name is copied before it goes.
    unsafe {
        let device = default(&devices()?, eRender)?;
        let sessions = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)?.GetSessionEnumerator()?;
        Ok((0..sessions.GetCount()?).find_map(|at| {
            let session: IAudioSessionControl2 = sessions.GetSession(at).ok()?.cast().ok()?;
            let is_its = session.GetProcessId().ok()? == process;
            (is_its && session.GetState().ok()? == AudioSessionStateActive)
                .then(|| session.GetDisplayName().unwrap().to_string().unwrap())
        }))
    }
}

/// Without its option it's nothing.
#[test]
fn the_mixer_is_asked() {
    if let Some(process) = std::env::var_os(ASKS) {
        println!("<{:?}>", in_the_mixer(process.to_str().unwrap().parse().unwrap()));
    }
}

struct Machine {
    vmm: Option<PacketPipe>,
    served: PacketPipe,
}

impl Machine {
    fn new(of: &str) -> Self {
        let name = PathBuf::from(format!(r"\\.\pipe\guesthouse-test-player-{of}-{}", std::process::id()));
        let served = PacketPipe::serve(&name).unwrap();
        let vmm = PacketPipe::connect(&name).unwrap();
        assert!(vmm.send(&[0; 4]).unwrap() && served.accept(Duration::ZERO).unwrap());
        Self { vmm: Some(vmm), served }
    }

    fn vmm(&self) -> &PacketPipe {
        self.vmm.as_ref().unwrap()
    }

    fn plays_silence_for(&self, time: Duration) {
        let started = Instant::now();
        while started.elapsed() < time {
            self.vmm().send(&SILENCE).unwrap();
            thread::sleep(PERIOD);
        }
    }

    /// Plays until that player is in the mixer, and gives what it's called there and how long that took. Windows refuses
    /// the mixer to a process now and then, and that for as long as it runs. So it's a new one that asks each time.
    fn is_heard_as(&self, player: &Jailed) -> std::result::Result<(String, Duration), String> {
        let started = Instant::now();
        let mut said = String::new();
        while started.elapsed() < LIMIT && player.try_wait().unwrap().is_none() {
            let mut asks = again("the_mixer_is_asked", ASKS, &player.id().to_string());
            let mut asks = asks.stdout(Stdio::piped()).spawn().unwrap();
            while asks.try_wait().unwrap().is_none() {
                self.plays_silence_for(PERIOD);
            }
            said = String::from_utf8(asks.wait_with_output().unwrap().stdout).unwrap();
            if let Some((_, name)) = said.split_once("<Ok(Some(\"") {
                return Ok((name.split('"').next().unwrap().to_owned(), started.elapsed()));
            }
        }
        Err(said)
    }

    fn player(&self, user: Option<Arc<OwnedHandle>>) -> (Jailed, io::PipeReader) {
        for_every_container(Path::new(PLAYER));
        start(Path::new(PLAYER), (7, "test"), user, &self.served).unwrap()
    }
}

fn ended(player: &Jailed, mut said: io::PipeReader) -> (Option<u32>, String) {
    let started = Instant::now();
    let mut code = None;
    while code.is_none() && started.elapsed() < LIMIT {
        code = player.try_wait().unwrap();
        thread::sleep(Duration::from_millis(5));
    }
    let _ = player.kill();
    let mut words = String::new();
    said.read_to_string(&mut words).unwrap();
    (code, words)
}

/// As the service has it: the VMM goes on whatever becomes of the player, and the next one takes over.
#[test]
fn the_player_plays_from_its_jail_and_another_one_goes_on_for_it() {
    if !has_a_speaker() {
        return;
    }
    let mut machine = Machine::new("plays");
    // The second as if for another user, by a token that is no less than this process's own.
    for user in [None, Some(own_token())] {
        machine.served.forget().unwrap();
        machine.plays_silence_for(Duration::from_millis(50));
        let (player, said) = machine.player(user);
        let (name, after) =
            machine.is_heard_as(&player).unwrap_or_else(|why| panic!("{why}, {:?}", ended(&player, said)));
        println!("heard {after:?} after it was started");
        assert_eq!(name, "Guesthouse test");
        machine.plays_silence_for(Duration::from_secs(1));
        assert_eq!(player.try_wait().unwrap(), None);
        assert!(machine.served.waiting().unwrap() <= 4 * SILENCE.len(), "it doesn't keep up");
        // It dies, and the VMM doesn't hear of it.
        player.kill().unwrap();
        player.wait().unwrap();
        assert!(machine.vmm().send(&SILENCE).unwrap());
    }
    let (player, said) = machine.player(None);
    machine.plays_silence_for(Duration::from_millis(500));
    machine.vmm = None;
    let gone = Instant::now();
    assert_eq!(ended(&player, said), (Some(End::Machine as u32), String::new()));
    assert!(gone.elapsed() < Duration::from_secs(5), "{:?}", gone.elapsed());

    // As the service ends it.
    let machine = Machine::new("dropped");
    let (player, mut said) = machine.player(None);
    machine.plays_silence_for(Duration::from_millis(500));
    drop(player);
    // This comes to its end only with the process.
    said.read_to_end(&mut Vec::new()).unwrap();
}

/// This program again, with only the test `name` and with `option`.
fn again(name: &str, option: &str, value: &str) -> Command {
    #[allow(clippy::disallowed_methods)] // this test itself
    let mut again = Command::new(std::env::current_exe().unwrap());
    again.args(["--exact", "--nocapture", name]).env(option, value);
    again
}

#[test]
fn a_player_that_windows_refuses_a_job_plays_all_the_same() {
    if !has_a_speaker() {
        return;
    }
    if std::env::var_os(WITHOUT_A_JOB).is_none() {
        let name = "a_player_that_windows_refuses_a_job_plays_all_the_same";
        let done = again(name, WITHOUT_A_JOB, "1").output().unwrap();
        let words = String::from_utf8_lossy(&done.stdout) + String::from_utf8_lossy(&done.stderr);
        assert!(done.status.success() && words.contains("it was heard without"), "{words}");
        return;
    }
    // Whatever this starts is in this job too, and Windows has no other inside of one with limits of this kind.
    // SAFETY: a job without a name, a structure of the class that is named, and a pseudo-handle for this process.
    // The job lasts as long as the process.
    unsafe {
        let job = CreateJobObjectW(null(), null());
        let limits =
            JOBOBJECT_BASIC_UI_RESTRICTIONS { UIRestrictionsClass: JOB_OBJECT_UILIMIT_READCLIPBOARD };
        let size = size_of_val(&limits) as u32;
        assert_ne!(
            SetInformationJobObject(job, JobObjectBasicUIRestrictions, (&raw const limits).cast(), size),
            0
        );
        assert_ne!(AssignProcessToJobObject(job, GetCurrentProcess().0), 0);
    }
    let mut machine = Machine::new("jobless");
    let (player, said) = machine.player(None);
    if let Err(why) = machine.is_heard_as(&player) {
        panic!("{why}, {:?}", ended(&player, said));
    }
    machine.vmm = None;
    let (code, words) = ended(&player, said);
    assert_eq!(code, Some(End::Machine as u32), "{words}");
    assert_eq!(words.matches("it has no job of its own").count(), 1, "{words}");
    println!("it was heard without");
}

/// Nothing from outside ends the player if the service is gone, and Windows' sound may hang.
#[test]
fn a_program_that_hangs_goes_with_the_other_end_of_its_pipe() {
    if let Some(name) = std::env::var_os(HANGS) {
        let pipe = Arc::new(PacketPipe::connect(Path::new(&name)).unwrap());
        pipe.end_with_it(Duration::from_secs(1), 77).unwrap();
        pipe.send(&[0; 4]).unwrap();
        loop {
            thread::park();
        }
    }
    let name = format!(r"\\.\pipe\guesthouse-test-hangs-{}", std::process::id());
    let served = PacketPipe::serve(Path::new(&name)).unwrap();
    let mut hangs =
        again("a_program_that_hangs_goes_with_the_other_end_of_its_pipe", HANGS, &name).spawn().unwrap();
    let came = served.accept(LIMIT).unwrap() && served.receive(&mut [0; 4], Some(LIMIT)).unwrap() == Some(4);
    thread::sleep(Duration::from_secs(2));
    let before = hangs.try_wait().unwrap();
    drop(served);
    let gone = Instant::now();
    while hangs.try_wait().unwrap().is_none() && gone.elapsed() < Duration::from_secs(5) {
        thread::sleep(PERIOD);
    }
    let _ = hangs.kill();
    assert!(came && before.is_none(), "{before:?}");
    assert_eq!(hangs.wait().unwrap().code(), Some(77));
}

#[test]
fn the_default_speaker_has_a_name_that_stays() {
    if !has_a_speaker() {
        return;
    }
    let speaker = DefaultSpeaker::new().unwrap();
    let name = speaker.now().unwrap().unwrap();
    assert!(name.starts_with("{0.0.0."), "{name}");
    assert_eq!(speaker.now().unwrap(), Some(name));
}

#[test]
fn what_no_vmm_sends_neither_breaks_the_player_nor_is_followed() {
    if !has_a_speaker() {
        return;
    }
    // Nothing that is a sound, half frames, a word of recording, and no end of it.
    let mut machine = Machine::new("odd");
    let (player, said) = machine.player(None);
    let mut halves = SILENCE.to_vec();
    halves.truncate(4 + 1919);
    let odd: [&[u8]; 7] =
        [&[0], &[PLAY], &[PLAY, 0, 0, 0], &[PLAY, 0, 0, 0, 0], &[2, 0, 0, 0], &[255; 300], &halves];
    let started = Instant::now();
    let mut lost = 0;
    while started.elapsed() < Duration::from_secs(2) {
        for packet in odd {
            lost += usize::from(!machine.vmm().send(packet).unwrap());
        }
    }
    assert!(lost > 0, "it read all that came");
    assert_eq!(player.try_wait().unwrap(), None);
    machine.vmm = None;
    assert_eq!(ended(&player, said).0, Some(End::Machine as u32));

    // One that is longer than any of a VMM's.
    let machine = Machine::new("long");
    let (player, said) = machine.player(None);
    machine.vmm().send(&vec![0; 20_000]).unwrap();
    let (code, words) = ended(&player, said);
    assert_eq!(code, Some(1), "{words}");
    assert!(words.contains("can't be read"), "{words}");
    // What is left of it goes, and the next one has a pipe as before.
    machine.served.forget().unwrap();
    assert_eq!(machine.served.waiting().unwrap(), 0);
    assert!(machine.vmm().send(&SILENCE).unwrap());
}

#[test]
fn in_the_players_jail_nothing_can_be_heard_once_the_speaker_is_open() {
    if !has_a_speaker() {
        return;
    }
    let program = std::env::current_exe().unwrap();
    for_every_container(&program);
    let folder = std::env::temp_dir().join(format!("gh-sound-jail-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let theirs = folder.join("theirs");
    fs::write(&theirs, "theirs").unwrap();
    for user in [None, Some(own_token())] {
        let jail = Jail::for_sound(8, user);
        let given = [jail.to_play().unwrap()];
        let option = name_handles(["speaker"], &given);
        let jail = jail.variable(INSIDE, option).variable("GH_TEST_THEIRS", &theirs);
        let (mut said, write) = io::pipe().unwrap();
        let handles = Handles {
            stdout: Some(write.try_clone().unwrap().into()),
            stderr: Some(write.into()),
            ..Handles::default()
        };
        let line = ["--exact", "--nocapture", "inside_the_jail"].map(OsStr::new);
        let inside = jail.spawn_with(&program, &line, handles, given.into()).unwrap();
        let mut words = String::new();
        said.read_to_string(&mut words).unwrap();
        let code = inside.wait().unwrap();
        print!("{words}");
        assert!(code == 0 && words.contains("all of it was tried"), "{code:#x}: {words}");
    }
    let _ = fs::remove_file(&theirs);
    let _ = fs::remove_dir(&folder);
}

/// Sets a stream up and doesn't start it, so that nothing is recorded where this is let do it.
fn set_up(client: &IAudioClient, more_flags: u32) -> Result<()> {
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 2,
        nSamplesPerSec: 48_000,
        nAvgBytesPerSec: 192_000,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_NOPERSIST | more_flags;
    // SAFETY: the format outlives the call.
    unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 1_000_000, 0, &raw const format, None) }
}

fn client(device: &IMMDevice) -> Result<IAudioClient> {
    // SAFETY: a plain call.
    unsafe { device.Activate(CLSCTX_ALL, None) }
}

/// The stand-in for the player. Without its option it's nothing.
#[test]
fn inside_the_jail() {
    let Some(option) = std::env::var_os(INSIDE) else { return };
    let is = applied();
    assert!(is.contained() && is.no_dynamic_code && is.no_child_processes, "{is:?}");
    let theirs = std::env::var_os("GH_TEST_THEIRS").unwrap();
    assert_eq!(fs::read(theirs).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    assert!(Command::new(std::env::current_exe().unwrap()).spawn().is_err());

    // SAFETY: the test handed it down for this.
    let [speaker] = unsafe { take_named("test", ["speaker"], option.to_str().unwrap()) }.unwrap();
    let all = devices().unwrap();
    assert!(default(&all, eRender).is_err(), "the right isn't the program's own");
    let (speakers, microphones, playing) = ToPlay::new(speaker)
        .once(|| {
            // Each twice: one that is used now, and one that is only kept.
            let two = |flow| [default(&all, flow), default(&all, flow)];
            let (speakers, microphones) = (two(eRender).map(Result::unwrap), two(eCapture).map(Result::ok));
            // Or the refusals below say nothing.
            assert!(microphones[0].as_ref().is_none_or(|microphone| client(microphone).is_ok()));
            let playing = client(&speakers[0]).unwrap();
            set_up(&playing, 0).unwrap();
            // SAFETY: the client is set up.
            unsafe { playing.Start() }.unwrap();
            (speakers, microphones, playing)
        })
        .unwrap();

    // What is open goes on, in silence.
    // SAFETY: Windows hands out the room it says it has, which is given back as silence.
    unsafe {
        let buffer: IAudioRenderClient = playing.GetService().unwrap();
        let size = playing.GetBufferSize().unwrap();
        let mut played = 0;
        for _ in 0..30 {
            let room = size - playing.GetCurrentPadding().unwrap();
            if room != 0 {
                buffer.GetBuffer(room).unwrap();
                buffer.ReleaseBuffer(room, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32).unwrap();
            }
            played += room;
            thread::sleep(PERIOD);
        }
        assert!(played > size + 4800, "{played}");
        playing.Stop().unwrap();
        playing.Start().unwrap();
    }

    let refused = |what: &str, client: Result<IAudioClient>| match client {
        Ok(_) => panic!("{what} can be opened"),
        Err(error) => assert_eq!(error.code(), E_ACCESSDENIED, "{what}"),
    };
    // On this thread and on a new one, with devices from before, and with new ones.
    if let [Some(used), Some(kept)] = &microphones {
        refused("the microphone", client(kept));
        // Windows has another word for this: the device isn't there any more.
        assert!(client(used).is_err());
    }
    refused("what the PC plays", client(&speakers[1]));
    assert!(client(&speakers[0]).is_err());
    // The client that is there can't become one that hears.
    assert!(set_up(&playing, AUDCLNT_STREAMFLAGS_LOOPBACK).is_err());
    // SAFETY: the client is set up.
    assert!(unsafe { playing.GetService::<IAudioCaptureClient>() }.is_err());
    let look = || {
        let all = devices().unwrap();
        [eCapture, eRender].map(|flow| default(&all, flow).and_then(|device| client(&device)).is_err())
    };
    assert_eq!((look(), thread::spawn(look).join().unwrap()), ([true; 2], [true; 2]));
    if microphones[0].is_none() {
        println!("this PC has no microphone, so only new ones were looked for");
    }
    println!("all of it was tried");
}
