//! "Is this program on the card?": the programs with a window, and the adapter each draws on, from
//! Windows' "GPU Engine" counters and, for paravirtual adapters those counters leave out, graphics
//! kernel statistics. Two things are flagged, and only these: a program drawing on Microsoft's Basic
//! Render Driver (software) with no real GPU, and a program the person gave its own "Optimizations
//! for windowed games: off" in Windows' graphics settings, which keeps a copy of every frame. The
//! host's own "Faster Programs in a Window" entries are per folder in HKLM's Direct3D key, not
//! these, so they are never flagged.

use crate::facts::{Label, Tone};

/// An adapter's LUID, as the counters write it: high part, low part.
pub type Luid = (u32, u32);

/// One "GPU Engine" instance: `pid_1234_luid_0x00000000_0x0000D1A3_phys_0_eng_0_engtype_3D`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Engine {
    pub pid: u32,
    pub luid: Luid,
    pub kind: String,
}

pub fn parse_engine(instance: &str) -> Option<Engine> {
    let words: Vec<&str> = instance.split('_').collect();
    let after = |key: &str| words.iter().position(|w| *w == key).map(|at| &words[at + 1..]);
    let pid = after("pid")?.first()?.parse().ok()?;
    let hex =
        |text: &&str| u32::from_str_radix(text.trim_start_matches("0x").trim_start_matches("0X"), 16).ok();
    let luid = after("luid")?;
    let luid = (hex(luid.first()?)?, hex(luid.get(1)?)?);
    let kind = instance.rsplit_once("engtype_")?.1.to_owned();
    Some(Engine { pid, luid, kind })
}

/// Whether Windows' graphics settings for a program, as UserGpuPreferences keeps them
/// (`SwapEffectUpgradeEnable=0;GpuPreference=2;`), turn its windowed-games optimization off.
pub fn keeps_window_copy(preferences: &str) -> bool {
    preferences
        .split(';')
        .filter_map(|pair| pair.split_once('='))
        .any(|(key, value)| key.trim().eq_ignore_ascii_case("SwapEffectUpgradeEnable") && value.trim() == "0")
}

/// Whether an adapter is Windows' software one.
pub fn is_software(adapter: &str) -> bool {
    adapter.to_ascii_lowercase().contains("basic render")
}

/// Sorts and deduplicates adapter names, dropping Basic Render whenever a real GPU is also listed
/// so an idle software engine beside the card does not pollute the row.
pub fn normalize_adapters(mut adapters: Vec<String>) -> Vec<String> {
    adapters.sort();
    adapters.dedup();
    if adapters.iter().any(|a| !is_software(a)) {
        adapters.retain(|a| !is_software(a));
    }
    adapters
}

/// A program with a window, as the tab lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    pub pid: u32,
    /// Its window's title, shown here only: never written to a log or the timeline.
    pub title: String,
    pub exe: String,
    /// The adapters it draws on with a 3D engine, by name.
    pub adapters: Vec<String>,
    pub keeps_copy: bool,
}

/// What a program's row says: its state, why when it is worth a look, and whether its setting can be
/// opened.
pub struct Verdict {
    pub label: Label,
    pub why: Option<&'static str>,
    pub setting: bool,
}

pub fn verdict(program: &Program) -> Verdict {
    if !program.adapters.is_empty() && program.adapters.iter().all(|a| is_software(a)) {
        return Verdict {
            label: Label { text: "Software rendering".into(), tone: Tone::Warning },
            why: Some(
                "Draws without the GPU: slow, and on the CPU. Usually the program picked the wrong adapter, or a setting of its own forces software mode.",
            ),
            setting: true,
        };
    }
    if program.keeps_copy {
        return Verdict {
            label: Label { text: "Window copy kept".into(), tone: Tone::Warning },
            why: Some(
                "Windows' graphics settings for this program turn off \"Optimizations for windowed games\", so each frame is copied once more.",
            ),
            setting: true,
        };
    }
    let label = if program.adapters.is_empty() {
        Label { text: "Desktop only".into(), tone: Tone::Off }
    } else {
        Label { text: "On the card".into(), tone: Tone::Good }
    };
    Verdict { label, why: None, setting: false }
}

/// Programs worth a look first, then by name.
pub fn sort(programs: &mut [Program]) {
    programs.sort_by_key(|p| {
        (verdict(p).label.tone != Tone::Warning, p.adapters.is_empty(), p.title.to_lowercase())
    });
}

#[cfg(test)]
mod tests;
