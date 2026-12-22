//! Guesthouse's own program in a Windows guest, one program in three parts:
//! - `guesthouse-guest agent`: the agent the service runs (see [`agent`]);
//! - the service itself ([`service`]), run as a copy named `guesthouse-agent-<hash>.exe "DATA"`;
//! - the helper in each user's session ([`helper`]), run as a copy named `guesthouse-session-<hash>.exe`.
//!
//! guest-tools.ps1 makes the two copies, named for the program's bytes as it named the C# programs
//! for their source, so a new program goes through the hand-over and the helpers' change as before;
//! the copies go by their own name. `service DATA` and `session` name the same parts by hand.
//! `guesthouse-guest in-session` is the agent's scripts' way to a user's session ([`in_session`]),
//! and `guesthouse-guest take-over` makes the display driver's display the only one ([`take_over`]).

// No console window in any part: the service and the agent have no screen, and the session's helper
// would flash one at each sign-in. The agent's PowerShell still talks to it through pipes.
#![windows_subsystem = "windows"]

// What has no Windows in it builds and tests everywhere; only the Windows side uses all of it.
#[cfg_attr(not(windows), allow(dead_code))]
mod agent;
#[cfg_attr(not(windows), allow(dead_code))]
mod broker;
#[cfg(windows)]
mod controller;
#[cfg_attr(not(windows), allow(dead_code))]
mod helper;
#[cfg_attr(not(windows), allow(dead_code))]
mod in_session;
#[cfg(windows)]
mod service;
#[cfg_attr(not(windows), allow(dead_code))]
mod stamp;
#[cfg_attr(not(windows), allow(dead_code))]
mod take_over;
#[cfg_attr(not(windows), allow(dead_code))]
mod viewer;

/// This program's own file, beside the copies of it that are the service and the sessions' helpers.
#[cfg_attr(not(windows), allow(dead_code))]
const PROGRAM: &str = "guesthouse-guest.exe";
/// The parts any copy does when it is asked by word: the viewer's helpers run as whichever copy the
/// session's helper is, and the agent as the service's when the program itself doesn't run.
const BY_WORD: [&str; 2] = ["viewer", "agent"];

fn main() {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let named = mode_by_name(words.first().map(String::as_str));
    let code = match named.or(words.first().map(String::as_str)) {
        Some("service") if named.is_some() => run_service(&words),
        Some("service") => run_service(&words[1..]),
        Some("session") if named.is_some() => run_helper(&words),
        Some("session") => run_helper(&words[1..]),
        Some("app-windows-serial") => run_viewer("app-windows-serial"),
        Some("viewer") => run_viewer(words.get(1).map_or("", String::as_str)),
        Some("in-session") => run_in_session(&words[1..]),
        Some("take-over") => run_take_over(&words[1..]),
        Some("agent") => match agent::Options::parse(&words[1..]) {
            Ok(options) => run_agent(options),
            Err(why) => {
                eprintln!("{why}");
                64
            }
        },
        Some("--version") => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            0
        }
        _ => {
            eprintln!(
                "usage: guesthouse-guest agent [--token-file FILE] [--port N] [--restart-on-change] [--any-machine]\n       guesthouse-guest service DATA | session"
            );
            64
        }
    };
    std::process::exit(code);
}

#[cfg(windows)]
fn run_agent(options: agent::Options) -> i32 {
    agent::windows::run(&options)
}

#[cfg(not(windows))]
fn run_agent(_options: agent::Options) -> i32 {
    eprintln!("the agent runs in a Windows guest");
    1
}

/// The part a copy of this program is, by the name guest-tools.ps1 gave it, or None for its own name.
fn mode_by_name(first_word: Option<&str>) -> Option<&'static str> {
    let exe = std::env::current_exe().ok()?;
    mode_of(exe.file_stem()?.to_str()?, first_word)
}

fn mode_of(stem: &str, first_word: Option<&str>) -> Option<&'static str> {
    if first_word.is_some_and(|word| BY_WORD.contains(&word)) {
        return None;
    }
    let stem = stem.to_ascii_lowercase();
    if matches!(stem.as_str(), "guesthouseosmose" | "guesthouseappwindows") {
        Some("app-windows-serial")
    } else if stem.starts_with("guesthouse-agent-") {
        Some("service")
    } else if stem.starts_with("guesthouse-session-") {
        Some("session")
    } else {
        None
    }
}

#[cfg(windows)]
fn run_service(args: &[String]) -> i32 {
    service::run(args)
}

#[cfg(windows)]
fn run_helper(args: &[String]) -> i32 {
    helper::windows::run(args)
}

#[cfg(windows)]
fn run_viewer(name: &str) -> i32 {
    viewer::windows::run(name)
}

#[cfg(not(windows))]
fn run_viewer(_name: &str) -> i32 {
    eprintln!("the viewer's helpers run in a Windows guest");
    1
}

#[cfg(windows)]
fn run_in_session(args: &[String]) -> i32 {
    in_session::windows::run(args)
}

#[cfg(not(windows))]
fn run_in_session(_args: &[String]) -> i32 {
    eprintln!("the users' sessions are a Windows guest's");
    1
}

#[cfg(windows)]
fn run_take_over(args: &[String]) -> i32 {
    take_over::windows::run(args)
}

#[cfg(not(windows))]
fn run_take_over(_args: &[String]) -> i32 {
    eprintln!("the display driver's display is a Windows guest's");
    1
}

#[cfg(not(windows))]
fn run_service(_args: &[String]) -> i32 {
    eprintln!("the service runs in a Windows guest");
    1
}

#[cfg(not(windows))]
fn run_helper(_args: &[String]) -> i32 {
    eprintln!("the session helper runs in a Windows guest");
    1
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_copy_goes_by_its_name() {
        assert_eq!(super::mode_of("guesthouse-agent-c809b77f4319", None), Some("service"));
        assert_eq!(super::mode_of("Guesthouse-Session-d95ee88f3c82", None), Some("session"));
        assert_eq!(super::mode_of("GuesthouseOsmose", None), Some("app-windows-serial"));
        assert_eq!(super::mode_of("GuesthouseAppWindows", None), Some("app-windows-serial"));
        assert_eq!(super::mode_of("guesthouse-guest", None), None);
        assert_eq!(super::mode_of("guesthouse-agent", None), None);
    }

    /// The service is given the folder of its log, which is no word of ours, and starts its own copy as
    /// the agent where the program doesn't run.
    #[test]
    fn a_copy_does_what_it_is_asked_by_word() {
        let service = "guesthouse-agent-c809b77f4319";
        assert_eq!(super::mode_of(service, Some(r"C:\ProgramData\Guesthouse")), Some("service"));
        assert_eq!(super::mode_of(service, Some("agent")), None);
        assert_eq!(super::mode_of("guesthouse-session-d95ee88f3c82", Some("viewer")), None);
    }
}
