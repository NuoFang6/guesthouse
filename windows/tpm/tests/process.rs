// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The program itself in its jail, started as a machine's TPM is.
#![cfg(all(windows, tpm_built))]

use std::fs::File;
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use guesthouse_jail::windows::Jailed;
use guesthouse_tpm::guest::*;
use guesthouse_tpm::state::{Kind, write_new};
use guesthouse_tpm::windows::{Started, create_secret, keep_for_us, start};
use guesthouse_tpm::wire::{Reply, Request};

const PATIENCE: Duration = Duration::from_secs(60);

fn program() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_guesthouse-tpm"))
}

/// The state of a TPM that was never started.
fn new_state(folder: &Path) -> PathBuf {
    let path = folder.join("tpm.state");
    let id = std::process::id().to_le_bytes().repeat(4).try_into().unwrap();
    write_new(&create_secret(&path).unwrap(), Kind::Full, &id, b"").unwrap();
    path
}

fn open(path: &Path) -> io::Result<File> {
    let file = File::options().read(true).write(true).share_mode(0).open(path)?;
    keep_for_us(&file, path)?;
    Ok(file)
}

/// The VMM's end.
struct Machine {
    process: Jailed,
    requests: PipeWriter,
    replies: PipeReader,
    log: PipeReader,
    number: u32,
}

impl Machine {
    fn begin(&mut self, command: &[u8]) {
        self.number += 1;
        let command = Request::Command { number: self.number, locality: 0, command: command.to_vec() };
        command.write(&mut self.requests).unwrap();
    }

    fn answer(&mut self) -> Vec<u8> {
        match Reply::read(&mut self.replies).unwrap() {
            Some(Reply::Answer { number, saved: true, answer }) if number == self.number => answer,
            other => panic!("{other:?}"),
        }
    }

    /// As the VMM ends, or is killed. Returns the exit code and what the user was told.
    fn end(self) -> (u32, String) {
        drop(self.requests);
        ended(&self.process, self.log)
    }
}

impl Guest for Machine {
    fn send(&mut self, command: &[u8]) -> Vec<u8> {
        self.begin(command);
        self.answer()
    }
}

fn exit_code(process: &Jailed) -> u32 {
    let begun = Instant::now();
    loop {
        if let Some(code) = process.try_wait().unwrap() {
            return code;
        }
        assert!(begun.elapsed() < PATIENCE, "it doesn't end");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn ended(process: &Jailed, mut log: PipeReader) -> (u32, String) {
    let code = exit_code(process);
    let mut said = String::new();
    log.read_to_string(&mut said).unwrap();
    (code, said)
}

/// Starts the TPM, and the guest's firmware with it.
fn started(path: &Path) -> Machine {
    let Started { process, requests, replies, log } = start(program(), open(path).unwrap()).unwrap();
    let mut machine = Machine { process, requests, replies, log, number: 0 };
    assert_eq!(Reply::read(&mut machine.replies).unwrap(), Some(Reply::Ready));
    machine.startup(CLEAR).unwrap();
    machine
}

/// Why it doesn't start with the state at `path`.
fn refused(path: &Path) -> String {
    let Started { process, replies, log, requests: _requests } =
        start(program(), open(path).unwrap()).unwrap();
    let mut replies = replies;
    assert_eq!(Reply::read(&mut replies).unwrap(), None);
    let (code, said) = ended(&process, log);
    assert_eq!(code, 1);
    said
}

fn rsa_template() -> Vec<u8> {
    let head = bytes().u16(1).u16(0x0b).u32(0x0003_0472).sized(b"").u16(6).u16(128).u16(0x43);
    head.u16(0x10).u16(2048).u32(0).sized(b"").0
}

fn make_an_rsa_key() -> Vec<u8> {
    let nothing = bytes().sized(b"").sized(b"").0;
    let parameters = bytes().sized(&nothing).sized(&rsa_template()).sized(b"").u32(0);
    command(0x131, &[NULL], &[ANYBODY], &parameters.0)
}

#[test]
fn a_secret_is_there_after_the_process_was_killed() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_state(folder.path());
    let mut machine = started(&path);
    // As Windows does it. Each kill after a password was used costs a try, and there are three to begin with.
    let tries = bytes().u32(32).u32(600).u32(86_400);
    machine.ask(0x13a, &[LOCKOUT], &[ANYBODY], tries).unwrap();
    let parent = machine.storage_key();
    let sealed = machine.seal(parent, b"secret", b"password", b"");
    machine.nv_define(0x0150_0001, COUNTER, 8).unwrap();
    let mut count = None;
    for round in 0..5 {
        machine.nv_increment(0x0150_0001).unwrap();
        let now = machine.nv_read(0x0150_0001, 8).unwrap();
        // Killed while it does something, so that it may be in the middle of anything.
        for _ in 0..round {
            machine.begin(&command(0x134, &[0x0150_0001; 2], &[ANYBODY], b""));
            machine.answer();
        }
        machine.begin(&command(0x134, &[0x0150_0001; 2], &[ANYBODY], b""));
        machine.process.kill().unwrap();
        ended(&machine.process, machine.log);

        machine = started(&path);
        let after = machine.nv_read(0x0150_0001, 8).unwrap();
        assert!(after >= now && Some(&now) > count.as_ref(), "{count:?}, {now:?}, then {after:?}");
        count = Some(after);
        let parent = machine.storage_key();
        let object = machine.load(parent, &sealed).unwrap();
        assert_eq!(machine.unseal(object, By::Password(b"password")).unwrap(), b"secret");
    }
    let (code, said) = machine.end();
    assert_eq!((code, said.as_str()), (0, ""));
}

#[test]
fn it_ends_with_the_vmm_whatever_it_is_doing() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_state(folder.path());
    for busy in [false, true] {
        let mut machine = started(&path);
        if busy {
            machine.begin(&make_an_rsa_key());
        }
        let begun = Instant::now();
        assert_eq!(machine.end(), (0, String::new()));
        assert!(begun.elapsed() < Duration::from_secs(10), "{:?}", begun.elapsed());
        // And nobody has the file any more.
        open(&path).unwrap();
    }
}

