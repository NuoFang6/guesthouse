// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! USB devices of ours in a Linux guest, with Linux's own drivers for them. WSL's kernel has none for the USB
//! controller, so this takes another: the folder in `GUESTHOUSE_TEST_USB_KERNEL` has it as `vmlinuz`, and
//! in `modules` what it needs for USB, disks and cameras, named in the order in which they are loaded. The camera's
//! pictures are this test's, or the made up ones of the `guesthouse-camera-helper` that `GUESTHOUSE_TEST_CAMERA_HELPER`
//! names, which is started once the guest films, as Guesthouse's service does it. The PC's camera has no part in it.

use super::*;
use guesthouse_jail::windows::name_handles;
use kosm_bus_host::camera::{HANDLES, HELLO, LONGEST_PACKET, PICTURE_BYTES, asked, in_parts, made_up};
use kosm_bus_host::packet_pipe::PacketPipe;
use std::ffi::OsStr;
use std::os::windows::io::AsRawHandle;
use std::process::Command;
use std::sync::Mutex;
use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};

const OPEN: u32 = 2;
const WRITE: u32 = 1;
const IOCTL: u32 = 16;
const READ_AT: u32 = 17;
const WRITE_AT: u32 = 18;
const SLEEP: u32 = 35;
const FSYNC: u32 = 74;
const MOUNT: u32 = 165;
const REBOOT: u32 = 169;
const LOAD_MODULE: u32 = 313;
const READ_WRITE: u64 = 2;

const MIB: usize = 1 << 20;
const STICK: usize = 8 * MIB;
const PICTURES: usize = 4;
const BEFORE: &str = "guesthouse: the camera is not used yet\n";
const AFTER: &str = "guesthouse: the camera is not used any more\n";
/// Longer than the VMM goes on asking for pictures once nobody waits for them.
const A_WHILE: Duration = Duration::from_millis(800);

/// A file's name and what is in it.
type Named = (String, Vec<u8>);

