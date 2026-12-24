// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A running Linux guest under the hand of another program, which has nothing but the names of its two pipes.

use std::ffi::OsStr;

use kosm_bus_host::packet_pipe::PacketPipe;
use serde_json::{Value, json};

use super::*;
use crate::os::pipe_tests::{Client, new_name};

const ALIVE: &str = "guesthouse: alive";

/// Writes [`GREETING`], and then that it is alive and how many interrupts there were, again and again.
fn heartbeat() -> Vec<u8> {
    const WRITE: u32 = 1;
    const OPEN: u32 = 2;
    const CLOSE: u32 = 3;
    const NANOSLEEP: u32 = 35;
    const SENDFILE: u32 = 40;
    const MKDIR: u32 = 83;
    const MOUNT: u32 = 165;
    // 0 to 2 are the console.
    const FILE: u64 = 3;
    let mut program = Program::default();
    let (proc, folder, interrupts) =
        (program.text("proc"), program.text("/proc"), program.text("/proc/interrupts"));
    let line = format!("{ALIVE}\n");
    let alive = program.text(&line);
    // No seconds, and 0x0a00_0000 nanoseconds.
    let while_asleep = program.text("\0\0\0\0\0\0\0\0\0\0\0\n\0\0\0\0");
    program.call(MKDIR, &[folder, 0o755]);
    program.call(MOUNT, &[proc, folder, proc, 0, 0]);
    let greeting = program.text(GREETING);
    program.call(WRITE, &[1, greeting, GREETING.len() as u64]);
    let start = program.code.len();
    program.call(WRITE, &[1, alive, line.len() as u64]);
    program.call(OPEN, &[interrupts, 0]);
    program.call(SENDFILE, &[1, FILE, 0, 0x1_0000]);
    program.call(CLOSE, &[FILE]);
    program.call(NANOSLEEP, &[while_asleep, 0]);
    program.jump(start);
    program.elf()
}

/// Ask on a connection of its own, as an idle one is ended after a while.
fn ask(pipe: &OsStr, op: &str) -> Value {
    request(pipe, &json!({"op": op}))
}

fn request(pipe: &OsStr, request: &Value) -> Value {
    let mut control = Client::connect(pipe);
    control.say(&format!("{request}\n"));
    serde_json::from_str(&control.line().expect("an answer")).unwrap()
}

/// How often the guest's kernel was told of the power button so far.
fn presses(console: &mut Client) -> u32 {
    let line = console.line_with("ACPI:Ged");
    // The interrupt's number, a count for each of the two processors, and what it is of.
    line.split_whitespace().skip(1).take(2).map(|count| count.parse::<u32>().unwrap()).sum()
}

