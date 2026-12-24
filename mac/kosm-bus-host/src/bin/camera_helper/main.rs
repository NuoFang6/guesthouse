// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! `guesthouse-camera-helper`: gives the PC's camera to one machine, as the user who is signed in, while its
//! guest uses its own. The VMM has a pipe to this program and no way to a camera.
//!
//! For whoever starts it: only for a machine whose camera was turned on. The service serves the pipe itself and hands
//! it down with `--handles`, to a helper that runs as the user whose machine it is and is there only while the guest
//! films. By hand, this makes the pipe: `--sock` with a new random name for each start of the machine, and the VMM
//! once that is there ([`kosm_bus_host::packet_pipe`]). A VMM in a container only gets in if `--container` has that
//! one's SID.

#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(windows)]
mod media;
#[cfg(windows)]
mod picture;
#[cfg(windows)]
mod serve;

#[cfg(not(windows))]
fn main() {
    eprintln!(
        "guesthouse-camera-helper is for Windows. The other hosts give a guest a camera in their own way."
    );
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(match serve::run(&args) {
        Ok(end) => end as i32,
        Err(error) => {
            eprintln!("guesthouse-camera-helper: {error}");
            1
        }
    });
}
