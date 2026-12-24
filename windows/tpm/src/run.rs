// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! From the start of the process to its end.

use std::fs::File;
use std::io;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::process::ExitCode;

use guesthouse_tpm::state::{Kind, StateFile};

use crate::engine::{self, Engine};
use crate::serve;

pub fn run() -> io::Result<ExitCode> {
    // Before anything of a guest's is read, its state included.
    let jail = guesthouse_jail::windows::applied();
    if !jail.whole() {
        return Err(io::Error::other(format!(
            "this only runs in a jail, and isn't in a whole one: {jail:?}"
        )));
    }
    let (file, found) = StateFile::open(state_file()?, Kind::Full)
        .map_err(|error| io::Error::new(error.kind(), format!("the TPM's state: {error}")))?;
    if let Some(doubt) = found.doubt() {
        eprintln!("guesthouse-tpm: {doubt}");
    }
    let engine = Engine::start(file, found)?;
    let code = serve::serve(engine, engine::cancel(), io::stdin(), io::stdout().lock(), |code| {
        std::process::exit(code)
    })?;
    Ok(if code == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// The file that whoever started this had open for it, by the number of its handle.
fn state_file() -> io::Result<File> {
    let wrong =
        || io::Error::new(io::ErrorKind::InvalidInput, "started without a handle for the TPM's state");
    let mut arguments = std::env::args_os().skip(1);
    let (Some(number), None) = (arguments.next(), arguments.next()) else { return Err(wrong()) };
    let number: usize = number.to_str().and_then(|number| number.parse().ok()).ok_or_else(wrong)?;
    if number == 0 {
        return Err(wrong());
    }
    // SAFETY: whoever started this gave it the handle to have. If the number were another one, this process would
    // stop here or misread one of its own files, and there is none that it could harm.
    let file = File::from(unsafe { OwnedHandle::from_raw_handle(std::ptr::without_provenance_mut(number)) });
    guesthouse_tpm::windows::on_a_disk(file)
}
