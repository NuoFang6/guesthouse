// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A running guest's screen in another process, and that process's keyboard in the guest.

use std::arch::global_asm;

use serde_json::{Value, json};

use super::*;
use crate::devices::ramfb::windows_sink::tests::viewer::{LIMIT, OtherProcess, Seen, Viewer};
use crate::os::pipe_tests::{Client, new_name};
use crate::pci::xhci::tests::HidDriver;

const WIDTH: u32 = 128;
const HEIGHT: u32 = 100;
const STEP: u32 = 0x0001_0305;

// A firmware that sets up a picture as OVMF does: it finds `etc/ramfb` in the directory of fw_cfg and has that
// read a description. It fills the picture with a number that grows by `STEP`
// from pixel to pixel, and starts with the last byte that came on COM1. At a `q` it turns the machine off, and
// at an `r` it resets it.
global_asm!(
    ".section .rdata,\"dr\"",
    ".code16",
    "guesthouse_test_screen:",
    "cli",
    "cld",
    "xor ax, ax",
    "mov ds, ax",
    "mov es, ax",
    "mov ss, ax",
    "mov sp, 0x7000",
    // A call leaves the address of what is behind it, here the name to look for.
    "call 2f",
    ".asciz \"etc/ramfb\"",
    "2:",
    "pop bp",
    // The directory: a count, and for each file its size, its number, two bytes of nothing and its name.
    "mov dx, 0x510",
    "mov ax, 0x19",
    "out dx, ax",
    "inc dx",
    "mov di, 0x1000",
    "mov cx, 4",
    "rep insb",
    "2:",
    "mov di, 0x1000",
    "mov cx, 64",
    "rep insb",
    "mov si, bp",
    "mov di, 0x1008",
    "mov cx, 10",
    "3:",
    "mov al, cs:[si]",
    "cmp al, [di]",
    "jne 2b",
    "inc si",
    "inc di",
    "loop 3b",
    // The request at 0x2000: select that file and write, from 28 bytes at 0x3000. All of it is big-endian.
    "mov ax, [0x1004]",
    "mov [0x2000], ax",
    "mov word ptr [0x2002], 0x1800",
    "mov dword ptr [0x2004], 0x1c000000",
    "mov dword ptr [0x2008], 0",
    "mov dword ptr [0x200c], 0x00300000",
    // Address, format, flags, width, height, bytes in a row.
    "call 4f",
    ".byte 0, 0, 0, 0, 0, 2, 0, 0",
    ".ascii \"42RX\"",
    ".byte 0, 0, 0, 0",
    ".byte 0, 0, 0, {width}, 0, 0, 0, {height}, 0, 0, 2, 0",
    "4:",
    "pop si",
    "mov di, 0x3000",
    "mov cx, 28",
    "4:",
    "mov al, cs:[si]",
    "mov [di], al",
    "inc si",
    "inc di",
    "loop 4b",
    "mov dx, 0x514",
    "xor eax, eax",
    "out dx, eax",
    "mov dx, 0x518",
    "mov eax, 0x00200000",
    "out dx, eax",
    // Draw at 0x20000, starting with ebx.
    "xor ebx, ebx",
    "5:",
    "mov ax, 0x2000",
    "mov es, ax",
    "xor di, di",
    "mov cx, {pixels}",
    "mov eax, ebx",
    "6:",
    "stosd",
    "add eax, {step}",
    "loop 6b",
    // Wait for a byte.
    "7:",
    "mov dx, {com1} + 5",
    "in al, dx",
    "test al, 1",
    "jz 7b",
    "mov dx, {com1}",
    "in al, dx",
    "movzx ebx, al",
    "cmp al, 'q'",
    "je 8f",
    "cmp al, 'r'",
    "jne 5b",
    "mov dx, 0xcf9",
    "mov al, 6",
    "out dx, al",
    "hlt",
    "8:",
    "mov dx, {power}",
    "mov ax, 0x3400",
    "out dx, ax",
    "hlt",
    "guesthouse_test_screen_end:",
    ".code64",
    ".text",
    pixels = const WIDTH * HEIGHT,
    step = const STEP,
    com1 = const PORT_COM1_BASE,
    power = const PORT_PM_BASE + 4,
    width = const WIDTH,
    height = const HEIGHT,
);

unsafe extern "C" {
    static guesthouse_test_screen: u8;
    static guesthouse_test_screen_end: u8;
}

/// It is a page like that of [`firmware`].
fn drawing_firmware() -> Vec<u8> {
    // SAFETY: the two are the ends of the bytes above, which nobody writes to.
    let code = unsafe {
        let start = &raw const guesthouse_test_screen;
        std::slice::from_raw_parts(start, (&raw const guesthouse_test_screen_end).offset_from_unsigned(start))
    };
    let mut page = firmware();
    page[..0xff0].fill(0xf4);
    page[..code.len()].copy_from_slice(code);
    page
}

fn picture_after(byte: u8) -> Seen {
    let pixels = (0..WIDTH * HEIGHT).map(|n| u32::from(byte).wrapping_add(n.wrapping_mul(STEP))).collect();
    Seen { width: WIDTH, height: HEIGHT, pixels }
}

