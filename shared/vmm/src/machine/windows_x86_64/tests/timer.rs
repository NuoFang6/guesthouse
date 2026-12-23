// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A guest that takes this for a PC and not for Hyper-V. It starts with the timer chip.

use super::*;

/// Linux doesn't look for a hypervisor then.
const PLAIN_PC: &str = "nopv";

#[test]
fn linux_without_hypervs_clocks_copies_restarts_and_copies_the_rest() {
    let programs = [copy_and(0..DISK / 2, RESTART), copy_and(DISK / 2..DISK, POWER_OFF)];
    let Some((log, _)) = run_with(PLAIN_PC, &programs, |_, _| ()) else { return };
    assert_eq!(log.matches("Booting paravirtualized kernel on bare hardware").count(), 2, "{log}");
    assert!(!log.contains("8254 timer not connected"), "{log}");
}

#[test]
fn linux_without_hypervs_clocks_does_not_notice_a_pause() {
    boot_and_pause(PLAIN_PC);
}

#[test]
fn linux_with_no_timer_but_the_chip_does_not_notice_a_pause() {
    boot_and_pause("nopv nolapic_timer");
}
