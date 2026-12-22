//! `guesthouse-screen --app NAME PROGRAM [--start-menu]`: launches a Windows app directly as
//! an app window, with a pure Wayland progress dialog when a display is present.

use guesthouse_app_core::context::Context;
use guesthouse_app_core::failure::Failure;
use guesthouse_app_core::headless::{Opening, ViewerProcess, open_program};
use guesthouse_app_core::log::{log_panics, write_log};
use guesthouse_app_core::machine::Machine;
use guesthouse_app_core::paths::Paths;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::Arc;

pub const ARGUMENT: &str = "--app";
const START_MENU: &str = "--start-menu";
const USAGE: &str = "Usage: guesthouse --app NAME PROGRAM [--start-menu]

Opens PROGRAM of the Windows machine NAME as a window of its own on this desktop. The machine is
started if it is off and continued if it is paused. PROGRAM is a path or name in the guest, such as C:\\Windows\\notepad.exe, or with
--start-menu the id of a Start menu program (guesthouse-vm apps NAME lists them). App windows has to
be on for the machine (guesthouse-vm set NAME app-windows on).";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub machine: String,
    pub program: String,
    pub start_menu: bool,
}

pub fn request(arguments: &[String]) -> Option<Result<Request, String>> {
    let (first, rest) = arguments.split_first()?;
    if first != ARGUMENT {
        return None;
    }
    let start_menu = rest.iter().any(|word| word == START_MENU);
    let words: Vec<&String> = rest.iter().filter(|word| *word != START_MENU).collect();
    Some(match words[..] {
        [machine, program] if !machine.starts_with("--") && !program.starts_with("--") => {
            Ok(Request { machine: machine.clone(), program: program.clone(), start_menu })
        }
        _ => Err(USAGE.to_owned()),
    })
}

struct Started(Child);

impl ViewerProcess for Started {
    fn ended(&mut self) -> Option<String> {
        match self.0.try_wait() {
            Ok(Some(status)) => Some(status.to_string()),
            Ok(None) => None,
            Err(error) => Some(error.to_string()),
        }
    }

    fn end(&mut self) {
        let _ = guesthouse_app_core::app_windows::modes::terminate(self.0.id());
    }
}

pub fn start_viewer(machine: &Machine) -> Result<Box<dyn ViewerProcess>, Failure> {
    let program = Paths::from_process().binary(guesthouse_app_core::screen::PROGRAM);
    let child = Command::new(program)
        .arg(super::ARGUMENT)
        .arg(&machine.id)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|error| Failure(format!("The app windows viewer could not be started: {error}.")))?;
    Ok(Box::new(Started(child)))
}

pub fn run(request: Request) -> ExitCode {
    let token = super::activation::own_token();
    let context = match Context::from_process() {
        Ok(context) => context,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    log_panics(&context);
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && let Some(code) = super::opening::run(Arc::new(context.clone()), request.clone(), token)
    {
        return code;
    }
    let opening =
        Opening { machine: &request.machine, program: &request.program, start_menu: request.start_menu };
    let mut out = std::io::stdout();
    match open_program(&context, &opening, &mut start_viewer, &mut out) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("{failure}");
            let _ = write_log(&context, &format!("guesthouse --app {}: {failure}", request.machine));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(text: &str) -> Vec<String> {
        text.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn only_its_own_argument_asks_for_an_app() {
        assert_eq!(request(&arguments("--app-windows Win11")), None);
        assert_eq!(request(&[]), None);
        assert_eq!(
            request(&arguments("--app Win11 notepad.exe")),
            Some(Ok(Request { machine: "Win11".into(), program: "notepad.exe".into(), start_menu: false }))
        );
        assert_eq!(
            request(&arguments("--app win11 --start-menu Accessories/Paint")),
            Some(Ok(Request {
                machine: "win11".into(),
                program: "Accessories/Paint".into(),
                start_menu: true
            }))
        );
    }

    #[test]
    fn the_app_hands_both_requests_over() {
        let forwarded = guesthouse_app_core::screen::FORWARDED;
        assert!(forwarded.contains(&ARGUMENT) && forwarded.contains(&super::super::ARGUMENT));
    }

    #[test]
    fn a_request_that_is_wrong_says_so() {
        for wrong in ["--app", "--app a", "--app a b c", "--app a --other"] {
            assert!(
                matches!(request(&arguments(wrong)), Some(Err(text)) if text.starts_with("Usage: guesthouse --app"))
            );
        }
    }
}
