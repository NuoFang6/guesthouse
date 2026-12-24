// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What a test says that can't run on this PC. `tests/control_windows.rs` has this file too.

/// Says that this test, or a part of it, is skipped. With `GUESTHOUSE_TEST_ALL=1` the test fails instead, for a
/// run in which none may be left out.
pub(crate) fn skipped(why: &str) {
    let all = std::env::var_os("GUESTHOUSE_TEST_ALL").is_some_and(|all| all == "1");
    assert!(!all, "can't be skipped with GUESTHOUSE_TEST_ALL=1: {why}");
    not_for_this_pc(why);
}

/// Only says it, as nothing that one could set up would let the test run here. It's said past the test harness,
/// which keeps what a good test prints to itself.
pub(crate) fn not_for_this_pc(why: &str) {
    use std::io::Write as _;
    let thread = std::thread::current();
    let _ = writeln!(std::io::stderr(), "skipped: {}: {why}", thread.name().unwrap_or_default());
}
