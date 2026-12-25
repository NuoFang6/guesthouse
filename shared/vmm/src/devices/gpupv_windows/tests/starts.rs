// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Programs that wait for the start of their processes.

use super::super::starts::{MOST_WAITING, Starts};
use super::*;

/// What a program asks first. An answer of zeros refuses it.
fn create_device() -> Message {
    Message::new(Command::CreateDevice).u32(0, 0)
}

/// So many programs that ask for something, each with the number of its question.
fn begin(guest: &Guest, count: usize) -> Vec<(u32, u64)> {
    let programs: Vec<u32> = (0..count).map(|_| guest.program()).collect();
    programs.into_iter().map(|program| (program, guest.send(program, &create_device()))).collect()
}

#[track_caller]
fn wait_until_taken(starts: &Starts, places: usize) {
    let until = Instant::now() + PATIENCE;
    while starts.taken() != places {
        assert!(Instant::now() < until, "{} places are taken, not {places}", starts.taken());
        thread::sleep(Duration::from_millis(1));
    }
}

fn close(guest: &Guest) {
    guest.card.channels.iter().for_each(|channel| channel.on_close());
}

/// The test has the turn all the time, so that none of them can be started.
#[test]
fn nobody_who_ends_all_programs_waits_for_starts_to_come() {
    let restart: fn(&Guest) = close;
    let stop: fn(&Guest) = |guest| guest.card.wait_at_rest(PATIENCE).unwrap();
    let lose_the_card: fn(&Guest) =
        |guest| guest.card.programs.common().pc.is_short.store(true, Ordering::Relaxed);
    for end_all in [restart, stop, lose_the_card] {
        let guest = Guest::new(Vendor::Amd);
        let starts = &guest.card.programs.common().starts;
        let turn = starts.place().unwrap().turn(|| true).unwrap();
        begin(&guest, 40);
        wait_until_taken(starts, 41);
        end_all(&guest);
        wait_until_taken(starts, 1);
        guest.is_at_rest();
        drop(turn);
        assert_eq!(starts.begun(), 1, "and that was the test's own");
    }
}

#[test]
fn a_program_that_ends_before_its_start_never_has_a_process() {
    let guest = Guest::new(Vendor::Amd);
    let starts = &guest.card.programs.common().starts;
    let turn = starts.place().unwrap().turn(|| true).unwrap();
    let programs = begin(&guest, 3);
    wait_until_taken(starts, 4);
    let (gone, asked) = programs[1];
    guest.end(gone);
    assert_eq!(guest.answer(asked), [0; 4], "it has no device");
    wait_until_taken(starts, 3);
    drop(turn);
    // The others are started as if nothing had been.
    for (program, asked) in [programs[0], programs[2]] {
        assert_ne!(guest.answer(asked), [0; 4]);
        guest.end(program);
    }
    assert_eq!(starts.begun(), 3);
    guest.is_at_rest();
}

#[test]
fn a_program_is_refused_while_too_many_wait_and_can_ask_again() {
    let guest = Guest::new(Vendor::Amd);
    let starts = &guest.card.programs.common().starts;
    let turn = starts.place().unwrap().turn(|| true).unwrap();
    let programs = begin(&guest, MOST_WAITING - 1);
    wait_until_taken(starts, MOST_WAITING);
    let late = guest.program();
    assert_eq!(guest.ask(late, &create_device()), [0; 4]);
    guest.end(programs[0].0);
    wait_until_taken(starts, MOST_WAITING - 1);
    guest.send(late, &create_device());
    wait_until_taken(starts, MOST_WAITING);
    close(&guest);
    wait_until_taken(starts, 1);
    drop(turn);
    guest.is_at_rest();
}

/// With real starts, and what the next kernel has to wait for. A machine's reset has 30 seconds for it.
#[test]
fn a_restart_in_the_middle_of_many_starts_is_soon_over() {
    const MANY: usize = 120;
    let guest = Guest::new(Vendor::Amd);
    let starts = &guest.card.programs.common().starts;
    begin(&guest, MANY);
    let until = Instant::now() + PATIENCE;
    while starts.begun() < 3 {
        assert!(Instant::now() < until, "none is started");
        thread::sleep(Duration::from_millis(1));
    }
    let since = Instant::now();
    close(&guest);
    guest.is_at_rest();
    let (rest, begun) = (since.elapsed(), starts.begun());
    guest.open();
    guest.device(guest.program());
    eprintln!(
        "{begun} of {MANY} programs were started. All were gone after {rest:?}, and the next kernel's first had \
         its device after {:?}",
        since.elapsed()
    );
    close(&guest);
    guest.is_at_rest();
}
