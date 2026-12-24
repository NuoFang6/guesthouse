//! Whether a folder has every file that the service asks for before it starts a machine on Guesthouse's own VMM, by
//! the service's own check (`Parts::are_there`). `scripts/windows-setup.ps1` runs it on what it packed:
//!
//!     cargo run -p guesthouse-host-windows --example own_vmm_parts -- FOLDER

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use guesthouse_host_windows::windows::native_vmm::Parts;
    use std::process::ExitCode;

    let Some(folder) = std::env::args_os().nth(1) else {
        eprintln!("own_vmm_parts FOLDER");
        return ExitCode::from(2);
    };
    match Parts::in_folder(folder.as_ref()).are_there() {
        Ok(()) => ExitCode::SUCCESS,
        Err(missing) => {
            eprintln!("{missing}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("The service runs only on Windows.");
}
