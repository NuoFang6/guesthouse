//! Plugins: programs anyone can write that work beside a machine, each in a process of its own. The
//! manifest, the shelf, the consent, what a machine keeps and the link's messages are
//! `guesthouse_plugins_core`'s, which every host can build on. This module is the Linux host's part:
//! where the plugins are (`shelf`), what a machine has agreed to and runs (`machine`), and
//! `guesthouse-plugin-host`, the program that runs them for a running machine (`host`).
//!
//! `guesthouse-plugin-host MACHINE` is a program of its own per running machine that has a plugin to
//! run, as `guesthouse-remote-view` is: it is detached, starts once the start's final desktop is up so
//! a start's QEMU launches don't make it come and go, outlives the app, ends by itself once the machine
//! is off, and is ended in every stop path. It never runs in the daemon or in a jail. For each plugin it
//! serves a socket of the plugin's own in the slot's notes folder, which no jail reaches and only this
//! user can open, starts the plugin's program with that socket in its environment, or waits for the
//! user's own program to connect to it (`run = "external"`), keeps the program's output in a log of its
//! own, and starts a program that stopped again, a few times, after a wait (`companion`). A plugin is
//! handed nothing but what the user granted it on this machine, and only through its link (`link`):
//! it never gets the agent, QEMU's monitor, a token or a machine's files. Its guest ports are made at
//! the machine's start, and handed out by the program (`ports`). Its payload for a Windows guest is
//! installed by the start itself, through the agent, never by the program.
//!
//! What the app calls, and where:
//!
//! - [`apply`] after a start, which starts the program when the machine has a plugin to run, and
//!   [`end`] when the machine stops. Both are safe to call when the other has already happened.
//! - [`enable`], [`disable`], [`install`] and [`remove`] for the Plugins card and `guesthouse-vm
//!   plugins`. A running machine's program sees the change in the machine's file and starts or ends
//!   the plugin by itself.
//! - [`pid`] and [`read_state`] to say how each plugin runs.
//! - [`planned_ports`] for QEMU's words at a start, and [`firewall_rules`] for Windows' firewall.
//! - [`keep_payloads`] once a start's desktop is up, before [`apply`], which installs the plugins'
//!   Windows payloads and takes out the ones no longer wanted (`payloads`).
//! - [`wants_mirror`] at a start, for the daemon to serve a mirror to a plugin that may watch the screen.

mod companion;
mod events;
mod host;
mod link;
mod machine;
mod payloads;
mod ports;
mod process;
pub mod provider;
mod shelf;
mod state;

pub use companion::LOG_MOST_BYTES;
pub use events::Look;
pub use host::Host;
pub use link::{Connection, Listener};
pub use machine::{
    Enabling, OnMachine, Runnable, agreed_as_is, apply, compatible, disable, enable, log_file, on_machine,
    os_word, runnable, set_setting, wants_mirror,
};
pub use payloads::{
    INSTALLER_SECONDS, PlannedPayload, SCRIPT as PAYLOAD_SCRIPT, keep_payloads, key_file, planned_payloads,
    read_key, take_out_now, touches_guest,
};
pub use ports::{
    FirewallRule, PlannedPort, SERIAL_PORTS_MOST, firewall_rules, has_serial_ports, keep_started_ports,
    planned_ports,
};
pub use process::{end, pid, reap, start, write_pid_file};
pub use shelf::{install, listing, remove};
pub use state::{HostState, PluginRun, Process, RunState, Said, read_state, socket_path};

/// The program's name, and what the app recognises it by in `/proc`.
pub const PROGRAM: &str = "guesthouse-plugin-host";
/// In the slot's notes folder: the program's pid and its start time, as remote view's has them.
pub const PID_FILE: &str = "plugin-host.pid";
/// In the slot's notes folder: each plugin's socket, and the program's note of how each runs.
pub const FOLDER: &str = "plugins";
/// What a plugin's program finds in its environment: its socket, its id, the machine's id, and the
/// folder it keeps its own files in.
pub const SOCKET_VARIABLE: &str = "GUESTHOUSE_PLUGIN_SOCKET";
pub const PLUGIN_VARIABLE: &str = "GUESTHOUSE_PLUGIN";
pub const MACHINE_VARIABLE: &str = "GUESTHOUSE_MACHINE";
pub const STATE_VARIABLE: &str = "GUESTHOUSE_PLUGIN_STATE";

impl From<guesthouse_plugins_core::Failure> for crate::Failure {
    fn from(failure: guesthouse_plugins_core::Failure) -> Self {
        Self(failure.0)
    }
}
