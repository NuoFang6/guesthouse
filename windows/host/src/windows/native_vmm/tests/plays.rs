//! The sound of a machine from its guest on: a real guest drives its sound card, the real VMM passes on what it
//! plays, and the real player is started for that. All that is played is silence.

use super::*;
use kosm_bus_host::sound_player::DefaultSpeaker;
use std::process::Command;

const NAME: &str = "guesthouse-test-plays";
const PLAYING: &str = "guesthouse: playing\n";
/// Memory that the kernel is told to leave alone, for what the card reads: WSL's kernel has no driver for it.
const KEPT_FREE: u64 = 0x1000_0000;
/// Where the program has that, and the card's registers.
const MEMORY: u64 = 0x5000_0000;
const CARD: u64 = 0x6000_0000;
/// In that memory: the list of what is to be played, and four parts of 10 ms of it.
const SAMPLES: u64 = 0x1000;
const PART: u32 = 1920;

/// The code that writes `value` to `at`, with as many bytes as it has.
fn put(at: u64, value: &[u8]) -> Vec<u8> {
    let into: &[u8] = match value.len() {
        1 => &[0xc6, 0x00],
        2 => &[0x66, 0xc7, 0x00],
        4 => &[0xc7, 0x00],
        _ => unreachable!("no register is as long"),
    };
    // mov rax, at
    [&[0x48, 0xb8], &at.to_le_bytes()[..], into, value].concat()
}

/// Plays silence over and over, as a system's driver does, says so, and does nothing more for ever.
fn plays() -> Vec<u8> {
    let [write, open, mmap, write_at, pause, mkdir, mount] = [1, 2, 9, 18, 34, 83, 165];
    let mut data = Vec::new();
    let mut name = |text: &[u8]| {
        let at = guest::DATA_AT + data.len() as u64;
        data.extend(text);
        data.push(0);
        at
    };
    let (devices, dev, sysfs, sys) = (name(b"devtmpfs"), name(b"/dev"), name(b"sysfs"), name(b"/sys"));
    let settings = name(b"/sys/bus/pci/devices/0000:00:1b.0/config");
    let registers = name(b"/sys/bus/pci/devices/0000:00:1b.0/resource0");
    let memory = name(b"/dev/mem");
    // It answers, and reads memory by itself.
    let (on, playing) = (name(&[6, 0]), name(PLAYING.as_bytes()));
    // The first three are the console.
    let [settings_file, registers_file, memory_file] = [3, 4, 5];
    let mut code = guest::calls(&[
        (mount, &[devices, dev, devices, 0, 0]),
        (mkdir, &[sys, 0o755]),
        (mount, &[sysfs, sys, sysfs, 0, 0]),
        // To be read and written, and the last without a cache.
        (open, &[settings, 2]),
        (open, &[registers, 2]),
        (open, &[memory, 0o4_010_002]),
        (write_at, &[settings_file, on, 2, 4]),
        // Shared, and at this place. What is mapped of it is in r9, which is 0 at a program's start.
        (mmap, &[CARD, 0x1000, 3, 0x11, registers_file]),
    ]);
    code.extend([0x49, 0xb9]);
    code.extend(KEPT_FREE.to_le_bytes());
    code.extend(guest::calls(&[(mmap, &[MEMORY, 0x4000, 3, 0x11, memory_file])]));
    // Silence, whatever was there: rdi, rcx and al, and rep stosb.
    code.extend([&[0x48, 0xbf], &MEMORY.to_le_bytes()[..], &[0x48, 0xb9], &0x4000u64.to_le_bytes()].concat());
    code.extend([0x30, 0xc0, 0xf3, 0xaa]);
    for at in 0..4 {
        let entry = MEMORY + u64::from(at) * 16;
        let samples = (KEPT_FREE + SAMPLES) as u32 + at * PART;
        code.extend(put(entry, &samples.to_le_bytes()));
        code.extend(put(entry + 8, &PART.to_le_bytes()));
    }
    let mut set = |register: u64, value: &[u8]| code.extend(put(CARD + register, value));
    // Out of reset, and no interrupts, as nobody would take them.
    set(0x08, &1u32.to_le_bytes());
    set(0x20, &0u32.to_le_bytes());
    // The converter's format, and that it plays the stream with the tag 1.
    for command in [0x0022_0011u32, 0x0027_0610] {
        set(0x60, &command.to_le_bytes());
        set(0x68, &1u16.to_le_bytes());
    }
    // The first of the streams that play: its list, its length, the last entry, its format and its tag.
    let stream = 0x80 + 4 * 0x20;
    set(stream + 0x18, &(KEPT_FREE as u32).to_le_bytes());
    set(stream + 0x1c, &0u32.to_le_bytes());
    set(stream + 0x08, &(4 * PART).to_le_bytes());
    set(stream + 0x0c, &3u16.to_le_bytes());
    set(stream + 0x12, &0x0011u16.to_le_bytes());
    set(stream + 0x02, &[1 << 4]);
    set(stream, &[2]);
    code.extend(guest::calls(&[(write, &[1, playing, PLAYING.len() as u64]), (pause, &[])]));
    guest::program(&code, &data)
}

