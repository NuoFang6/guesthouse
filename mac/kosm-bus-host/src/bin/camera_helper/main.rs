// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! `guesthouse-camera-helper`: gives the PC's camera to one machine, as the user who is signed in, while its
//! guest uses its own. The VMM has a pipe to this program and no way to a camera.
//!
//! For whoever starts it, as for the sound helper: only for a machine whose camera was turned on, one for each
//! start of the machine, with a new random name for the pipe, and the VMM once that is there
//! ([`kosm_bus_host::packet_pipe`]). A VMM in a container only gets in if `--container` has that one's SID.

#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(windows)]
mod media;
#[cfg(windows)]
mod picture;
#[cfg(windows)]
mod serve;

#[cfg(not(windows))]
fn main() {
    eprintln!("guesthouse-camera-helper is for Windows. The other hosts have a camera of their own way.");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(error) = serve::run(&args) {
        eprintln!("guesthouse-camera-helper: {error}");
        std::process::exit(1);
    }
}
