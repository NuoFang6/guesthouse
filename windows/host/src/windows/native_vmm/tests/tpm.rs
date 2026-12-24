//! The TPM of a machine that is said to have Windows, and has a Linux guest that asks the TPM what it's told to. With
//! the full one these need its program, built with TCG's TPM (`windows/tpm/README.md`).

use super::*;
use crate::native_vmm::tpm_state;
use guesthouse_tpm::state::kind;
use guesthouse_tpm::windows::{create_secret, open_alone};
use guesthouse_vmm::{BuiltinTpm2Backend, make_full_tpm_state};
use std::fs::File;
use std::process::Command;

/// What the guest leaves in the TPM.
const LEFT: &[u8; 16] = b"kept by the TPM!";
/// Where the TPM's answers are on the disk, one after the other.
const ANSWERS_AT: usize = 4096;
const ANSWER: usize = 512;

/// The full TPM's program. One that was only built needn't have the TPM in it.
pub fn program() -> Option<PathBuf> {
    let program = std::env::var_os("GUESTHOUSE_TEST_TPM_PROGRAM").map(PathBuf::from);
    if program.is_none() {
        skipped("GUESTHOUSE_TEST_TPM_PROGRAM names no TPM, so no machine has the full one");
    }
    program
}

/// The TPM's state of a real machine.
pub fn state_in(folder: &Folder) -> PathBuf {
    tpm_state(&real_settings(folder).disk)
}

/// The state of a new TPM, as `guesthouse-vmm` makes it when it's told to.
pub fn make_state(folder: &Folder, of: Kind) {
    make_state_at(&state_in(folder), of);
}

pub fn make_state_at(path: &Path, of: Kind) {
    match of {
        Kind::Builtin => BuiltinTpm2Backend::make_state(path),
        Kind::Full => make_full_tpm_state(path),
    }
    .unwrap();
}

/// Whether no TPM has the machine's state open.
pub fn is_free(folder: &Folder) -> bool {
    let state = state_in(folder);
    !state.exists() || File::options().write(true).open(state).is_ok()
}

/// A command with an empty password for the first of its `handles`.
fn command(code: u32, handles: &[u32], parameters: &[u8]) -> Vec<u8> {
    let mut body: Vec<u8> = handles.iter().flat_map(|handle| handle.to_be_bytes()).collect();
    body.extend([0, 0, 0, 9, 0x40, 0, 0, 9, 0, 0, 0, 0, 0]);
    body.extend(parameters);
    let length = 10 + body.len() as u32;
    [&[0x80, 2][..], &length.to_be_bytes(), &code.to_be_bytes(), &body].concat()
}

/// To make an index in the TPM, to leave [`LEFT`] there, and to read it.
fn commands() -> [Vec<u8>; 3] {
    const OWNER: u32 = 0x4000_0001;
    const INDEX: u32 = 0x0150_0001;
    let size = LEFT.len() as u8;
    // With SHA-256, and for the owner to read and to write.
    let index = [&[0, 0, 0, 14][..], &INDEX.to_be_bytes(), &[0, 0x0b, 0, 2, 0, 2, 0, 0, 0, size]].concat();
    [
        command(0x12a, &[OWNER], &index),
        command(0x137, &[OWNER, INDEX], &[&[0, size][..], LEFT, &[0, 0]].concat()),
        command(0x14e, &[OWNER, INDEX], &[0, size, 0, 0]),
    ]
}

/// Asks the TPM all of `commands`, puts its answers on the disk, and turns the machine off.
fn asks(commands: &[Vec<u8>]) -> Vec<u8> {
    let [read, write, open, seek, sync, mount, reboot] = [0, 1, 2, 8, 74, 165, 169];
    const POWER_OFF: u64 = 0x4321_fedc;
    // 0 to 2 are the console.
    const DISK: u64 = 3;
    const TPM: u64 = 4;
    let mut data = Vec::new();
    let mut put = |bytes: &[u8]| {
        let at = guest::DATA_AT + data.len() as u64;
        data.extend(bytes);
        at
    };
    let [devices, folder, disk, tpm] =
        [&b"devtmpfs\0"[..], b"/dev\0", b"/dev/vda\0", b"/dev/tpm0\0"].map(&mut put);
    // Each command, and a place for its answer.
    let places: Vec<[u64; 3]> =
        commands.iter().map(|command| [put(command), command.len() as u64, put(&[0xff; ANSWER])]).collect();
    let mut code = guest::calls(&[
        (mount, &[devices, folder, devices, 0, 0]),
        (open, &[disk, 2]),
        (open, &[tpm, 2]),
        (seek, &[DISK, ANSWERS_AT as u64, 0]),
    ]);
    for [command, length, answer] in places {
        code.extend(guest::calls(&[
            (write, &[TPM, command, length]),
            (read, &[TPM, answer, ANSWER as u64]),
            (write, &[DISK, answer, ANSWER as u64]),
        ]));
    }
    code.extend(guest::calls(&[(sync, &[DISK]), (reboot, &[0xfee1_dead, 672_274_793, POWER_OFF])]));
    guest::program(&code, &data)
}

