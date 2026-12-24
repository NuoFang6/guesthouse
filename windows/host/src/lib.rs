//! Guest machines on a Windows host: making a machine's disks from a Windows or Ubuntu ISO, and
//! running it through HCS with the host's card by GPU-PV. The work is the same whoever asks for it,
//! `guesthouse-hcs-boot` on the command line or the Guesthouse service for the app, so it says what
//! it's doing through an [`events::Sink`] and is told what to do by [`settings`].
//!
//! A machine may be given Guesthouse's own VMM in place of HCS, which [`native_vmm`] is about.
//!
//! What a machine is and what goes on its disks builds on every system, so its tests run anywhere.
//! [`windows`], the work itself, is Windows only.

// Anything on a guest's disk goes through `guest_volume`. Tests make their own folders.
#![cfg_attr(test, allow(clippy::disallowed_methods))]

pub mod announce;
pub mod awake;
pub mod copied;
pub mod drive_setup;
pub mod events;
pub mod firmware_state;
pub mod guest;
pub mod guest_ctl;
pub mod hyper_v;
pub mod identity;
pub mod machine;
pub mod moving_over;
pub mod native_vmm;
pub mod network;
pub mod printable;
pub mod record;
pub mod screen;
pub mod settings;
pub mod snapshots;
pub mod ssh;
pub mod wim_info;
#[cfg(windows)]
pub mod windows;

/// On Unix a program that is being started has, until it runs, a copy of every socket that is open here, and its
/// port stays taken until then. A test that needs a port to be free once its socket is closed reads this, and one
/// that starts programs writes it.
#[cfg(test)]
static STARTING_PROGRAMS: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// `command`'s output, with no test meanwhile that needs a port to be free.
#[cfg(all(test, unix))]
fn output_of(command: &mut std::process::Command) -> std::io::Result<std::process::Output> {
    let _alone = STARTING_PROGRAMS.write().unwrap_or_else(|poisoned| poisoned.into_inner());
    command.output()
}
