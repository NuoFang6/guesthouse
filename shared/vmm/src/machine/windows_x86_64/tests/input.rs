// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A Linux guest on its own firmware, seen by several viewers and typed at by two of them. Linux's own drivers have
//! the USB keyboard, the tablet and the mouse, and a program of ours keeps all that they report. WSL's kernel has no
//! driver for the USB controller, so this takes another: the folder in `GUESTHOUSE_TEST_USB_KERNEL` has it as
//! `vmlinuz`, and in `modules` those for USB and its input devices, named in the order in which they are loaded.
//! The pictures are in memory, so this needs no graphics card.

use std::os::windows::io::IntoRawHandle;

use serde_json::{Value, json};

use super::firmware::{PROGRAM, boot_entry, built, changed, fat};
use super::screen::{Ends, hear, key, keyboard, press, send};
use super::*;
use crate::devices::ramfb::windows_sink::tests::memory::{Window, section};
use crate::devices::ramfb::windows_sink::tests::viewer::{Seen, Viewer};
use crate::os::pipe_tests::{Client, new_name};

const LIMIT: Duration = Duration::from_secs(120);
/// What Linux may take to report something, or to draw it.
const SOON: Duration = Duration::from_secs(10);
/// A picture that stays for so long is what the guest wants to show.
const REST: Duration = Duration::from_millis(400);
/// More than Linux makes of our devices.
const MOST_DEVICES: u64 = 8;
/// `struct input_event`: the time, a type, a code and a value.
const EVENT: usize = 24;
/// Of the type for keys and buttons, of that for steps, and of that for places.
const KEY: u16 = 1;
const STEP: u16 = 2;
const AT: u16 = 3;
/// A file's name and what is in it.
type Named = (String, Vec<u8>);
/// The HID usage of F24, with which this ends.
const F24: u32 = 0x7_0073;

impl Program {
    /// Goes on elsewhere if the last call gave nothing, or an error. [`Self::lands`] says where.
    fn unless_some(&mut self) -> usize {
        self.code.extend([0x48, 0x85, 0xc0]); // test rax, rax
        self.code.extend([0x0f, 0x8e, 0, 0, 0, 0]); // jle
        self.here()
    }

    /// The jump that ends at `from` comes here.
    fn lands(&mut self, from: usize) {
        let by = (self.here() - from) as i32;
        self.code[from - 4..from].copy_from_slice(&by.to_le_bytes());
    }
}

