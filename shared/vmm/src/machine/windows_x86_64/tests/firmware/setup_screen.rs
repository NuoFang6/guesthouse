// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The firmware's setup screen, with somebody at the machine who types.

use super::*;
use crate::machine::SecureBoot;

/// Starts a machine that goes to the setup screen by itself, as an operating system can ask for. For each step, waits until this is on the screen, and types that.
/// Ends the machine once `done` holds for what the screen shows and for the variables in the file, and returns both
/// and what the variables were before.
fn typed(
    host: SecureBoot,
    steps: &[(&str, &str)],
    done: impl Fn(&str, &[Variable]) -> bool + Sync,
) -> Option<(String, [Vec<Variable>; 2])> {
    let (code, vars) = (built("OVMF_CODE.fd")?, built("OVMF_VARS.secboot.fd")?);
    let vars = changed(&vars, |variables| {
        let (name, data) = ("OsIndications".into(), 1u64.to_le_bytes().to_vec());
        variables.push(Variable { vendor: GLOBAL, name, attributes: KEPT, time: Time::default(), data });
    });
    let _turn = one_at_a_time();
    let mut setup = Setup::new(code, &vars, &[0; 512], DiskController::Nvme);
    setup.cfg.secure_boot = host;
    let machine = WindowsMachine::new(&setup.cfg).unwrap();
    end_after(&machine, LIMIT);
    let com1 = &machine.board.com1;
    let screen = || {
        com1.flush();
        shown(&std::fs::read(setup.folder.path().join("console.log")).unwrap())
    };
    // Until it stands still as well: what is typed while a form is drawn can be lost.
    let wait = |awaited: &dyn Fn(&str) -> bool| {
        let (since, mut last) = (std::time::Instant::now(), String::new());
        while since.elapsed() < LIMIT / 2 {
            let now = screen();
            if awaited(&now) && now == last {
                return;
            }
            last = now;
            std::thread::sleep(Duration::from_millis(300));
        }
        panic!("this isn't what was awaited:\n{last}");
    };
    let last = std::thread::scope(|scope| {
        let typist = scope.spawn(|| {
            for (awaited, keys) in steps {
                wait(&|screen| screen.contains(awaited));
                com1.inject_rx(keys.as_bytes());
            }
            wait(&|screen| done(screen, &setup.variables()));
            screen()
        });
        let stop = machine.vcpus.remote();
        let last = scope.spawn(move || {
            let last = typist.join();
            stop.request_shutdown(ExitReason::PowerOff);
            last
        });
        machine.run();
        last.join().unwrap().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    });
    drop(machine);
    Some((last, [Store::open(vars).unwrap().variables().unwrap(), setup.variables()]))
}

/// What a terminal shows after all this.
fn shown(log: &[u8]) -> String {
    let log = String::from_utf8_lossy(log);
    let (mut rows, mut row, mut column) = (vec![[' '; 256]; 64], 0, 0);
    let mut rest = log.chars();
    while let Some(next) = rest.next() {
        match next {
            '\x1b' => {
                let mut command = String::new();
                while !command.ends_with(|c: char| c.is_ascii_alphabetic()) {
                    command.push(rest.next().unwrap_or('m'));
                }
                if let Some(place) = command.strip_suffix('H') {
                    let mut places = place.trim_start_matches('[').split(';').map(|n| n.parse().unwrap_or(1));
                    [row, column] = [0; 2].map(|_: usize| places.next().unwrap_or(1).max(1) - 1);
                } else if command.ends_with('J') {
                    rows.fill([' '; 256]);
                }
            }
            '\r' => column = 0,
            '\n' => row += 1,
            letter => {
                rows[row.min(63)][column.min(255)] = letter;
                column += 1;
            }
        }
    }
    rows.iter().map(|row| row.iter().collect::<String>().trim().to_string() + "\n").collect()
}

const DOWN: &str = "\x1b[B";

/// Somebody at the machine tries to turn Secure Boot off, and then to delete the platform key. The first is the
/// host's to decide, and so is whether the second may be. The firmware says that it was refused, and goes on.
#[test]
fn the_setup_screen_changes_keys_only_if_the_host_lets_it() {
    let (one, two) = (format!("{DOWN}\r"), format!("{DOWN}{DOWN}\r"));
    let steps: [(&str, &str); 13] = [
        ("EFI Firmware Setup", "\r"),
        ("Boot Maintenance Manager", &one),
        ("TPM 2.0 Configuration", &two),
        ("Reset Secure Boot Keys", DOWN),
        ("Enable/Disable the Secure Boot feature", " "),
        ("Only Physical Presence User could disable secure boot!", "\r"),
        ("Toggle Checkbox", DOWN),
        ("Secure Boot Mode: Custom Mode or Standard Mode", "\r"),
        ("Esc=Exit Entry", &one),
        ("Custom Secure Boot Options", &one),
        ("DBX Options", "\r"),
        ("Delete Pk", " "),
        ("Are you sure you want to delete PK?", "y"),
    ];
    for keys_unlocked in [false, true] {
        let has_key = |all: &[Variable]| all.iter().any(|variable| variable.name == "PK");
        let done = |screen: &str, variables: &[Variable]| match keys_unlocked {
            false => screen.contains("Only Physical Presence User could delete PK"),
            true => !has_key(variables),
        };
        let Some((screen, [before, after])) = typed(SecureBoot { on: true, keys_unlocked }, &steps, done)
        else {
            return;
        };
        assert_eq!(has_key(&after), !keys_unlocked, "{screen}");
        for old in before.iter().filter(|old| old.attributes & 0x20 != 0 && old.name != "PK") {
            assert!(after.contains(old), "{}", old.name);
        }
        assert!(after.iter().all(|variable| variable.vendor != ENABLE));
    }
}
