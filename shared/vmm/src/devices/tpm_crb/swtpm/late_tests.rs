// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! `swtpm` that answers late, played by the test.

use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::thread;

use super::*;
use crate::devices::tpm_crb::proto::*;
use crate::devices::tpm_crb::tests::build_tpm2_cmd;
use crate::devices::tpm_crb::{REG_CTRL_START, REG_DATA_BUFFER, TpmCrb};
use crate::traits::MmioDevice;

/// No test gets there.
const NEVER: Duration = Duration::from_secs(60);
const SHORT: Duration = Duration::from_millis(200);
/// The test gets there, and the played `swtpm` has done its part long before, on a busy host too.
const LATE: Duration = Duration::from_secs(3);
const READ_CLOCK: u32 = 0x181;

/// `swtpm`'s ends of the two sockets.
struct Swtpm {
    ctrl: UnixStream,
    data: UnixStream,
}

fn swtpm(command: Duration, end: Duration) -> (Arc<TpmCrb>, Swtpm) {
    swtpm_within(Limits { start: NEVER, command, hold: NEVER, end })
}

fn swtpm_within(limits: Limits) -> (Arc<TpmCrb>, Swtpm) {
    let (ctrl, ctrl_peer) = UnixStream::pair().unwrap();
    let (data, data_peer) = UnixStream::pair().unwrap();
    for peer in [&ctrl_peer, &data_peer] {
        peer.set_read_timeout(Some(NEVER)).unwrap();
    }
    let backend = SwtpmBackend::over(tests::conn(ctrl, data, TPM_CRB_DATA_BUFFER_SIZE), limits);
    (Arc::new(TpmCrb::new(Arc::new(backend))), Swtpm { ctrl: ctrl_peer, data: data_peer })
}

impl Swtpm {
    /// Takes a request on the control socket, with `more` bytes behind its number, and says yes.
    fn agree(&mut self, cmd: u32, more: usize) {
        assert_eq!(swtpm_read_u32_be(&mut self.ctrl).unwrap(), cmd);
        self.ctrl.read_exact(&mut vec![0; more]).unwrap();
        self.ctrl.write_all(&[0; 4]).unwrap();
    }

    fn command(&mut self) -> u32 {
        let mut header = [0; TPM2_HEADER_SIZE];
        self.data.read_exact(&mut header).unwrap();
        let len = u32::from_be_bytes(header[2..6].try_into().unwrap()) as usize;
        self.data.read_exact(&mut vec![0; len - TPM2_HEADER_SIZE]).unwrap();
        u32::from_be_bytes(header[6..].try_into().unwrap())
    }

    fn answer(&mut self, code: u32) {
        self.data.write_all(&tpm2_simple_response(code)).unwrap();
    }

    fn was_asked_nothing(&mut self) {
        for socket in [&mut self.ctrl, &mut self.data] {
            socket.set_nonblocking(true).unwrap();
            assert_eq!(socket.read(&mut [0]).unwrap_err().kind(), io::ErrorKind::WouldBlock);
            socket.set_nonblocking(false).unwrap();
        }
    }
}

/// Puts a command in the registers and starts it. Returns when the guest's processor is back.
fn start(crb: &TpmCrb, code: u32) {
    for (i, byte) in build_tpm2_cmd(TPM_ST_NO_SESSIONS, code, &[0, 0]).into_iter().enumerate() {
        crb.write(REG_DATA_BUFFER + i as u64, 1, byte.into());
    }
    crb.write(REG_CTRL_START, 4, 1);
}

fn runs(crb: &TpmCrb) -> bool {
    crb.read(REG_CTRL_START, 4) != 0
}

fn code(crb: &TpmCrb) -> u32 {
    while runs(crb) {
        thread::sleep(Duration::from_millis(1));
    }
    (crb.read(REG_DATA_BUFFER + 6, 4) as u32).swap_bytes()
}

#[test]
fn the_processor_goes_on_while_swtpm_is_at_a_long_command() {
    let (crb, mut swtpm) = swtpm(NEVER, SHORT);
    start(&crb, READ_CLOCK);
    assert!(runs(&crb));
    swtpm.agree(CMD_SET_LOCALITY, 4);
    assert_eq!(swtpm.command(), READ_CLOCK);
    assert!(runs(&crb));
    swtpm.answer(7);
    assert_eq!(code(&crb), 7);
}

