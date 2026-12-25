//! How a machine of the real VMM ends when nobody asks its guest: with the VMM killed or crashed, and with the
//! service. Nothing of it may stay behind, or the machine wouldn't start again.

use super::*;
use crate::ssh::port_free;
use std::io::Write;
use std::net::{Ipv4Addr, TcpListener};
use std::process::{Command, Stdio};

const NAME: &str = "guesthouse-test-ends";
/// Tells the process that is to be the service where the machine's folder is, and its port.
const FOLDER: &str = "GH_TEST_ENDS_FOLDER";
const PORT: &str = "GH_TEST_ENDS_PORT";
/// What it says before the names of the pipes, once the guest runs.
const RUNS: &str = "it runs with ";

/// A machine with all that is started beside a VMM, with the full TPM too if there is one here. Its port has to be
/// free, or it would be left out.
fn machine(folder: &Folder, program: Vec<u8>, port: u16) -> Option<Ready> {
    let settings = BootSettings {
        name: NAME.into(),
        network: true,
        forwards: vec![Forward { host_port: port, guest_port: 80 }],
        ..real_settings(folder)
    };
    let tpm = tpm::program();
    if tpm.is_some() && !tpm::state_in(folder).exists() {
        tpm::make_state(folder, Kind::Full);
    }
    let ready = real_with(folder, program, settings, built(SOUND_HELPER), tpm)?;
    assert_eq!(ready.network.as_ref().unwrap().forwards, [(port, 80)], "something still has the port");
    Some(ready)
}

fn free_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port()
}

/// The pipes of the machine once its guest runs, and its network with it.
fn pipes_of(watched: &Watched, port: u16) -> Pipes {
    watched.wait_for(&Event::Guest(guest::WAITING.trim_end().into()));
    let pipes = watched.running.reach(NAME).unwrap().pipes;
    assert!(!port_free(port), "nothing forwards its port");
    assert_eq!(watched.running.ports_for_others(NAME), [port]);
    assert!([&pipes.control, &pipes.sound].into_iter().all(|pipe| is_there(pipe)), "{pipes:?}");
    pipes
}

/// Whether a program serves the pipe, which needn't have a place for one more client.
fn is_there(pipe: &str) -> bool {
    let pipe = pipe.strip_prefix(PIPES).unwrap();
    fs::read_dir(PIPES).unwrap().any(|there| there.unwrap().file_name() == pipe)
}

/// Waits until the VMM, the network, the sound and the TPM have gone, by what each of them has.
fn wait_until_all_is_gone(folder: &Folder, control: &str, sound: &str, port: u16) {
    until("the VMM goes on", || !is_there(control));
    until("the sound goes on", || !is_there(sound));
    until("the network goes on", || port_free(port));
    until("the TPM goes on", || tpm::is_free(folder));
}

/// The same machine again, with the disk that it had, to its guest's own end.
fn starts_again(folder: &Folder, port: u16) {
    // With the full TPM it's a Windows machine, whose disk is on NVMe.
    let disk = if tpm::program().is_some() { "/dev/nvme0n1" } else { "/dev/vda" };
    let ready = machine(folder, guest::reads_and_writes_to(disk), port).unwrap();
    let watched = Watched::default();
    run_for_a_while(&watched, &ready, || ());
    assert!(watched.said(&Event::Guest(guest::ON_THE_DISK.trim_end().into())));
    assert!(port_free(port));
}

#[test]
fn a_machine_whose_vmm_is_killed_leaves_nothing_behind_and_starts_again() {
    let folder = Folder::new("killed");
    let port = free_port();
    for crashes in [true, false] {
        let Some(ready) = machine(&folder, guest::waits(), port) else { return };
        let watched = Watched::default();
        let (ran, pipes) = thread::scope(|scope| {
            let ran = scope.spawn(|| watched.run(&ready));
            let _ends = Ends(&watched, NAME);
            let pipes = pipes_of(&watched, port);
            if crashes {
                // As if by itself: nothing here knows of it.
                let vmm = Arc::clone(&watched.running.all()[NAME]);
                vmm.jailed().as_ref().unwrap().kill().unwrap();
            } else {
                watched.running.end(NAME);
            }
            (ran.join().unwrap(), pipes)
        });
        assert_eq!(ran.is_err(), crashes, "{ran:?}");
        // Without a wait: whoever hears that it has ended may start it.
        starts_again(&folder, port);
        wait_until_all_is_gone(&folder, &pipes.control, &pipes.sound, port);
    }
}

/// The service of the next test, which kills it.
#[test]
fn a_service_with_a_machine() {
    let (Some(folder), Some(port)) = (std::env::var_os(FOLDER), std::env::var_os(PORT)) else { return };
    let port = port.to_str().unwrap().parse().unwrap();
    // The folder is the other process's.
    let folder = std::mem::ManuallyDrop::new(Folder(folder.into()));
    let ready = machine(&folder, guest::waits(), port).unwrap();
    let watched = Watched::default();
    thread::scope(|scope| {
        scope.spawn(|| watched.run(&ready));
        let _ends = Ends(&watched, NAME);
        let Pipes { control, sound, .. } = pipes_of(&watched, port);
        let mut output = std::io::stdout();
        writeln!(output, "\n{RUNS}{control} {sound}").unwrap();
        output.flush().unwrap();
        thread::sleep(GUEST_LIMIT);
    });
}

#[test]
fn a_machine_whose_service_is_killed_leaves_nothing_behind_and_starts_again() {
    let folder = Folder::new("orphan");
    let port = free_port();
    if machine(&folder, guest::waits(), port).is_none() {
        return;
    }
    let mut service = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "--nocapture", "windows::native_vmm::tests::ends::a_service_with_a_machine"])
        .env(FOLDER, &folder.0)
        .env(PORT, port.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = BufReader::new(service.stdout.take().unwrap()).lines().map_while(Result::ok);
    let pipes = said.find_map(|line| line.strip_prefix(RUNS).map(str::to_owned));
    service.kill().unwrap();
    service.wait().unwrap();
    let pipes = pipes.expect("its guest never ran");
    let (control, sound) = pipes.split_once(' ').unwrap();
    wait_until_all_is_gone(&folder, control, sound, port);
    starts_again(&folder, port);
}