/// Writes what the input devices report to the serial port behind [`GREETING`], as [`events_in`] reads it, until F24.
/// Linux keeps few events for a program that is slow, as one is that waits for the serial port. So this is two
/// processes, with a file in memory between them.
fn keeps_input(modules: &[Named]) -> Vec<u8> {
    const READ: u32 = 0;
    const WRITE: u32 = 1;
    const OPEN: u32 = 2;
    const IOCTL: u32 = 16;
    const SLEEP: u32 = 35;
    const FORK: u32 = 57;
    const LOG: u32 = 103;
    const MOUNT: u32 = 165;
    const REBOOT: u32 = 169;
    const LOAD_MODULE: u32 = 313;
    const READ_WRITE: u64 = 2;
    const WRITE_NEW: u64 = 0o101;
    const NO_WAIT: u64 = 0o4000;
    const AT_ONCE: u64 = 64 * EVENT as u64;
    const SET_TERMINAL: u64 = 0x5402;
    const QUIET: u64 = 6;
    let mut program = Program::default();
    let (devices, folder, nothing) = (program.text("devtmpfs"), program.text("/dev"), program.text(""));
    program.call(MOUNT, &[devices, folder, devices, 0, 0]);
    // Ctrl+Alt+Del are keys like any other from here on, and restart nothing.
    program.call(REBOOT, &[0xfee1_dead, 672_274_793, 0]);
    // 0 to 2 are the console.
    let mut next = 3;
    for (name, _) in modules {
        let path = program.text(&format!("/{name}"));
        program.call(OPEN, &[path, 0]);
        program.call(LOAD_MODULE, &[next, nothing, 0]);
        next += 1;
    }
    // The screen's terminal shows what is typed while it's open.
    let terminal = program.text("/dev/tty1");
    program.call(OPEN, &[terminal, READ_WRITE | NO_WAIT]);
    let kept = program.text("/kept");
    program.call(OPEN, &[kept, WRITE_NEW, 0o600]);
    program.call(OPEN, &[kept, 0]);
    let (to_write, to_read) = (next + 1, next + 2);
    // Linux finds what is at the USB ports by and by.
    let found = program.space(&[4, 0]);
    program.call(SLEEP, &[found, 0]);
    for n in 0..MOST_DEVICES {
        let path = program.text(&format!("/dev/input/event{n}"));
        program.call(OPEN, &[path, NO_WAIT]);
    }
    // From here on the serial port has only what this program says, and that as it is: nothing is made of any byte,
    // at 115200 baud with 8 bits, and the kernel keeps its messages to itself.
    let as_it_is: Vec<u8> = [0u32, 0, 0o10_262, 0, 0].iter().flat_map(|flags| flags.to_le_bytes()).collect();
    let as_it_is = program.bytes(&[as_it_is, vec![0; 16]].concat());
    program.call(LOG, &[QUIET, 0, 0]);
    program.call(IOCTL, &[1, SET_TERMINAL, as_it_is]);
    let greeting = program.text(GREETING);
    program.call(WRITE, &[1, greeting, GREETING.len() as u64]);
    program.call(FORK, &[]);
    program.code.extend([0x48, 0x85, 0xc0]); // test rax, rax
    program.code.extend([0x0f, 0x85, 0, 0, 0, 0]); // jne, to what the first process does
    let first = program.here();

    // The second one, which never rests. Devices that aren't there have no number, and nothing is read from them.
    let again = program.here();
    let mut ends = Vec::new();
    for device in to_read + 1..=to_read + MOST_DEVICES {
        program.call(READ, &[device, Program::ROOM, AT_ONCE]);
        let none = program.unless_some();
        program.code.extend([0x48, 0x89, 0xc2]); // mov rdx, rax
        program.call(WRITE, &[to_write, Program::ROOM]);
        program.code.extend([0x81, 0x3c, 0x25]); // cmp dword ptr [the first event's value], F24
        program.code.extend((Program::ROOM as u32 + 20).to_le_bytes());
        program.code.extend(F24.to_le_bytes());
        program.code.extend([0x0f, 0x84, 0, 0, 0, 0]); // je, to the end
        ends.push(program.here());
        program.lands(none);
    }
    program.jump(again);
    ends.into_iter().for_each(|from| program.lands(from));
    program.call(REBOOT, &[0xfee1_dead, 672_274_793, POWER_OFF]);

    // The first one. The VMM puts whole lines into the console's file, so each part ends one.
    program.lands(first);
    let line = program.text("\n");
    let a_moment = program.space(&[0, 1_000_000]);
    let again = program.here();
    program.call(READ, &[to_read, Program::ROOM + 8, AT_ONCE]);
    let none = program.unless_some();
    program.code.extend([0x48, 0x89, 0x04, 0x25]); // mov [how many bytes these are], rax
    program.code.extend((Program::ROOM as u32).to_le_bytes());
    program.code.extend([0x48, 0x8d, 0x50, 8]); // lea rdx, [rax + 8]
    program.call(WRITE, &[1, Program::ROOM]);
    program.call(WRITE, &[1, line, 1]);
    program.jump(again);
    program.lands(none);
    program.call(SLEEP, &[a_moment, 0]);
    program.jump(again);
    program.elf()
}

/// What the guest's Linux said that its devices reported.
struct Reported {
    console: PathBuf,
    /// How many of them were looked at.
    seen: usize,
}

