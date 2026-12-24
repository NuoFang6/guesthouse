// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A Linux guest as the service runs one: from firmware, on disks with a snapshot, with a network, a screen and
//! sound, in a VMM that is in its container. All it isn't let at there comes from outside of it, which is this
//! test.

use std::os::windows::io::AsRawHandle;

use kosm_bus_host::NetHostFwd;
use kosm_bus_host::net::{NetHelperSetup, StartedNetHelper, start_net_helper};
use kosm_bus_host::packet_pipe::PacketPipe;
use serde_json::{Value, json};

use super::super::firmware::{PROGRAM, allow, boot_entry, built, changed, fat, hash};
use super::super::screen::{hear, keyboard, press};
use super::*;
use crate::devices::ramfb::windows_sink::tests::memory::{Window, section};
use crate::devices::ramfb::windows_sink::tests::viewer::Viewer;
use crate::machine::cli::CliParseOutcome;
use crate::machine::windows_x86_64::net_tests::{Guest, LISTENS, PART, PORT, connect, there_and_back};
use crate::os::pipe_tests::Client;
use crate::pci::hda::tests::{Driver, pattern};
use crate::storage::vhdx_by_windows::{New, make, read_by_windows, written_by_windows};

/// The VMM's options are in this file, and the path of a file that isn't the machine's.
const LINE: &str = "line.json";
/// Memory that the kernel is told to leave alone, for the driver of the sound card: WSL's kernel has none.
const KEPT_FREE: u64 = 0x1000_0000;
const COMMAND_LINE: &str = r"initrd=\INITRD console=ttyS0 panic=-1 nokaslr memmap=1M$0x10000000";
/// How long the VMM may take, in all.
const LIMIT: Duration = Duration::from_secs(150);