fn hear(client: &mut Client) -> Value {
    serde_json::from_str(&client.line().expect("an answer")).unwrap()
}

/// On a connection of its own, as an idle one is ended after a while.
fn ask(control: &std::ffi::OsStr, op: &str) {
    let mut control = Client::connect(control);
    control.say(&format!("{}\n", json!({"op": op})));
    assert_eq!(hear(&mut control), json!({"ok": true}));
}

/// A window's keyboard, once it has said what a window says first.
fn keyboard(name: &std::ffi::OsStr) -> Client {
    let mut keyboard = Client::connect(name);
    assert!(hear(&mut keyboard)["QMP"].is_object());
    keyboard.say("{\"execute\": \"qmp_capabilities\"}\n");
    assert_eq!(hear(&mut keyboard), json!({"return": {}}));
    keyboard
}

fn send(keyboard: &mut Client, events: &[Value]) {
    let request = json!({"execute": "input-send-event", "arguments": {"events": events}});
    keyboard.say(&format!("{request}\n"));
    assert_eq!(hear(keyboard), json!({"return": {}}));
}

fn key(name: &str, down: bool) -> Value {
    json!({"type": "key", "data": {"key": {"type": "qcode", "data": name}, "down": down}})
}

/// Press a key, by QEMU's name for it, and let it go.
fn press(keyboard: &mut Client, name: &str) {
    send(keyboard, &[key(name, true), key(name, false)]);
}

/// Ends the guest when a test fails, which would wait for it otherwise.
struct Ends(WhpVcpuRemote);

impl Drop for Ends {
    fn drop(&mut self) {
        self.0.request_shutdown(ExitReason::Quit);
    }
}

#[test]
fn a_guest_is_seen_and_typed_at_by_other_programs_through_a_pause_and_a_restart() {
    if WhpPartition::available().is_err() {
        eprintln!("skipped: no hypervisor");
        return;
    }
    let _turn = one_at_a_time();
    let folder = tempfile::tempdir().unwrap();
    let file = |name: &str| folder.path().join(name);
    std::fs::write(file("code.fd"), drawing_firmware()).unwrap();
    std::fs::write(file("vars.fd"), [0xff; 4096]).unwrap();
    let [frames, input, control] = [new_name(), new_name(), new_name()];
    let cfg = MachineConfig {
        cpus: 1,
        no_net: true,
        memory_mb: 64,
        code_path: file("code.fd"),
        vars_path: file("vars.fd"),
        frame_sock: Some(frames.clone().into()),
        input_sock: Some(input.clone().into()),
        vmm_sock: Some(control.clone().into()),
        ..MachineConfig::default()
    };
    let machine = WindowsMachine::new(&cfg).unwrap();
    end_after(&machine, 2 * LIMIT);
    let (end, _hung) = std::thread::scope(|scope| {
        let guest = scope.spawn(|| machine.run());
        let _ends = Ends(machine.vcpus.remote());
        let mut viewer = OtherProcess::start(&frames);
        viewer.wait_for(&picture_after(0));
        assert_eq!(viewer.ask("memory"), "false");
        let mut keys = keyboard(&input);
        press(&mut keys, "a");
        viewer.wait_for(&picture_after(b'a'));

        // One that comes while the guest is paused sees what it had drawn last.
        ask(&control, "stop");
        let mut viewer = OtherProcess::start(&frames);
        assert_eq!(viewer.ask("show"), picture_after(b'a').text());
        ask(&control, "cont");
        press(&mut keys, "b");
        viewer.wait_for(&picture_after(b'b'));

        press(&mut keys, "r");
        assert_eq!(hear(&mut keys)["event"], "RESET");
        viewer.wait_for(&picture_after(0));

        // One that hangs holds up neither the guest nor its end.
        let hung = Viewer::connect(&frames);
        for name in ["a", "b", "c", "d", "e", "q"] {
            press(&mut keys, name);
        }
        (guest.join().unwrap(), hung)
    });
    assert_eq!(end, ExitReason::PowerOff);
    let started = Instant::now();
    drop(machine);
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
}

/// A machine whose processors stand still, with the test as the guest's driver of what is at a USB port.
fn with_usb_port(port: u8, test: impl FnOnce(&mut Client, &mut HidDriver)) {
    if WhpPartition::available().is_err() {
        eprintln!("skipped: no hypervisor");
        return;
    }
    let _turn = one_at_a_time();
    let folder = tempfile::tempdir().unwrap();
    let file = |name: &str| folder.path().join(name);
    std::fs::write(file("code.fd"), firmware()).unwrap();
    std::fs::write(file("vars.fd"), [0xff; 4096]).unwrap();
    let input = new_name();
    let cfg = MachineConfig {
        cpus: 1,
        no_net: true,
        // The driver has its rings right behind the first GiB.
        memory_mb: 1025,
        code_path: file("code.fd"),
        vars_path: file("vars.fd"),
        xhci: Some(true),
        input_sock: Some(input.clone().into()),
        ..MachineConfig::default()
    };
    let machine = WindowsMachine::new(&cfg).unwrap();
    let mut driver = HidDriver::new(machine.board.xhci.clone().unwrap(), Arc::clone(&machine.mem), port);
    test(&mut keyboard(&input), &mut driver);
}

