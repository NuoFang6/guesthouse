// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use guesthouse_gpupv::Place;
use guesthouse_gpupv::standin::{PLACE, PLACELESS, SILENT};

use super::super::trial::try_card;
use super::starters::COUNTED;
use super::unruly::with_next;
use super::*;
use crate::devices::gpupv_windows::program::MOST_LOOKS;

fn tried(at: Option<Place>, limit: Duration) -> Result<(), String> {
    let which = Which { kernel: Kernel::StandIn, vendor: Vendor::Amd, at };
    let card = with_next(COUNTED, MOST_LOOKS, || card(1 << 20, which, Arc::default(), None, None));
    let common = card.programs.common();
    let answer = try_card(common, limit);
    // Nothing of it is left, so that the guest's kernel can have its number.
    let again = common.starter.start(ProgramId::KERNEL).expect("a process of the same number");
    again.process.kill();
    answer
}

#[test]
fn a_card_is_tried_in_a_jail_before_the_guest_runs() {
    assert_eq!(tried(None, PATIENCE), Ok(()));
    assert_eq!(tried(Some(PLACE), PATIENCE), Ok(()));
    for (at, why) in [
        (Place { bus: 11, device: 0, function: 0 }, "this PC has no AMD graphics at 0b:00.0, but at 03:00.0"),
        (PLACELESS, "this PC has no AMD graphics at ff:1f.6, but at a place that Windows doesn't say"),
    ] {
        assert_eq!(tried(Some(at), PATIENCE), Err(why.into()));
    }
}

#[test]
fn a_driver_that_never_answers_is_waited_for_so_long_only() {
    let since = Instant::now();
    let answer = tried(Some(SILENT), Duration::from_secs(2));
    assert_eq!(answer, Err("its driver hasn't answered for 2 seconds".into()));
    assert!(since.elapsed() < PATIENCE, "{:?}", since.elapsed());
}

/// What starts the programs looks for the card before any of them does, and starts none if there is none.
#[test]
fn whoever_wants_a_card_that_isnt_there_is_told_so() {
    for (at, why) in [
        (Place { bus: 11, device: 0, function: 0 }, "this PC has no AMD graphics at 0b:00.0, but at 03:00.0"),
        (SILENT, "its driver doesn't answer"),
    ] {
        let which = Which { kernel: Kernel::StandIn, vendor: Vendor::Amd, at: Some(at) };
        let card = card(1 << 20, which, Arc::default(), None, None);
        assert_eq!(try_card(card.programs.common(), PATIENCE), Err(why.into()));
    }
}