/// Nobody is left then to be told that the request isn't whole.
#[test]
fn it_ends_with_a_vmm_that_is_killed_in_the_middle_of_a_request() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_state(folder.path());
    let mut request = Vec::new();
    Request::Command { number: 1, locality: 0, command: make_an_rsa_key() }.write(&mut request).unwrap();
    for sent in [1, request.len() - 1] {
        let Machine { process, mut requests, replies, log, .. } = started(&path);
        drop((log, replies));
        requests.write_all(&request[..sent]).unwrap();
        drop(requests);
        assert_eq!(exit_code(&process), 1, "after {sent} bytes");
        open(&path).unwrap();
    }
}

#[test]
fn two_never_have_one_file() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_state(folder.path());
    let first = started(&path);
    // This process has given its handle away, so it's the TPM's that keeps others out.
    assert_eq!(open(&path).unwrap_err().raw_os_error(), Some(32));
    first.end();
    started(&path).end();
}

/// As a guest leaves it that has taken over the process. The next one cuts it back with the little it may do.
#[test]
fn a_file_that_has_become_longer_costs_no_secret() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_state(folder.path());
    let mut machine = started(&path);
    let parent = machine.storage_key();
    let sealed = machine.seal(parent, b"secret", b"", b"");
    machine.end();
    open(&path).unwrap().set_len(50 << 20).unwrap();
    let mut machine = started(&path);
    let parent = machine.storage_key();
    let object = machine.load(parent, &sealed).unwrap();
    assert_eq!(machine.unseal(object, ANYBODY).unwrap(), b"secret");
    machine.end();
    assert_eq!(std::fs::metadata(&path).unwrap().len(), Kind::Full.length());
}

#[test]
fn a_damaged_file_never_gives_a_new_tpm() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_state(folder.path());
    let mut machine = started(&path);
    let parent = machine.storage_key();
    let sealed = machine.seal(parent, b"secret", b"", b"");
    machine.end();
    let whole = std::fs::read(&path).unwrap();
    let put = |bytes: &[u8]| std::fs::write(&path, bytes).unwrap();

    // Cut short, which shows before anything is started.
    put(&whole[..whole.len() - 1]);
    let error = start(program(), open(&path).unwrap()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{error}");

    // One of the two states is damaged. The other one is of the same TPM.
    let second = whole.len() - (whole.len() - 4096) / 2;
    for at in [4096 + 100, second + 100] {
        let mut damaged = whole.clone();
        damaged[at] ^= 1;
        put(&damaged);
        let mut machine = started(&path);
        let parent = machine.storage_key();
        let object = machine.load(parent, &sealed).unwrap();
        assert_eq!(machine.unseal(object, ANYBODY).unwrap(), b"secret");
        let (code, said) = machine.end();
        assert!(code == 0 && said.contains("isn't whole"), "{code}: {said}");
    }

    // Both are.
    let mut damaged = whole.clone();
    damaged[4096 + 100] ^= 1;
    damaged[second + 100] ^= 1;
    put(&damaged);
    let said = refused(&path);
    assert!(said.contains("neither of the two"), "{said}");
    assert!(std::fs::read(&path).unwrap() == damaged, "it is left as it is");
}

/// The jail is what keeps a guest in that took the TPM over.
#[test]
fn it_reads_nothing_outside_its_jail() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_state(folder.path());
    let before = std::fs::read(&path).unwrap();
    let ran = std::process::Command::new(program()).arg("4").output().unwrap();
    let said = String::from_utf8_lossy(&ran.stderr).into_owned();
    assert!(ran.status.code() == Some(1) && said.contains("only runs in a jail"), "{said}");
    assert!(ran.stdout.is_empty() && std::fs::read(&path).unwrap() == before);
}

#[test]
fn nonsense_from_the_vmm_ends_it() {
    let folder = tempfile::tempdir().unwrap();
    let path = new_state(folder.path());
    let mut machine = started(&path);
    machine.requests.write_all(&[9, 0, 0, 0, 0, 0, 0, 0]).unwrap();
    let (code, said) = ended(&machine.process, machine.log);
    assert!(code == 1 && said.contains("makes no sense"), "{code}: {said}");
    started(&path).end();
}
