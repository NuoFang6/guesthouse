//! The daemon: one process per VM.
//!
//! A slot says which VM this is, and everything the process touches is named from it, so two
//! daemons can never share a file. [`server::Server`] accepts QEMU's two channels, and one thread
//! runs every message through [`router::Router`] to the session. [`viewer::ViewerPort`] serves the
//! frame socket from that same thread. The guest's memory comes from the app as descriptors: see
//! [`handover`]. For a QEMU of someone else's it comes as two files instead: see [`memory_files`].

// Linux only: the daemon is QEMU's peer on a Linux host. Other systems get an empty crate.
#![cfg(target_os = "linux")]

pub mod card_choice;
mod card_wake;
mod control;
pub mod desktop_note;
pub mod display_note;
pub mod environment;
pub mod gpu_note;
pub mod guest_memory;
pub mod handover;
pub mod jail;
/// Which build this is, as the shell has it.
pub use guesthouse_daemon_shell::BUILD_ID;
/// The log lines, which moved to `guesthouse-daemon-shell` as they were and are still here by this
/// name.
pub use guesthouse_daemon_shell::logger;
pub mod memory_files;
pub mod note_file;
pub mod park;
pub mod ports;
pub mod publisher;
pub mod router;
pub mod server;
#[cfg(feature = "nvidia")]
pub mod setup;
pub mod slot;
pub mod startup;
#[cfg(any(feature = "nvidia", feature = "amd", feature = "intel"))]
mod store;
pub mod use_note;
#[cfg(any(feature = "amd", feature = "intel"))]
pub mod vendor_setup;
pub mod viewer;