/// The players of this test's machine that run now. Another test has some of its own.
fn players() -> Vec<String> {
    let asks = format!(
        "Get-CimInstance Win32_Process -Filter \"ParentProcessId={} AND Name='{SOUND_HELPER}' \
         AND CommandLine LIKE '%--name%{NAME}%'\" | \
         ForEach-Object {{ \"$($_.ProcessId)\" }}",
        std::process::id()
    );
    let found = Command::new("powershell.exe").args(["-NoProfile", "-Command", &asks]).output().unwrap();
    assert!(found.status.success(), "{}", String::from_utf8_lossy(&found.stderr));
    String::from_utf8_lossy(&found.stdout).split_whitespace().map(str::to_owned).collect()
}

#[test]
fn a_guest_that_plays_is_heard_for_as_long_as_it_runs() {
    let folder = Folder::new("plays");
    let Some(helper) = built(SOUND_HELPER) else {
        skipped("guesthouse-kosm-helper isn't built");
        return;
    };
    if !matches!(DefaultSpeaker::new().and_then(|speaker| speaker.now()), Ok(Some(_))) {
        skipped("this PC has no speaker");
        return;
    }
    for_every_container(&helper);
    let settings = BootSettings { name: NAME.into(), ..real_settings(&folder) };
    let Some(mut ready) = real_with(&folder, plays(), settings, Some(helper), None) else { return };
    let kernels = ready.line.iter().position(|word| word == "--append").unwrap() + 1;
    ready.line[kernels].push(format!(" nokaslr memmap=1M${KEPT_FREE:#x}"));
    let watched = Watched::default();
    run_for_a_while(&watched, &ready, || {
        watched.wait_for(&Event::Guest(PLAYING.trim_end().into()));
        until("nothing plays it", || !players().is_empty());
        let first = players();
        assert_eq!(first.len(), 1);
        // Longer than a player stays that gets nothing to play, if that is asked for.
        let seconds = std::env::var("GH_TEST_PLAYS_SECONDS").ok().and_then(|text| text.parse().ok());
        thread::sleep(Duration::from_secs(seconds.unwrap_or(3)));
        assert_eq!(players(), first, "it is still the same one: {:?}", watched.log());
        watched.stop.store(true, Ordering::SeqCst);
        watched.wait_for(&Event::State(State::Stopping));
        thread::sleep(POLL * 5);
        watched.stop.store(true, Ordering::SeqCst);
    });
    until("the player goes on", || players().is_empty());
    let said = watched.log();
    assert!(!said.iter().any(|event| matches!(event, Event::Problem(_))), "{said:?}");
}
