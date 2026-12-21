// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Command-line launch options matching the legacy Swift `LaunchOptions` and E2E flags.

use std::path::PathBuf;

use crate::shell::prefs::{AppSurface, AppThemeMode};

/// Agent transport requested on the command line or by `GUESTHOUSE_AGENT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentMode {
    Xpc,
    Socket,
}

/// Parsed startup options for `Guesthouse`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LaunchOptions {
    pub support_dir: Option<PathBuf>,
    pub start_machine: Option<String>,
    pub shut_down_machine: Option<String>,
    pub force_off_machine: Option<String>,
    pub screen_machine: Option<String>,
    pub osmose: Option<(String, String)>,
    pub share_machine: Option<String>,
    pub pair_machine: Option<String>,
    pub accept_machine: Option<String>,
    pub decline_machine: Option<String>,
    pub import_path: Option<PathBuf>,
    pub initial_tab: Option<String>,
    pub initial_theme: Option<AppThemeMode>,
    pub initial_surface: Option<AppSurface>,
    pub agent_mode: Option<AgentMode>,
    pub fake_agent: Option<PathBuf>,
    pub unregister_agent: bool,
    pub print_states: bool,
    pub quit_after_secs: Option<f64>,
    pub at_login: bool,
    pub show_help: bool,
}

/// Single-instance activation command forwarded from a second launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecondLaunchAsk {
    Focus,
    Start(String),
    ShutDown(String),
    ForceOff(String),
    Screen(String),
    Osmose(String, String),
    Import(PathBuf),
}

pub(crate) fn osmose_ids(text: &str) -> Option<(String, String)> {
    let (machine, program) = text.split_once(':')?;
    let valid =
        |s: &str| s.len() == 32 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    (valid(machine) && valid(program)).then(|| (machine.into(), program.into()))
}

impl LaunchOptions {
    /// Parses CLI arguments (excluding argv[0]), returning validated options or an error.
    pub fn parse_from<'a>(args: impl IntoIterator<Item = &'a str>) -> Result<Self, String> {
        let mut out = Self::default();
        let mut it = args.into_iter().peekable();
        while let Some(arg) = it.next() {
            match arg {
                "-h" | "--help" => out.show_help = true,
                "--support-dir" => out.support_dir = Some(PathBuf::from(next_val(&mut it, arg)?)),
                "--start" => out.start_machine = Some(next_val(&mut it, arg)?.to_string()),
                "--shut-down" => out.shut_down_machine = Some(next_val(&mut it, arg)?.to_string()),
                "--force-off" => out.force_off_machine = Some(next_val(&mut it, arg)?.to_string()),
                "--osmose" => {
                    out.osmose = Some(osmose_ids(next_val(&mut it, arg)?).ok_or("invalid Osmose shortcut")?);
                }
                "--screen" => out.screen_machine = Some(next_val(&mut it, arg)?.to_string()),
                "--share" => out.share_machine = Some(next_val(&mut it, arg)?.to_string()),
                "--pair" => out.pair_machine = Some(next_val(&mut it, arg)?.to_string()),
                "--accept" => out.accept_machine = Some(next_val(&mut it, arg)?.to_string()),
                "--decline" => out.decline_machine = Some(next_val(&mut it, arg)?.to_string()),
                "--import" | "--install" => {
                    out.import_path = Some(PathBuf::from(next_val(&mut it, arg)?));
                }
                "--tab" => out.initial_tab = Some(next_val(&mut it, arg)?.to_string()),
                "--theme" => {
                    out.initial_theme = Some(match next_val(&mut it, arg)?.to_lowercase().as_str() {
                        "light" => AppThemeMode::Light,
                        "dark" => AppThemeMode::Dark,
                        "system" => AppThemeMode::System,
                        other => return Err(format!("unknown --theme '{other}'")),
                    });
                }
                "--backdrop" => {
                    out.initial_surface = Some(match next_val(&mut it, arg)?.to_lowercase().as_str() {
                        "frosted" => AppSurface::Frosted,
                        "subtle" => AppSurface::Subtle,
                        "solid" => AppSurface::Solid,
                        other => return Err(format!("unknown --backdrop '{other}'")),
                    });
                }
                "--agent" => {
                    let v = next_val(&mut it, arg)?;
                    out.agent_mode = Some(match v {
                        "socket" => AgentMode::Socket,
                        "xpc" => AgentMode::Xpc,
                        other => return Err(format!("unknown --agent mode '{other}' (expected socket|xpc)")),
                    });
                }
                "--fake-agent" => out.fake_agent = Some(PathBuf::from(next_val(&mut it, arg)?)),
                "--unregister-agent" => out.unregister_agent = true,
                "--print-states" => out.print_states = true,
                "--quit-after" => {
                    let v = next_val(&mut it, arg)?;
                    let secs: f64 = v.parse().map_err(|_| format!("invalid --quit-after value '{v}'"))?;
                    if !secs.is_finite() || secs < 0.0 {
                        return Err(format!("--quit-after must be non-negative (got '{v}')"));
                    }
                    out.quit_after_secs = Some(secs);
                }
                "--at-login" => out.at_login = true,
                other if !other.starts_with('-') && other.ends_with(".guesthouse") => {
                    out.import_path = Some(PathBuf::from(other));
                }
                other if other.starts_with("-psn_") => {}
                other => return Err(format!("unknown argument '{other}'")),
            }
        }
        Ok(out)
    }

    /// Returns the human-readable usage string.
    pub fn usage() -> &'static str {
        "usage: Guesthouse [--support-dir PATH] [--start NAME] [--shut-down NAME] \
         [--force-off NAME] [--screen NAME] [--share NAME] [--pair NAME] [--accept NAME] \
         [--decline NAME] [--import PATH] [--tab TAB] [--theme light|dark|system] \
         [--backdrop frosted|subtle|solid] [--agent socket|xpc] [--fake-agent PATH] \
         [--unregister-agent] [--print-states] [--quit-after SECS] [--at-login]"
    }

    /// Returns the forwardable ask if a second instance should hand off to the first.
    pub fn second_launch_ask(&self) -> SecondLaunchAsk {
        if let Some(path) = &self.import_path {
            return SecondLaunchAsk::Import(path.clone());
        }
        if let Some((machine, program)) = &self.osmose {
            return SecondLaunchAsk::Osmose(machine.clone(), program.clone());
        }
        if let Some(name) = &self.screen_machine {
            return SecondLaunchAsk::Screen(name.clone());
        }
        if let Some(name) = &self.start_machine {
            return SecondLaunchAsk::Start(name.clone());
        }
        if let Some(name) = &self.shut_down_machine {
            return SecondLaunchAsk::ShutDown(name.clone());
        }
        if let Some(name) = &self.force_off_machine {
            return SecondLaunchAsk::ForceOff(name.clone());
        }
        SecondLaunchAsk::Focus
    }
}

fn next_val<'a, I: Iterator<Item = &'a str>>(it: &mut I, flag: &str) -> Result<&'a str, String> {
    it.next().ok_or_else(|| format!("missing value after {flag}"))
}