/// The VMM's process.
pub(super) fn child(folder: &Path) {
    let line: Value = serde_json::from_slice(&std::fs::read(folder.join(LINE)).unwrap()).unwrap();
    let theirs = PathBuf::from(line["theirs"].as_str().unwrap());
    let options = line["options"].as_array().unwrap().iter().map(|option| option.as_str().unwrap());
    let CliParseOutcome::Run(cfg) = MachineConfig::parse_args(options).unwrap() else { panic!("{line}") };
    is_kept_from(&theirs);
    let console = File::open(cfg.console_log.as_ref().unwrap()).unwrap();
    let machine = Machine::open(&cfg).unwrap();
    is_kept_from(&theirs);

    let (card, mem) = (machine.sound.clone().unwrap(), Arc::clone(&machine.mem));
    let driver = Driver { card, mem, base: KEPT_FREE };
    let over = std::sync::atomic::AtomicBool::new(false);
    let is_over = || over.load(std::sync::atomic::Ordering::Relaxed);
    let end = std::thread::scope(|scope| {
        scope.spawn(|| {
            while !String::from_utf8_lossy(&all_of(&console)).contains(LISTENS.trim_end()) {
                if is_over() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            driver.play(&pattern());
        });
        let end = machine.run();
        over.store(true, std::sync::atomic::Ordering::Relaxed);
        end
    });
    drop((driver, machine));
    assert_eq!(end, ExitReason::PowerOff);
}

/// A file of the user's that nobody let this machine at.
fn is_kept_from(theirs: &Path) {
    let denied = Err(io::ErrorKind::PermissionDenied);
    assert_eq!(File::open(theirs).map(drop).map_err(|e| e.kind()), denied);
    assert_eq!(File::options().append(true).open(theirs).map(drop).map_err(|e| e.kind()), denied);
    assert_eq!(std::fs::remove_file(theirs).map_err(|e| e.kind()), denied);
    assert!(std::fs::read_dir(theirs.parent().unwrap()).is_err());
}

/// The other end of the sound's pipe. Returns once it has heard all of `expected` in one piece.
fn listen(pipe: &PacketPipe, expected: &[u8]) {
    let (mut packet, mut heard) = ([0; 8192], Vec::new());
    // What came while the test did something else may have been too much for the pipe.
    while !heard.windows(expected.len()).any(|part| part == expected) {
        assert!(heard.len() < 20 * expected.len(), "it isn't what the guest plays");
        let size = pipe.receive(&mut packet, Some(Duration::from_secs(20))).unwrap();
        let size = size.unwrap_or_else(|| panic!("silence after {} bytes", heard.len()));
        assert_ne!(size, 0, "the VMM is gone after {} bytes", heard.len());
        // The first one only says that the VMM is there.
        if packet[0] == 1 {
            heard.extend_from_slice(&packet[4..size]);
        }
    }
}

#[test]
fn linux_has_disks_a_network_a_screen_and_sound_in_a_container() {
    let (Some(code), Some(vars)) = (built("OVMF_CODE.fd"), built("OVMF_VARS.secboot.fd")) else { return };
    let Some(kernel) = kernel() else {
        skipped("no kernel to boot");
        return;
    };
    let _turn = one_at_a_time();
    let (folder, elsewhere) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let file = |name: &str| folder.path().join(name);
    let theirs = elsewhere.path().join("letter.txt");
    std::fs::write(&theirs, "for nobody else").unwrap();

    // Its disks: what it starts from, what it copies, and where to, which is made on a snapshot.
    let mut guest = Guest::new();
    guest.copy_the_disk();
    guest.listen();
    guest.answer(PART);
    guest.hang_up();
    let kernel = std::fs::read(kernel).unwrap();
    let first = initrd(guest.end(POWER_OFF));
    std::fs::write(file("start.img"), fat(&[(PROGRAM, &kernel), ("INITRD", &first)])).unwrap();
    let new = || New { block: 1 << 20, sector: 512, ..New::default() };
    let old = vec![0xa5; DISK];
    written_by_windows(&file("from.vhdx"), &disk_contents(), new());
    written_by_windows(&file("snapshot.vhdx"), &old, new());
    make(&file("to.vhdx"), &New { parent: Some(&file("snapshot.vhdx")), ..New::default() });
    std::fs::copy(code, file("code.fd")).unwrap();
    let vars = changed(&vars, |variables| {
        allow(variables, &[hash(&kernel)]);
        boot_entry(variables, COMMAND_LINE);
    });
    std::fs::write(file("vars.fd"), &vars).unwrap();
    for name in ["console.log", LINE] {
        std::fs::write(file(name), "").unwrap();
    }

    let read_only = ["code.fd", "start.img", "from.vhdx", "snapshot.vhdx", LINE];
    let jail =
        read_only.iter().fold(Jail::for_machine(machine(), MEMORY), |jail, name| jail.reads(&file(name)));
    let jail =
        ["vars.fd", "to.vhdx", "console.log"].iter().fold(jail, |jail, name| jail.changes(&file(name)));

    // What it can't have by itself in there: the network, the sound, and Direct3D for the picture.
    let MachineConfig { mac, mtu, .. } = MachineConfig::default();
    let host_fwds = vec![NetHostFwd { host_port: 0, guest_port: PORT, udp: false }];
    let setup = NetHelperSetup { mac, mtu: mtu.into(), host_loopback: false, host_only: false, host_fwds };
    let program = HelperNetCard::this_program().unwrap();
    let StartedNetHelper { helper, ports, for_vmm, .. } =
        start_net_helper(&program, &setup, machine()).unwrap();
    let (mut handles, network) = for_vmm.into_parts();
    let sound = format!(r"\\.\pipe\guesthouse-test-whole-{}", std::process::id());
    let speaker = PacketPipe::serve_for(sound.as_ref(), Some(&jail.sid().unwrap().parse().unwrap())).unwrap();
    let pictures = section();
    let window = Window::of(&pictures);
    let memory = (pictures.as_raw_handle() as usize).to_string();
    handles.push(pictures);

    let path = |name: &str| file(name).display().to_string();
    let disk = |name: &str, read_only: bool, controller: &str| {
        json!({"path": path(name), "read_only": read_only, "controller": controller}).to_string()
    };
    let names = ["control", "serial", "input", "frames"];
    let [control, serial, input, frames] = names.map(|name| format!(r"\\.\pipe\LOCAL\{name}"));
    let options = [
        ["--cpus", "2"],
        ["--memory-mb", "512"],
        ["--code", &path("code.fd")],
        ["--uefi-vars", &path("vars.fd")],
        ["--disk-spec", &disk("from.vhdx", true, "virtio")],
        ["--disk-spec", &disk("to.vhdx", false, "nvme")],
        ["--disk-spec", &disk("start.img", true, "virtio")],
        ["--net-helper-handles", &network],
        ["--xhci", "1"],
        ["--tpm-builtin", "1"],
        ["--console-log", &path("console.log")],
        ["--vmm-sock", &control],
        ["--serial-sock", &serial],
        ["--input-sock", &input],
        ["--frame-sock", &frames],
        ["--frame-memory", &memory],
        ["--sound-sock", &sound],
        ["--require-sandbox", "1"],
    ];
    let line = json!({"options": options.concat(), "theirs": theirs});
    std::fs::write(file(LINE), line.to_string()).unwrap();

    let said = tempfile::tempfile().unwrap();
    let [out, err] = [said.try_clone().unwrap(), said.try_clone().unwrap()];
    let standard = Handles { stdin: None, stdout: Some(out.into()), stderr: Some(err.into()) };
    let (program, arguments) = (std::env::current_exe().unwrap(), for_child("whole stack", folder.path()));
    let vmm = jail.spawn_with(&program, &arguments.each_ref().map(OsStr::new), standard, handles).unwrap();
    let words = || String::from_utf8_lossy(&all_of(&said)).into_owned();
    let started = Instant::now();
    let [control, serial, input, frames] = names.map(|name| jail.pipe(name).unwrap());

    let mut control = loop {
        std::thread::sleep(Duration::from_millis(20));
        match Client::try_connect(control.as_ref()) {
            Ok(control) => break control,
            Err(e) if vmm.try_wait().unwrap().is_some() || started.elapsed() > LIMIT => {
                panic!("nobody serves the control pipe ({e}):\n{}", words());
            }
            Err(_) => {}
        }
    };
    let mut ask = |request: Value| {
        control.say(&format!("{request}\n"));
        hear(&mut control)
    };
    let mut status = ask(json!({"op": "status"}));
    while status["sandbox"] == "unknown" {
        status = ask(json!({"op": "status"}));
    }
    assert_eq!(status["sandbox"], "applied", "{status}");
    let refused = ask(json!({"op": "disc_change", "path": theirs}));
    assert!(refused["error"].as_str().unwrap().contains("in its sandbox"), "{refused}");

    // The firmware's screen, read out of the memory.
    let mut serial = Client::connect(serial.as_ref());
    let mut viewer = Viewer::connect_with(frames.as_ref(), window);
    let picture = loop {
        let seen = viewer.show();
        if seen.pixels.iter().any(|pixel| pixel & 0xff_ffff != 0) {
            break seen;
        }
    };
    assert!(picture.width >= 640 && picture.height >= 480, "{}x{}", picture.width, picture.height);
    press(&mut keyboard(input.as_ref()), "a");

    serial.line_with(LISTENS.trim_end());
    listen(&speaker, &pattern());
    there_and_back(&connect(ports[0].0), &disk_contents()[..PART]);
    let end = loop {
        if let Some(code) = vmm.try_wait().unwrap() {
            break code;
        }
        if started.elapsed() > LIMIT {
            vmm.kill().unwrap();
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let log = String::from_utf8_lossy(&std::fs::read(file("console.log")).unwrap()).into_owned();
    let words = words();
    assert_eq!(end, 0, "{words}\n{log}");
    assert!(words.contains("sandbox=applied container=yes "), "{words}");
    assert!(log.contains("Secure boot enabled") && log.contains(GREETING.trim_end()), "{log}");
    assert!(!log.contains("I/O error"), "{log}");
    assert!(read_by_windows(&file("to.vhdx")) == disk_contents(), "the copy differs\n{log}");
    assert!(read_by_windows(&file("snapshot.vhdx")) == old, "the snapshot has changed");
    assert!(std::fs::read(file("vars.fd")).unwrap() != vars, "the firmware kept nothing");
    assert_eq!(std::fs::read_to_string(&theirs).unwrap(), "for nobody else");
    // The network's helper ends with the VMM.
    let gone = (0..500).any(|_| {
        std::thread::sleep(Duration::from_millis(10));
        helper.try_wait().unwrap().is_some()
    });
    assert!(gone, "the helper stays without its machine");
}
