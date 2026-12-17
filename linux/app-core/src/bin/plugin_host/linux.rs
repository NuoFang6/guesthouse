use guesthouse_app_core::context::Context;
use guesthouse_app_core::machine::{id_from_argument, load};
use guesthouse_app_core::plugins::{self, Host, PID_FILE};
use guesthouse_relay::signal;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

/// The longest it waits for a plugin's packet before it looks at its programs and the machine again.
const WAIT: Duration = Duration::from_millis(200);
const PROCESSES: &str = "/proc";

pub fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [machine] = &arguments[..] else {
        eprintln!("usage: guesthouse-plugin-host MACHINE");
        return ExitCode::from(2);
    };
    match run(machine) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("guesthouse-plugin-host: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(machine: &str) -> Result<(), String> {
    let context = Context::from_process().map_err(|failure| failure.0)?;
    context.keep_private();
    let machine = id_from_argument(&context, machine)
        .and_then(|id| load(&context, &id))
        .map_err(|failure| failure.0)?;
    signal::watch_for_end().map_err(|error| error.to_string())?;
    let notes = context.notes_folder(None);
    plugins::write_pid_file(&notes, Path::new(PROCESSES)).map_err(|error| error.to_string())?;
    let mut host = Host::new(&context, machine);
    while host.serves_any() && !signal::asked_to_end() && host.turn(WAIT) {}
    host.end();
    let _ = std::fs::remove_file(notes.join(PID_FILE));
    Ok(())
}