/// Starts the machine as the service does, has its guest ask `commands`, and gives the answers.
fn answers(folder: &Folder, commands: &[Vec<u8>], program: PathBuf) -> Option<Vec<Vec<u8>>> {
    let ready = real_with(folder, asks(commands), real_settings(folder), None, Some(program))?;
    let watched = Watched::default();
    run_for_a_while(&watched, &ready, || ());
    assert!(is_free(folder), "{:?}", watched.log());
    let disk = fs::read(&real_settings(folder).disk).unwrap();
    let answers = disk[ANSWERS_AT..].chunks(ANSWER).take(commands.len());
    Some(answers.map(<[u8]>::to_vec).collect())
}

fn worked(answer: &[u8]) -> bool {
    answer[..2] == [0x80, 2] && answer[6..10] == [0; 4]
}

fn finds_what_it_left(folder: &Folder, of: Kind, program: PathBuf) {
    make_state(folder, of);
    let [make, leave, look] = commands();
    let Some(first) = answers(folder, &[make, leave, look.clone()], program.clone()) else { return };
    assert!(first.iter().all(|answer| worked(answer)), "{first:x?}");
    // Another VMM, and with the full one another process for the TPM too.
    let again = answers(folder, &[look], program).unwrap();
    assert!(worked(&again[0]) && again[0].windows(LEFT.len()).any(|part| part == LEFT), "{again:x?}");
    let state = open_alone(&state_in(folder)).unwrap();
    assert_eq!(kind(&state).unwrap(), of, "it has the TPM that it had");
}

#[test]
fn a_guest_finds_what_it_left_in_its_full_tpm_which_the_vmm_cannot_open() {
    let Some(program) = program() else { return };
    let folder = Folder::new("full-tpm");
    finds_what_it_left(&folder, Kind::Full, program);
    let list = Command::new("icacls").arg(state_in(&folder)).output().unwrap().stdout;
    let list = String::from_utf8_lossy(&list);
    assert!(list.contains("S-1-") || list.contains(":(F)"), "{list}");
    assert!(!list.contains("S-1-15-2-"), "a container is let at it: {list}");
}

/// It doesn't become the full one, as Windows' keys would be gone.
#[test]
fn a_machine_with_the_small_tpm_keeps_it() {
    let folder = Folder::new("small-tpm");
    finds_what_it_left(&folder, Kind::Builtin, folder.path("none"));
}

#[test]
fn a_tpm_that_cannot_be_the_machines_is_never_replaced_by_a_new_one() {
    let folder = Folder::new("no-tpm");
    let settings = real_settings(&folder);
    fs::write(&settings.disk, guest::disk()).unwrap();
    Record { guest: Guest::Windows, installed: true, ..Record::default() }.save(&settings.disk).unwrap();
    let state = state_in(&folder);
    let refusal = || {
        let vmm = PathBuf::from(std::env::var_os("ComSpec").unwrap());
        let start = Start::Kernel { kernel: folder.path("k"), initrd: folder.path("i"), append: "".into() };
        let parts = Parts {
            vmm,
            sound_helper: None,
            camera_helper: None,
            tpm: folder.path("none"),
            folders: folder.path("none"),
            start: Some(start),
            switch: None,
        };
        ready(&settings, &HeldShares::default(), &Running::with(parts)).err().expect("refused")
    };
    let refused = refusal();
    assert!(refused.contains("would forget the keys"), "{refused}");
    assert!(!state.exists());

    make_state(&folder, Kind::Full);
    let refused = refusal();
    assert!(refused.contains("The machine's TPM isn't installed"), "{refused}");

    fs::remove_file(&state).unwrap();
    create_secret(&state).unwrap().set_len(Kind::Full.length()).unwrap();
    let refused = refusal();
    assert!(refused.contains("it isn't the state of a TPM that Guesthouse made"), "{refused}");
    assert!(fs::read(&state).unwrap().iter().all(|byte| *byte == 0), "it was written to");
}