impl Reported {
    /// The next ones, once there are as many as these, which they have to be.
    fn are(&mut self, wanted: &[(u16, u16, i32)]) {
        let started = Instant::now();
        loop {
            let all = std::fs::read(&self.console).unwrap();
            let events = events_in(&all[after_greeting(&all).unwrap()..]);
            let events: Vec<_> = events
                .into_iter()
                // Not where one report ends, which HID usage a key was, or that a key is still held.
                .filter(|&(kind, _, value)| (KEY..=AT).contains(&kind) && (kind != KEY || value < 2))
                .collect();
            let new = &events[self.seen..];
            if new.len() >= wanted.len() || started.elapsed() > SOON {
                assert_eq!(new, wanted);
                self.seen = events.len();
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Where what comes after [`GREETING`] starts.
fn after_greeting(console: &[u8]) -> Option<usize> {
    let greeting = GREETING.as_bytes();
    Some(console.windows(greeting.len()).position(|part| part == greeting)? + greeting.len())
}

/// The type, code and value of each, from what [`keeps_input`] says of them: a length and that many bytes in a line.
fn events_in(mut said: &[u8]) -> Vec<(u16, u16, i32)> {
    let mut events = Vec::new();
    while let Some((length, rest)) = said.split_first_chunk() {
        let Some((some, rest)) = rest.split_at_checked(u64::from_le_bytes(*length) as usize) else { break };
        events.extend(some.as_chunks::<EVENT>().0.iter().map(|event| {
            let number = |at: usize| u16::from_le_bytes([event[at], event[at + 1]]);
            (number(16), number(18), i32::from_le_bytes(event[20..].try_into().unwrap()))
        }));
        said = rest.get(1..).unwrap_or_default();
    }
    events
}

/// Has them show pictures until all have the same one, and it isn't `before`.
fn same_for(viewers: &mut [Viewer], before: Option<&Seen>) -> Seen {
    let started = Instant::now();
    loop {
        let rests: Vec<_> = viewers
            .iter_mut()
            .map(|viewer| {
                while viewer.show_within(REST).is_ok() {}
                viewer.shown_from_memory().map(|(seen, ..)| seen)
            })
            .collect();
        if let Some(seen) = &rests[0]
            && rests.iter().all(|other| other.as_ref() == Some(seen))
            && before != Some(seen)
            && seen.pixels.iter().any(|pixel| *pixel != seen.pixels[0])
        {
            return seen.clone();
        }
        assert!(started.elapsed() < SOON * 3, "they don't come to the same new picture");
    }
}

/// With `GUESTHOUSE_TEST_PICTURES`, a folder, what was seen is kept there.
fn keep(seen: &Seen, name: &str) {
    if let Some(folder) = std::env::var_os("GUESTHOUSE_TEST_PICTURES") {
        std::fs::write(Path::new(&folder).join(name), seen.bitmap()).unwrap();
    }
}

fn said(client: &mut Client, command: &Value) -> Value {
    client.say(&format!("{command}\n"));
    hear(client)
}

/// Says that the person is in this client's window, or no longer.
fn typed_in(client: &mut Client, is_so: bool) {
    let name = if is_so { "guesthouse-input-now" } else { "guesthouse-input-later" };
    let answer = said(client, &json!({"execute": "qmp_capabilities", "arguments": {"enable": [name]}}));
    assert_eq!(answer, json!({"return": {}}));
}

/// Has the buttons and the wheel on the tablet, or on the mouse.
fn use_pointer(client: &mut Client, name: &str) {
    let list = said(client, &json!({"execute": "query-mice"}));
    let index = list["return"].as_array().unwrap().iter().find(|mouse| mouse["name"] == name).unwrap();
    let line = format!("mouse_set {}", index["index"]);
    let set = json!({"execute": "human-monitor-command", "arguments": {"command-line": line}});
    assert!(said(client, &set)["error"].is_null());
}

fn is_refused(client: &mut Client, events: &[Value]) -> bool {
    let send = json!({"execute": "input-send-event", "arguments": {"events": events}});
    said(client, &send)["error"]["class"] == "DeviceNotActive"
}

/// Each key by QEMU's name or number, and Linux's own number for what then comes from the USB keyboard.
fn keys_of_all_kinds() -> Vec<(Value, u16)> {
    let named = |name: String| json!({"type": "qcode", "data": name});
    let number = |number: u32| json!({"type": "number", "data": number});
    let mut keys: Vec<_> = (13..24).map(|n| (named(format!("f{n}")), 170 + n)).collect();
    // Next, calculator, play, stop, previous and mute, then the volume, twice.
    keys.extend(
        [(0x99, 163), (0xa1, 140), (0xa2, 164), (0xa4, 166), (0x90, 165)].map(|(n, c)| (number(n), c)),
    );
    keys.extend([(0xa0, 113), (0xae, 114), (0xb0, 115), (0xb0, 115)].map(|(n, c)| (number(n), c)));
    // Print Screen, Pause, the Windows key, the menu key, and the one beside the left Shift.
    keys.extend([(0xb7, 99), (0xc6, 119), (0xdb, 125), (0xdd, 127), (86, 86)].map(|(n, c)| (number(n), c)));
    keys
}

fn types_and_points(window: &mut Client, reported: &mut Reported) {
    for (name, code) in keys_of_all_kinds() {
        let event = |down| json!({"type": "key", "data": {"key": name, "down": down}});
        send(window, &[event(true), event(false)]);
        reported.are(&[(KEY, code, 1), (KEY, code, 0)]);
    }
    let all = ["ctrl", "alt", "delete"];
    send(window, &all.map(|name| key(name, true)));
    send(window, &all.map(|name| key(name, false)));
    let down = [29, 56, 111].map(|code| (KEY, code, 1));
    let up = [29, 56, 111].map(|code| (KEY, code, 0));
    reported.are(&[down, up].concat());

    let button = |name: &str, down| json!({"type": "btn", "data": {"button": name, "down": down}});
    let moved = |kind: &str, axis: &str, by: i32| json!({"type": kind, "data": {"axis": axis, "value": by}});
    send(window, &[moved("abs", "x", 1000), moved("abs", "y", 2000)]);
    reported.are(&[(AT, 0, 1000), (AT, 1, 2000)]);
    // The captured pointer: nothing has a place, and the buttons are the mouse's.
    use_pointer(window, "QEMU HID Mouse");
    send(window, &[moved("rel", "x", 25), moved("rel", "y", -7)]);
    reported.are(&[(STEP, 0, 25), (STEP, 1, -7)]);
    // Further than one report of a mouse can say.
    send(window, &[moved("rel", "x", -300)]);
    reported.are(&[(STEP, 0, -127), (STEP, 0, -127), (STEP, 0, -46)]);
    for (name, code) in [("left", 272), ("right", 273), ("middle", 274), ("side", 275), ("extra", 276)] {
        send(window, &[button(name, true), button(name, false)]);
        reported.are(&[(KEY, code, 1), (KEY, code, 0)]);
    }
    send(window, &[button("wheel-down", true), button("wheel-down", false)]);
    // Linux says each step of a wheel in two ways.
    reported.are(&[(STEP, 8, -1), (STEP, 11, -120)]);
    use_pointer(window, "QEMU HID Tablet");
    send(window, &[moved("abs", "x", 3000)]);
    reported.are(&[(AT, 0, 3000)]);
}

/// Linux's kernel and the modules it needs.
fn usb_kernel() -> Option<(Vec<u8>, Vec<Named>)> {
    let Some(folder) = std::env::var_os("GUESTHOUSE_TEST_USB_KERNEL").map(PathBuf::from) else {
        skipped("GUESTHOUSE_TEST_USB_KERNEL names no kernel with drivers for USB");
        return None;
    };
    let mut modules: Vec<_> = std::fs::read_dir(folder.join("modules"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .map(|path| (path.file_name().unwrap().to_str().unwrap().to_owned(), std::fs::read(&path).unwrap()))
        .collect();
    modules.sort();
    Some((std::fs::read(folder.join("vmlinuz")).unwrap(), modules))
}

#[test]
fn linux_is_seen_by_several_viewers_and_hears_the_one_that_has_the_input() {
    let (Some(code), Some(vars)) = (built("OVMF_CODE.fd"), built("OVMF_VARS.fd")) else { return };
    let Some((kernel, modules)) = usb_kernel() else { return };
    let _turn = one_at_a_time();
    let folder = tempfile::tempdir().unwrap();
    let file = |name: &str| folder.path().join(name);
    let command_line = r"initrd=\INITRD console=tty0 console=ttyS0 vt.global_cursor_default=0 panic=-1";
    std::fs::write(file("vars.fd"), changed(&vars, |all| boot_entry(all, command_line))).unwrap();
    let first = initrd_with(keeps_input(&modules), &modules);
    let system =
        disk(&file("disk.img"), &fat(&[(PROGRAM, &kernel), ("INITRD", &first)]), DiskController::Nvme);
    let (frames, input, pictures) = (new_name(), new_name(), section());
    let cfg = MachineConfig {
        cpus: 2,
        memory_mb: 512,
        no_net: true,
        code_path: code,
        uefi_vars: Some(file("vars.fd")),
        disks: vec![system],
        disk_cow: DiskCowMode::Off,
        console_log: Some(file("console.log")),
        xhci: Some(true),
        frame_sock: Some(frames.clone().into()),
        frame_memory: Some(pictures.try_clone().unwrap().into_raw_handle() as usize),
        input_sock: Some(input.clone().into()),
        ..MachineConfig::default()
    };
    let machine = WindowsMachine::new(&cfg).unwrap();
    end_after(&machine, LIMIT);
    let end = std::thread::scope(|scope| {
        let guest = scope.spawn(|| machine.run());
        let _ends = Ends(machine.vcpus.remote());
        let viewer = || Viewer::connect_with(&frames, Window::of(&pictures));
        let mut viewers = [viewer(), viewer()];
        let started = Instant::now();
        while after_greeting(&std::fs::read(file("console.log")).unwrap()).is_none() {
            assert!(started.elapsed() < LIMIT, "Linux doesn't start");
            std::thread::sleep(Duration::from_millis(50));
        }
        let quiet = same_for(&mut viewers, None);
        keep(&quiet, "quiet.bmp");
        // One that never looks at what it is sent holds up none of what comes now, and there is no room for a fourth.
        let _hung = viewer();
        assert!(Client::try_connect(&frames).is_err());

        let mut reported = Reported { console: file("console.log"), seen: 0 };
        let (mut program, mut window) = (keyboard(&input), keyboard(&input));
        press(&mut program, "h");
        reported.are(&[(KEY, 35, 1), (KEY, 35, 0)]);
        let typed = same_for(&mut viewers, Some(&quiet));
        // The person's window takes the input, and what the other held is let go.
        send(&mut program, &[key("shift", true)]);
        typed_in(&mut window, true);
        reported.are(&[(KEY, 42, 1), (KEY, 42, 0)]);
        assert!(is_refused(&mut program, &[key("a", true), key("a", false)]));
        press(&mut window, "i");
        reported.are(&[(KEY, 23, 1), (KEY, 23, 0)]);
        let both = same_for(&mut viewers, Some(&typed));
        keep(&both, "typed.bmp");
        types_and_points(&mut window, &mut reported);
        // Out of the window with a key down, as with Alt+Tab, and the other one's turn again.
        send(&mut window, &[key("alt", true)]);
        typed_in(&mut window, false);
        reported.are(&[(KEY, 56, 1), (KEY, 56, 0)]);
        assert!(is_refused(&mut window, &[key("a", true)]));
        press(&mut program, "x");
        reported.are(&[(KEY, 45, 1), (KEY, 45, 0)]);
        // A window that goes, with a key down.
        typed_in(&mut window, true);
        send(&mut window, &[key("b", true)]);
        drop(window);
        reported.are(&[(KEY, 48, 1), (KEY, 48, 0)]);
        keep(&same_for(&mut viewers, Some(&both)), "end.bmp");
        press(&mut program, "f24");
        guest.join().unwrap()
    });
    drop(machine);
    let log = String::from_utf8_lossy(&std::fs::read(file("console.log")).unwrap()).into_owned();
    if let Some(keep) = std::env::var_os("GUESTHOUSE_TEST_CONSOLE") {
        std::fs::write(keep, &log).unwrap();
    }
    assert_eq!(end, ExitReason::PowerOff, "{log}");
}
