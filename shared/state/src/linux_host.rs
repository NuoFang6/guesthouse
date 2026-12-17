//! The Linux host's machine states: the common ones in [`crate::common`], whose first five and
//! their words are the Linux host's own, and the last, `Paused`, once pause is turned on there. It
//! never has the stalled shutdown or the failed machine. The app shows them by their words and never
//! sends them anywhere.

pub use crate::common::State;

#[cfg(test)]
mod tests;
