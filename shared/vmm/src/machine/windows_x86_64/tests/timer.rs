// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A guest that takes this for a PC and not for Hyper-V. It starts with the timer chip.

use super::*;

/// Linux doesn't look for a hypervisor then.
const PLAIN_PC: &str = "nopv";

#[test]
fn linux_without_hypervs_clocks_copies_restarts_and_copies_the_rest() {
    let programs = [copy_and(0..DISK / 2, RESTART), copy_and(DISK / 2..DISK, POWER_OFF)];
    let Some((log, _)) = run(HypervMode::Off, PLAIN_PC, &programs, |_, _| ()) else { return };
    assert_eq!(log.matches("Booting paravirtualized kernel on bare hardware").count(), 2, "{log}");
    // It wants five ticks out of ten and then tries once more. A PC so busy that it leaves the processor waiting
    // for more than that can cost one of the two starts its first try, a timer that doesn't work costs both.
    assert!(log.matches("8254 timer not connected").count() < 2, "{log}");
}

#[test]
fn linux_without_hypervs_clocks_does_not_notice_a_pause() {
    in_a_folder(|place| pauses_go_unnoticed(place, HypervMode::Off, PLAIN_PC));
}

#[test]
fn linux_with_no_timer_but_the_chip_does_not_notice_a_pause() {
    in_a_folder(|place| pauses_go_unnoticed(place, HypervMode::Off, "nopv nolapic_timer"));
}
