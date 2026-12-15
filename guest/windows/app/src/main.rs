//! Guesthouse's own program in a Windows guest, one program in three parts:
//! - `guesthouse-guest agent`: the agent the service runs (see [`agent`]), in place of `agent.ps1`;
//! - the service itself ([`service`]), run as a copy named `guesthouse-agent-<hash>.exe "DATA"`;
//! - the helper in each user's session ([`helper`]), run as a copy named `guesthouse-session-<hash>.exe`.
//!
//! guest-tools.ps1 makes the two copies, named for the program's bytes as it named the C# programs
//! for their source, so a new program goes through the hand-over and the helpers' change as before;
//! the copies go by their own name. `service DATA` and `session` name the same parts by hand.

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
#[cfg(windows)]
mod service;
#[cfg_attr(not(windows), allow(dead_code))]
mod stamp;
#[cfg_attr(not(windows), allow(dead_code))]
mod viewer;

fn main() {
    let words: Vec<String> = std::env::args().skip(1).collect();
    // The viewer's helpers run as whichever copy of this program the session's helper is, so their
    // word goes before the copy's name.
    let viewer = words.first().is_some_and(|word| word == "viewer");
    let code = match if viewer {
        Some("viewer")
    } else {
        mode_by_name().or(words.first().map(String::as_str))
    } {
        Some("service") if mode_by_name().is_some() => run_service(&words),
        Some("service") => run_service(&words[1..]),
        Some("session") if mode_by_name().is_some() => run_helper(&words),
        Some("session") => run_helper(&words[1..]),
        Some("app-windows-serial") => run_viewer("app-windows-serial"),
        Some("viewer") => run_viewer(words.get(1).map_or("", String::as_str)),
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
fn mode_by_name() -> Option<&'static str> {
    let exe = std::env::current_exe().ok()?;
    mode_of(exe.file_stem()?.to_str()?)
}

fn mode_of(stem: &str) -> Option<&'static str> {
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
        assert_eq!(super::mode_of("guesthouse-agent-c809b77f4319"), Some("service"));
        assert_eq!(super::mode_of("Guesthouse-Session-d95ee88f3c82"), Some("session"));
        assert_eq!(super::mode_of("GuesthouseOsmose"), Some("app-windows-serial"));
        assert_eq!(super::mode_of("GuesthouseAppWindows"), Some("app-windows-serial"));
        assert_eq!(super::mode_of("guesthouse-guest"), None);
        assert_eq!(super::mode_of("guesthouse-agent"), None);
    }
}