#[test]
fn the_processor_comes_back_with_the_answer_to_a_command_linux_waits_little_for() {
    let (crb, mut swtpm) = swtpm(NEVER, SHORT);
    let late = thread::spawn(move || {
        swtpm.agree(CMD_SET_LOCALITY, 4);
        assert_eq!(swtpm.command(), TPM2_CC_STARTUP);
        thread::sleep(Duration::from_secs(1));
        swtpm.answer(7);
        swtpm
    });
    start(&crb, TPM2_CC_STARTUP);
    assert!(!runs(&crb));
    assert_eq!(code(&crb), 7);
    drop(late.join().unwrap());
}

#[test]
fn a_command_after_one_that_took_too_long_for_linux_is_to_come_again() {
    let limits = Limits { start: NEVER, command: NEVER, hold: SHORT, end: SHORT };
    let (crb, mut swtpm) = swtpm_within(limits);
    start(&crb, TPM2_CC_STARTUP);
    assert!(runs(&crb));
    start(&crb, READ_CLOCK);
    swtpm.agree(CMD_SET_LOCALITY, 4);
    assert_eq!(swtpm.command(), TPM2_CC_STARTUP);
    swtpm.answer(7);
    assert_eq!(code(&crb), TPM_RC_RETRY);
    start(&crb, READ_CLOCK);
    assert_eq!(swtpm.command(), READ_CLOCK);
    swtpm.answer(8);
    assert_eq!(code(&crb), 8);
}

#[test]
fn after_an_answer_that_was_too_late_the_tpm_is_back_at_the_next_restart() {
    let (crb, mut swtpm) = swtpm(LATE, SHORT);
    start(&crb, READ_CLOCK);
    swtpm.agree(CMD_SET_LOCALITY, 4);
    assert_eq!(swtpm.command(), READ_CLOCK);
    assert_eq!(code(&crb), TPM_RC_FAILURE);
    start(&crb, READ_CLOCK);
    assert_eq!(code(&crb), TPM_RC_FAILURE);
    swtpm.was_asked_nothing();

    // Still nothing at the first restart, and the guest that starts then has no TPM.
    crb.reset();
    start(&crb, TPM2_CC_STARTUP);
    assert_eq!(code(&crb), TPM_RC_FAILURE);
    swtpm.was_asked_nothing();

    // Half of the answer before the next one, and the rest during it.
    let late = tpm2_simple_response(7);
    swtpm.data.write_all(&late[..4]).unwrap();
    let restart = thread::spawn({
        let crb = Arc::clone(&crb);
        move || crb.reset()
    });
    swtpm.data.write_all(&late[4..]).unwrap();
    swtpm.agree(CMD_INIT, 4);
    restart.join().unwrap();

    let guest = thread::spawn({
        let crb = Arc::clone(&crb);
        move || start(&crb, TPM2_CC_STARTUP)
    });
    swtpm.agree(CMD_SET_LOCALITY, 4);
    assert_eq!(swtpm.command(), TPM2_CC_STARTUP);
    swtpm.answer(8);
    guest.join().unwrap();
    assert_eq!(code(&crb), 8);
}

#[test]
fn a_restart_waits_for_the_command_and_its_answer_is_nobodys() {
    let (crb, mut swtpm) = swtpm(NEVER, SHORT);
    start(&crb, READ_CLOCK);
    swtpm.agree(CMD_SET_LOCALITY, 4);
    assert_eq!(swtpm.command(), READ_CLOCK);
    let restart = thread::spawn({
        let crb = Arc::clone(&crb);
        move || crb.reset()
    });
    thread::sleep(SHORT);
    assert!(!restart.is_finished());
    swtpm.was_asked_nothing();
    swtpm.answer(7);
    swtpm.agree(CMD_INIT, 4);
    restart.join().unwrap();
    assert!(!runs(&crb));
    assert_eq!(code(&crb), 0);
}

#[test]
fn the_end_does_not_wait_long_for_a_command_and_says_that_it_is_not_saved() {
    let (crb, mut swtpm) = swtpm(NEVER, SHORT);
    start(&crb, READ_CLOCK);
    swtpm.agree(CMD_SET_LOCALITY, 4);
    let since = Instant::now();
    assert!(!crb.shutdown());
    assert!(!crb.shutdown());
    assert!(since.elapsed() < NEVER / 2, "{:?}", since.elapsed());
}

#[test]
fn a_late_answer_is_read_at_the_end_and_the_state_is_saved() {
    let (crb, mut swtpm) = swtpm(LATE, NEVER);
    start(&crb, READ_CLOCK);
    swtpm.agree(CMD_SET_LOCALITY, 4);
    assert_eq!(swtpm.command(), READ_CLOCK);
    assert_eq!(code(&crb), TPM_RC_FAILURE);
    swtpm.answer(7);
    let end = thread::spawn(move || crb.shutdown());
    swtpm.agree(CMD_SHUTDOWN, 0);
    assert!(end.join().unwrap());
}