/// Linux's kernel and the modules it needs.
fn usb_kernel() -> Option<(PathBuf, Vec<Named>)> {
    let folder = PathBuf::from(std::env::var_os("GUESTHOUSE_TEST_USB_KERNEL")?);
    let mut modules: Vec<_> = std::fs::read_dir(folder.join("modules"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .map(|path| (path.file_name().unwrap().to_str().unwrap().to_owned(), std::fs::read(&path).unwrap()))
        .collect();
    modules.sort();
    Some((folder.join("vmlinuz"), modules))
}

impl Program {
    fn say(&mut self, text: &str) {
        let at = self.text(text);
        self.call(WRITE, &[1, at, text.len() as u64]);
    }

    fn sleep(&mut self, time: Duration) {
        let time = self.space(&[time.as_secs(), time.subsec_nanos().into()]);
        self.call(SLEEP, &[time, 0]);
    }

    /// Opens a device once it's there.
    fn open_when_there(&mut self, path: &str) {
        let path = self.text(path);
        let again = self.here();
        self.call(OPEN, &[path, READ_WRITE]);
        self.code.extend([0x48, 0x85, 0xc0]); // test rax, rax
        self.code.extend([0x79, 0]); // jns, to what comes after the jump back
        let from = self.here();
        self.sleep(Duration::from_millis(20));
        self.jump(again);
        self.code[from - 1] = (self.here() - from) as u8;
    }
}

fn words(list: &[u32]) -> Vec<u8> {
    list.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// Copies the stick's first MiB to its second, and puts [`PICTURES`] pictures of the camera after its fourth.
fn copies_and_films(modules: &[Named]) -> Vec<u8> {
    // As in Linux's `videodev2.h`.
    const SET_FORMAT: u64 = 0xc0d0_5605;
    const ASK_FOR_BUFFERS: u64 = 0xc014_5608;
    const QUEUE: u64 = 0xc058_560f;
    const TAKE: u64 = 0xc058_5611;
    const START: u64 = 0x4004_5612;
    const STOP: u64 = 0x4004_5613;
    const CAPTURE: u32 = 1;
    const OUR_MEMORY: u32 = 2;

    let mut program = Program::default();
    let (devices, folder, nothing) = (program.text("devtmpfs"), program.text("/dev"), program.text(""));
    program.call(MOUNT, &[devices, folder, devices, 0, 0]);
    // 0 to 2 are the console.
    let mut next = 3;
    for (name, _) in modules {
        let path = program.text(&format!("/{name}"));
        program.call(OPEN, &[path, 0]);
        program.call(LOAD_MODULE, &[next, nothing, 0]);
        next += 1;
    }
    let (stick, camera) = (next, next + 1);
    program.open_when_there("/dev/sda");
    program.open_when_there("/dev/video0");
    program.call(READ_AT, &[stick, Program::ROOM, MIB as u64, 0]);
    program.call(WRITE_AT, &[stick, Program::ROOM, MIB as u64, MIB as u64]);

    program.say(BEFORE);
    program.sleep(A_WHILE * 2);
    let mut format = words(&[CAPTURE, 0, 640, 480, u32::from_le_bytes(*b"YUYV"), 1]);
    format.resize(208, 0);
    let format = program.bytes(&format);
    let buffers = program.bytes(&words(&[PICTURES as u32, CAPTURE, OUR_MEMORY, 0, 0]));
    let kind = program.bytes(&words(&[CAPTURE]));
    let place = |n: usize| Program::ROOM + (n * MIB) as u64;
    program.call(IOCTL, &[camera, SET_FORMAT, format]);
    program.call(IOCTL, &[camera, ASK_FOR_BUFFERS, buffers]);
    let queued: Vec<_> = (0..PICTURES)
        .map(|n| {
            let mut buffer = vec![0; 88];
            buffer[..8].copy_from_slice(&words(&[n as u32, CAPTURE]));
            buffer[60..64].copy_from_slice(&words(&[OUR_MEMORY]));
            buffer[64..72].copy_from_slice(&place(n).to_le_bytes());
            buffer[72..76].copy_from_slice(&words(&[PICTURE_BYTES as u32]));
            program.bytes(&buffer)
        })
        .collect();
    for &buffer in &queued {
        program.call(IOCTL, &[camera, QUEUE, buffer]);
    }
    program.call(IOCTL, &[camera, START, kind]);
    // They are filled in their order.
    for &buffer in &queued {
        program.call(IOCTL, &[camera, TAKE, buffer]);
    }
    program.call(IOCTL, &[camera, STOP, kind]);
    program.say(AFTER);
    for n in 0..PICTURES {
        program.call(WRITE_AT, &[stick, place(n), PICTURE_BYTES as u64, ((4 + n) * MIB) as u64]);
    }
    program.call(FSYNC, &[stick]);
    program.sleep(A_WHILE * 3);
    program.say(GREETING);
    program.call(REBOOT, &[0xfee1_dead, 672_274_793, POWER_OFF]);
    program.elf()
}

/// Gives pictures while it's asked, and keeps when that was, until the VMM has gone.
fn give_pictures(pipe: &PacketPipe, asks: &Mutex<Vec<Instant>>) {
    let (mut packet, mut n) = ([0; LONGEST_PACKET], 0);
    while let Ok(Some(size @ 1..)) = pipe.receive(&mut packet, None) {
        let Some(of_use) = asked(&packet[..size]) else { continue };
        asks.lock().unwrap().push(Instant::now());
        n += 1;
        in_parts(of_use, &made_up(n), |part| {
            pipe.send_within(part, Duration::from_millis(250)).unwrap_or(false)
        });
    }
}

/// The same by the real helper, which ends with the VMM. It's handed the pipe with the first questions in it.
fn have_them_given(pipe: &PacketPipe, asks: &Mutex<Vec<Instant>>, program: &OsStr) {
    while pipe.waiting().unwrap() <= HELLO.len() {
        std::thread::sleep(Duration::from_millis(20));
    }
    asks.lock().unwrap().push(Instant::now());
    let handed = [pipe.for_a_helper().unwrap()];
    // SAFETY: the handle is open, and no memory is passed.
    let may =
        unsafe { SetHandleInformation(handed[0].as_raw_handle(), HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    assert_ne!(may, 0);
    let mut command = Command::new(program);
    let named = name_handles(HANDLES, &handed);
    let mut helper = command.args(["--handles", &named, "--made-up", "1"]).spawn().unwrap();
    drop(handed);
    assert!(helper.wait().unwrap().success(), "the helper ends with the VMM");
}

/// When the guest had said this.
fn once_said(console: &File, what: &str) -> Instant {
    let started = Instant::now();
    while !String::from_utf8_lossy(&all_of(console)).contains(what.trim_end()) {
        assert!(
            started.elapsed() < Duration::from_secs(100),
            "{}",
            String::from_utf8_lossy(&all_of(console))
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    Instant::now()
}

#[test]
fn linux_finds_our_usb_devices_and_films_only_while_a_program_does() {
    let Some((kernel, modules)) = usb_kernel() else {
        return skipped("GUESTHOUSE_TEST_USB_KERNEL names no kernel with drivers for USB");
    };
    in_a_folder(|place| {
        let (stick, files) = (place.folder.join("stick.img"), place.folder.join("initrd-usb"));
        let contents = [&disk_contents()[..MIB], &vec![0; STICK - MIB]].concat();
        std::fs::write(&stick, &contents).unwrap();
        let program = copies_and_films(&modules);
        std::fs::write(&files, initrd_with(program.clone(), &modules)).unwrap();
        let name = PathBuf::from(format!(r"\\.\pipe\guesthouse-test-usb-{}", std::process::id()));
        let helper = std::env::var_os("GUESTHOUSE_TEST_CAMERA_HELPER");
        let pipe = PacketPipe::serve(&name).unwrap();
        let asks = Mutex::new(Vec::new());
        let change = |cfg: &mut MachineConfig| {
            plain(HypervMode::Off, "")(cfg);
            (cfg.kernel, cfg.initrd) = (Some(kernel), Some(files));
            (cfg.usb_stick, cfg.camera_sock) = (Some(stick.clone()), Some(name));
        };
        let ended = std::thread::scope(|scope| {
            scope.spawn(|| {
                assert!(pipe.accept(Duration::from_secs(60)).unwrap());
                match &helper {
                    Some(program) => have_them_given(&pipe, &asks, program),
                    None => give_pictures(&pipe, &asks),
                }
            });
            boot_in(place, change, &[program], |_, console| {
                once_said(console, BEFORE);
                assert!(asks.lock().unwrap().is_empty(), "nobody films yet");
                let after = once_said(console, AFTER);
                once_said(console, GREETING);
                let asks = asks.lock().unwrap();
                assert!(asks.last().is_some_and(|last| *last < after + A_WHILE), "it goes on asking");
            })
        });
        let Some((log, ..)) = ended else { return };
        for device in ["Guesthouse Camera", "HID Keyboard", "HID Tablet", "[sda] Attached"] {
            assert!(log.contains(device), "no {device}\n{log}");
        }
        let left = std::fs::read(&stick).unwrap();
        assert!(left[..MIB] == contents[..MIB] && left[MIB..2 * MIB] == contents[..MIB], "{log}");
        let mut before = 0;
        for n in 0..PICTURES {
            let picture = &left[(4 + n) * MIB..][..PICTURE_BYTES];
            let number = u32::from_le_bytes(picture[..4].try_into().unwrap());
            assert!(number > before, "picture {n} is number {number}, after {before}\n{log}");
            assert!(picture == made_up(number), "picture {n} was changed on its way\n{log}");
            before = number;
        }
    });
}
