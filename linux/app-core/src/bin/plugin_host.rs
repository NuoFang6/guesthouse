//! `guesthouse-plugin-host MACHINE`: runs a machine's plugins while it runs: a socket for each, the
//! programs they bring, and the events they asked for. It outlives the app, and ends with the machine.

#[cfg(target_os = "linux")]
#[path = "plugin_host/linux.rs"]
mod linux;

#[cfg(target_os = "linux")]
use linux::main;

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("guesthouse-plugin-host runs on Linux only.");
    std::process::ExitCode::FAILURE
}
