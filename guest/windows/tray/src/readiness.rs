//! Readiness: Windows settings that cost frames in a VM, looked at once when asked. It only looks;
//! each row's button opens the setting so the person decides. Rows show only where Windows said.

/// How a row stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    Good,
    LookAt,
    /// Right as it is, though it may look odd.
    ByDesign,
}

impl Standing {
    pub fn text(self) -> &'static str {
        match self {
            Standing::Good => "Good",
            Standing::LookAt => "Look at",
            Standing::ByDesign => "By design",
        }
    }
}

/// A screen's refresh now and the most its mode list offers at the same size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screen {
    pub name: String,
    pub hertz: u32,
    pub most: u32,
    pub hdr_on: Option<bool>,
}

/// What a check reads; None where Windows didn't say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inputs {
    pub memory_integrity: Option<bool>,
    pub vbs: Option<bool>,
    /// The active power plan's GUID, lower case, and name.
    pub power_plan: Option<(String, String)>,
    pub game_mode: Option<bool>,
    pub screens: Vec<Screen>,
    /// Free and total bytes on C:.
    pub c_drive: Option<(u64, u64)>,
    pub defender_realtime: Option<bool>,
    /// How many paths are excluded from scanning; None when this user may not read them.
    pub defender_exclusions: Option<u32>,
}

/// One row: what, its value, how it stands, why, and the setting a button opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub what: String,
    pub value: String,
    pub standing: Standing,
    pub why: Option<String>,
    pub button: Option<(&'static str, &'static str)>,
}

const HIGH_PERFORMANCE: &str = "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c";
const BALANCED: &str = "381b4222-f694-41f0-9685-ff5bb260df2e";
const ULTIMATE: &str = "e9a42b02-d5df-448d-aa00-03f14749eb61";
/// Free space under this share of the drive is low.
const LOW_FREE_PERCENT: u64 = 10;

const DISPLAY: (&str, &str) = ("Open setting", "ms-settings:display");
const POWER: (&str, &str) = ("Open setting", "ms-settings:powersleep");
const GAMING: (&str, &str) = ("Open setting", "ms-settings:gaming-gamemode");
const CORE_ISOLATION: (&str, &str) = ("Open setting", "windowsdefender://coreisolation");
const STORAGE: (&str, &str) = ("Open setting", "ms-settings:storagesense");
const DEFENDER: (&str, &str) = ("Open Defender", "windowsdefender://threatsettings");

fn check(
    what: &str,
    value: impl Into<String>,
    standing: Standing,
    why: Option<&str>,
    button: Option<(&'static str, &'static str)>,
) -> Check {
    Check { what: what.to_owned(), value: value.into(), standing, why: why.map(str::to_owned), button }
}

fn on_off(on: bool) -> &'static str {
    if on { "On" } else { "Off" }
}

pub fn checks(inputs: &Inputs) -> Vec<Check> {
    let mut out = Vec::new();
    match (inputs.memory_integrity, inputs.vbs) {
        (Some(true), _) => out.push(check(
            "Memory integrity",
            "On",
            Standing::LookAt,
            Some("Windows checks drivers' code in a second VM inside this one, which costs frames and CPU. Turn it off if games stutter."),
            Some(CORE_ISOLATION),
        )),
        (_, Some(true)) => out.push(check(
            "Virtualization-based security",
            "On",
            Standing::LookAt,
            Some("Windows runs part of itself in a VM inside this one, which costs frames and CPU."),
            Some(CORE_ISOLATION),
        )),
        (Some(false), _) => out.push(check("Memory integrity", "Off", Standing::Good, None, None)),
        _ => {}
    }
    if let Some((guid, name)) = &inputs.power_plan {
        let good = [HIGH_PERFORMANCE, BALANCED, ULTIMATE].contains(&guid.as_str());
        out.push(if good {
            check("Power plan", name.clone(), Standing::Good, None, None)
        } else {
            check(
                "Power plan",
                name.clone(),
                Standing::LookAt,
                Some("Windows slows the CPU down to save power. Balanced or High performance suits a VM."),
                Some(POWER),
            )
        });
    }
    if let Some(on) = inputs.game_mode {
        out.push(if on {
            check("Game Mode", "On", Standing::Good, None, None)
        } else {
            check(
                "Game Mode",
                "Off",
                Standing::LookAt,
                Some("Game Mode gives the game in front the CPU before background work."),
                Some(GAMING),
            )
        });
    }
    for screen in &inputs.screens {
        let what = if inputs.screens.len() > 1 {
            format!("Refresh rate, {}", screen.name)
        } else {
            "Refresh rate".to_owned()
        };
        if screen.most > screen.hertz && screen.hertz > 1 {
            out.push(Check {
                what,
                value: format!("{} Hz of {} Hz", screen.hertz, screen.most),
                standing: Standing::LookAt,
                why: Some("This screen can run faster than it does now.".to_owned()),
                button: Some(DISPLAY),
            });
        } else if screen.hertz > 1 {
            out.push(Check {
                what,
                value: format!("{} Hz", screen.hertz),
                standing: Standing::Good,
                why: None,
                button: None,
            });
        }
    }
    // What Windows has, as a fact. Whether the host's viewer shows HDR is the host's to know: on one that does, On
    // is right, and nothing here can tell which host this is.
    for screen in inputs.screens.iter().filter(|s| s.hdr_on.is_some()) {
        let what = if inputs.screens.len() > 1 { format!("HDR, {}", screen.name) } else { "HDR".to_owned() };
        let value = if screen.hdr_on == Some(true) { "On" } else { "Off" };
        out.push(Check { what, value: value.into(), standing: Standing::Good, why: None, button: None });
    }
    if let Some((free, total)) = inputs.c_drive.filter(|(_, total)| *total > 0) {
        let percent = free * 100 / total;
        let value = format!("{} free ({percent} %)", size_text(free));
        out.push(if percent < LOW_FREE_PERCENT {
            check(
                "Free space on C:",
                value,
                Standing::LookAt,
                Some("Windows and games slow down, and updates fail, on a nearly full drive."),
                Some(STORAGE),
            )
        } else {
            check("Free space on C:", value, Standing::Good, None, None)
        });
    }
    match (inputs.defender_realtime, inputs.defender_exclusions) {
        (Some(true), Some(0)) => out.push(check(
            "Defender scanning",
            "On, no exclusions",
            Standing::LookAt,
            Some("Real-time scanning checks every file a game loads. Add your games' folder as an exclusion if loading stutters."),
            Some(DEFENDER),
        )),
        (Some(true), Some(n)) => out.push(check(
            "Defender scanning",
            format!("On, {n} {}", if n == 1 { "exclusion" } else { "exclusions" }),
            Standing::Good,
            None,
            None,
        )),
        (Some(on), _) => out.push(check("Defender scanning", on_off(on), Standing::Good, None, None)),
        _ => {}
    }
    out
}

/// Bytes as `212 GB`, in powers of 1000 as Windows' Explorer doesn't but the drive's maker does.
pub fn size_text(bytes: u64) -> String {
    const GB: u64 = 1_000_000_000;
    if bytes >= 10 * GB {
        format!("{} GB", bytes / GB)
    } else {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    }
}

/// The header's chip: how many could be better.
pub fn summary(checks: &[Check]) -> (usize, String) {
    let n = checks.iter().filter(|c| c.standing == Standing::LookAt).count();
    (n, if n == 0 { "All good".to_owned() } else { format!("{n} could be better") })
}

#[cfg(test)]
mod tests;