#[test]
fn keys_from_the_pipe_are_what_the_usb_keyboard_reports() {
    with_usb_port(1, |window, usb| {
        // Each change is a report of its own, or a quick key would be lost.
        send(window, &[key("shift", true), key("a", true), key("a", false), key("shift", false)]);
        for (shift, a) in [(2, 0), (2, 4), (2, 0), (0, 0)] {
            assert_eq!(usb.report::<8>(), [shift, 0, a, 0, 0, 0, 0, 0]);
        }
    });
}

#[test]
fn the_pointer_and_the_wheel_from_the_pipe_are_what_the_usb_tablet_reports() {
    let abs = |axis: &str, value: u32| json!({"type": "abs", "data": {"axis": axis, "value": value}});
    let button = |name: &str, down| json!({"type": "btn", "data": {"button": name, "down": down}});
    with_usb_port(2, |window, usb| {
        send(window, &[abs("x", 0x1234), abs("y", 0x7fff)]);
        assert_eq!(usb.report::<6>(), [0, 0x34, 0x12, 0xff, 0x7f, 0]);
        send(window, &[button("right", true)]);
        assert_eq!(usb.report::<6>(), [2, 0x34, 0x12, 0xff, 0x7f, 0]);
        send(window, &[button("right", false)]);
        assert_eq!(usb.report::<6>(), [0, 0x34, 0x12, 0xff, 0x7f, 0]);
        send(window, &[button("wheel-up", true), button("wheel-up", false)]);
        assert_eq!(usb.report::<6>(), [0, 0x34, 0x12, 0xff, 0x7f, 1]);
        send(window, &[button("wheel-down", true), button("wheel-down", false)]);
        assert_eq!(usb.report::<6>(), [0, 0x34, 0x12, 0xff, 0x7f, 0xff]);
    });
}

/// A real firmware, if `GUESTHOUSE_TEST_OVMF` names a folder with an `OVMF_CODE.fd` and an `OVMF_VARS.fd`: its menu
/// is on the screen, and goes along with the arrow keys of the USB keyboard. With `GUESTHOUSE_TEST_PICTURES`, a
/// folder too, what was seen is kept there.
#[test]
fn ovmf_shows_its_menu_and_takes_the_arrow_keys() {
    let (Ok(()), Some(ovmf)) = (WhpPartition::available(), std::env::var_os("GUESTHOUSE_TEST_OVMF")) else {
        eprintln!("skipped: no hypervisor, or no firmware named");
        return;
    };
    let _turn = one_at_a_time();
    let folder = tempfile::tempdir().unwrap();
    let vars = folder.path().join("vars.fd");
    std::fs::copy(Path::new(&ovmf).join("OVMF_VARS.fd"), &vars).unwrap();
    let [frames, input] = [new_name(), new_name()];
    let cfg = MachineConfig {
        cpus: 1,
        no_net: true,
        memory_mb: 512,
        code_path: Path::new(&ovmf).join("OVMF_CODE.fd"),
        vars_path: vars,
        // With a USB keyboard on it, as the apps ask for.
        xhci: Some(true),
        frame_sock: Some(frames.clone().into()),
        input_sock: Some(input.clone().into()),
        ..MachineConfig::default()
    };
    let machine = WindowsMachine::new(&cfg).unwrap();
    end_after(&machine, Duration::from_secs(180));
    std::thread::scope(|scope| {
        let guest = scope.spawn(|| machine.run());
        let ends = Ends(machine.vcpus.remote());
        let mut viewer = OtherProcess::start(&frames);
        let mut keys = keyboard(&input);
        let keep = |viewer: &mut OtherProcess, name: &str| {
            if let Some(folder) = std::env::var_os("GUESTHOUSE_TEST_PICTURES") {
                let path = Path::new(&folder).join(name);
                viewer.ask(&format!("keep {}", path.display()));
            }
        };
        // It finds nothing to start, and asks for a key.
        let asks = viewer.last_for(Duration::from_secs(8));
        keep(&mut viewer, "asks.bmp");
        press(&mut keys, "ret");
        let menu = viewer.last_for(Duration::from_secs(3));
        keep(&mut viewer, "menu.bmp");
        assert_ne!(menu, asks);
        // Not over the serial console, which OVMF listens to as well.
        assert!(machine.board.xhci.as_ref().unwrap().has_keyboard_ready());
        press(&mut keys, "ret");
        let setup = viewer.last_for(Duration::from_secs(3));
        keep(&mut viewer, "setup.bmp");
        assert_ne!(setup, menu);
        press(&mut keys, "down");
        let down = viewer.last_for(Duration::from_secs(2));
        keep(&mut viewer, "down.bmp");
        assert_ne!(down, setup);
        press(&mut keys, "up");
        assert_eq!(viewer.last_for(Duration::from_secs(2)), setup, "one key is one step");
        drop(ends);
        guest.join().unwrap();
    });
}