#[test]
fn linux_is_paused_reset_and_ended_by_another_program() {
    let (Ok(()), Some(kernel)) = (WhpPartition::available(), kernel()) else {
        eprintln!("skipped: no hypervisor, or no kernel to boot");
        return;
    };
    let _turn = one_at_a_time();
    let folder = tempfile::tempdir().unwrap();
    let file = |name: &str| folder.path().join(name);
    std::fs::write(file("initrd"), initrd(heartbeat())).unwrap();
    let (vmm_sock, serial_sock, sound_sock) = (new_name(), new_name(), new_name());
    let _speaker = PacketPipe::serve(Path::new(&sound_sock)).unwrap();
    let cfg = MachineConfig {
        run_dir: file("run"),
        no_net: true,
        cpus: 2,
        memory_mb: 512,
        kernel: Some(kernel),
        initrd: Some(file("initrd")),
        append: Some("console=ttyS0 panic=-1".into()),
        disks: vec![disk(&file("disk.img"), &disk_contents(), DiskController::Nvme)],
        disk_cow: DiskCowMode::Off,
        vmm_sock: Some(vmm_sock.clone().into()),
        serial_sock: Some(serial_sock.clone().into()),
        sound_sock: Some(sound_sock.into()),
        hyperv: HypervMode::Off,
        ..MachineConfig::default()
    };
    let machine = WindowsMachine::new(&cfg).unwrap();
    // On a PC with nothing else to do it takes ten.
    end_after(&machine, Duration::from_secs(300));
    let pid_file = file("run").join("vmm.pid");
    assert_eq!(std::fs::read_to_string(&pid_file).unwrap(), format!("{}\n", std::process::id()));
    // One that comes too late takes neither the names nor the PID file.
    let err = WindowsMachine::new(&cfg).err().unwrap();
    assert!(err.starts_with("--vmm-sock"), "{err}");
    assert!(pid_file.exists());

    let is_sound_paused = || machine.sound.as_ref().unwrap().is_paused();
    let mut console = Client::connect(&serial_sock);
    let end = std::thread::scope(|scope| {
        let guest = scope.spawn(|| machine.run());
        console.line_with(ALIVE);
        let status = ask(&vmm_sock, "status");
        assert_eq!((&status["running"], &status["paused"]), (&json!(true), &json!(false)), "{status}");
        assert_eq!((&status["online_vcpus"], &status["cpus"]), (&json!(2), &json!(2)), "{status}");
        // The kernel looked for partitions.
        assert!(ask(&vmm_sock, "blockstats")["hd_rd_bytes"].as_u64().unwrap() > 0);

        assert_eq!(ask(&vmm_sock, "stop"), json!({"ok": true}));
        assert_eq!(ask(&vmm_sock, "status")["paused"], true);
        assert!(is_sound_paused());
        // What it said before may take a moment to arrive. One that runs is never quiet for that long.
        let paused = Instant::now();
        while console.forget_after(Duration::from_millis(800)) != 0 {
            assert!(paused.elapsed() < Duration::from_secs(20), "a paused guest says nothing");
        }
        assert_eq!(ask(&vmm_sock, "cont"), json!({"ok": true}));
        console.line_with(ALIVE);
        assert_eq!(ask(&vmm_sock, "status")["running"], true);
        assert!(!is_sound_paused());

        // The kernel sends back what is typed.
        console.say("typed by a program\n");
        console.line_with("typed by a program");

        let before = presses(&mut console);
        assert_eq!(ask(&vmm_sock, "powerdown"), json!({"ok": true}));
        let pressed = Instant::now();
        while presses(&mut console) == before {
            assert!(pressed.elapsed() < Duration::from_secs(30), "the guest never heard of the power button");
        }

        assert_eq!(ask(&vmm_sock, "reset"), json!({"ok": true}));
        console.line_with("Linux version");
        console.line_with(ALIVE);
        assert_eq!(ask(&vmm_sock, "status")["running"], true);

        assert_eq!(ask(&vmm_sock, "quit"), json!({"ok": true}));
        guest.join().unwrap()
    });
    assert_eq!(end, ExitReason::Quit);
    drop(machine);
    assert!(!pid_file.exists());
    assert!(Client::try_connect(&vmm_sock).is_err() && Client::try_connect(&serial_sock).is_err());
}

/// At its power button a Linux desktop may ask whether to save something, and by Hyper-V's service nobody is asked.
#[test]
fn linux_hears_its_power_button_first_and_hyper_vs_service_by_force() {
    let vmm_sock = new_name();
    let change = |cfg: &mut MachineConfig| {
        plain(HypervMode::On, "")(cfg);
        cfg.vmm_sock = Some(vmm_sock.clone().into());
    };
    let ran = boot_changed(change, &[heartbeat()], |machine, console| {
        let log = || String::from_utf8_lossy(&all_of(console)).into_owned();
        let wait_for = |what: &str, is_there: &dyn Fn(&str) -> bool| {
            let started = Instant::now();
            while !is_there(&log()) {
                assert!(started.elapsed() < Duration::from_secs(60), "{what}: {}", log());
                assert!(machine.vcpus.status().exit_reason.is_none(), "it ended before {what}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let presses = |log: &str| {
            let line = log.lines().rfind(|line| line.contains("ACPI:Ged") && line.len() > 40);
            let counts = line.into_iter().flat_map(|line| line.split_whitespace().skip(1).take(2));
            counts.map(|count| count.parse::<u32>().unwrap_or(0)).sum::<u32>()
        };
        wait_for("its service", &|log| log.contains("Shutdown IC version") && log.contains(ALIVE));
        assert_eq!(ask(&vmm_sock, "powerdown"), json!({"ok": true}));
        wait_for("the press", &|log| presses(log) > 0);
        // It would be off by now if the service had asked it.
        std::thread::sleep(Duration::from_secs(3));
        assert!(machine.vcpus.status().exit_reason.is_none() && !log().contains("Power down"), "{}", log());
        let by_force = json!({"op": "powerdown", "force": true});
        assert_eq!(request(&vmm_sock, &by_force), json!({"ok": true}));
    });
    if let Some((log, ..)) = ran {
        assert!(log.contains("Power down") || log.contains("Power off"), "{log}");
    }
}
