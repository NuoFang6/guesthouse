//! Pure text, number and state formatting for the Performance page, with no GPUI dependency so
//! every rule is tested on every system: bare driver version, heading summary, Graphics APIs rows,
//! GravityMark preset and install hints, runnable API filtering, elapsed time and progress fill.

use super::model::{APIS, ApiSupport, BenchResult, Guest, Preset, Support, System};
use super::reference;
use crate::monitor::bundle::utc;
use crate::monitor::model::Api;
use std::time::{SystemTime, UNIX_EPOCH};

/// Official website opened only when the user clicks "Open the website".
pub const GRAVITYMARK_URL: &str = "https://gravitymark.tellusim.com/";
/// Typical duration of a GravityMark benchmark run, used to scale the running bar.
const EXPECTED_RUN_SECS: f32 = 170.0;
/// Running progress bar stops short of full so it never claims completion before the process ends.
const MAX_RUNNING_SHARE: f32 = 0.96;
const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;
const BYTES_PER_GIB: f64 = 1024.0 * 1024.0 * 1024.0;
/// 2026-01-01T00:00:00Z: earlier timestamps come from an unset clock and are not shown.
const EARLIEST_SHOWN_UNIX: u64 = 1_767_225_600;
/// One day of headroom above the current clock for time-zone or minor clock differences.
const FUTURE_DATE_GRACE_SECS: u64 = 86_400;

/// The page's top heading and the single-line machine summary beneath it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heading {
    pub title: String,
    pub subtitle: String,
}

/// Colour tone for an API row's status pill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PillTone {
    Green,
    Amber,
    Grey,
    Red,
}

/// One row of the Graphics APIs card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiRow {
    pub title: &'static str,
    pub detail: String,
    pub note: Option<String>,
    pub version: Option<String>,
    pub fps: Option<String>,
    pub pill: Option<(String, PillTone)>,
    pub accessible_text: String,
}

/// Formats an unsigned integer with comma thousands separators (`200000` -> `"200,000"`).
pub fn format_u64(n: u64) -> String {
    let digits = n.to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub fn format_u32(n: u32) -> String {
    format_u64(u64::from(n))
}

/// Formats a frame rate in FPS, using one decimal place under 1,000 when fractional and thousands
/// separators above.
pub fn format_fps(fps: f32) -> String {
    if !fps.is_finite() || fps <= 0.0 {
        return "0 FPS".to_owned();
    }
    let val = f64::from(fps);
    if val >= 1000.0 {
        let whole = if val >= u64::MAX as f64 { u64::MAX } else { val.round() as u64 };
        return format!("{} FPS", format_u64(whole));
    }
    let tenths = (val * 10.0).round() as u64;
    if tenths == 0 {
        "0 FPS".to_owned()
    } else if tenths >= 10_000 {
        format!("{} FPS", format_u64(tenths / 10))
    } else if tenths.is_multiple_of(10) {
        format!("{} FPS", tenths / 10)
    } else {
        format!("{}.{} FPS", tenths / 10, tenths % 10)
    }
}

/// Turns a Unix timestamp into `YYYY-MM-DD` (UTC) relative to `now_unix`, or `None` when before
/// 2026-01-01 or later than `now_unix` plus one day.
pub(crate) fn date_text_at(unix: u64, now_unix: u64) -> Option<String> {
    let latest = now_unix.saturating_add(FUTURE_DATE_GRACE_SECS);
    if unix < EARLIEST_SHOWN_UNIX || unix > latest {
        return None;
    }
    utc(unix).get(..10).map(str::to_owned)
}

/// Turns a Unix timestamp into `YYYY-MM-DD` (UTC), or `None` when before 2026-01-01 or later than
/// now plus one day.
pub fn date_text(unix: u64) -> Option<String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    date_text_at(unix, now)
}

/// Turns a guest driver string such as `"ruxnwddm 0.4.4.0"` or `"0.1.25"` into the bare version:
/// takes the last whitespace-separated word, cuts off a fourth `.0` part when the first three parts
/// are numbers, and leaves anything else unchanged.
pub fn bare_driver_version(raw: &str) -> Option<String> {
    let word = raw.split_whitespace().last()?;
    let mut parts = word.split('.');
    let (Some(a), Some(b), Some(c), Some("0"), None) =
        (parts.next(), parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Some(word.to_owned());
    };
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if all_digits(a) && all_digits(b) && all_digits(c) {
        Some(format!("{a}.{b}.{c}"))
    } else {
        Some(word.to_owned())
    }
}

fn sentence_case(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn memory_text(bytes: u64) -> String {
    if bytes as f64 >= BYTES_PER_GIB {
        let gib = (bytes as f64 / BYTES_PER_GIB).round() as u64;
        format!("{} GB", format_u64(gib))
    } else {
        let mib = (bytes as f64 / BYTES_PER_MIB).round() as u64;
        format!("{} MB", format_u64(mib))
    }
}

/// Builds the top heading from the measured guest facts.
pub fn heading(system: Option<&System>) -> Heading {
    let Some(sys) = system else {
        return Heading {
            title: "Performance".to_owned(), subtitle: "Looking at this machine…".to_owned()
        };
    };
    let title = sys
        .chip
        .clone()
        .or_else(|| sys.chip_missing.as_deref().map(sentence_case))
        .unwrap_or_else(|| "Chip name unavailable".to_owned());
    let mut parts = Vec::new();
    if !sys.guest.is_empty() {
        parts.push(sys.guest.clone());
    }
    if let Some(count) = sys.processors {
        parts.push(if count == 1 {
            "1 processor".to_owned()
        } else {
            format!("{} processors", format_u32(count))
        });
    }
    if let Some(bytes) = sys.memory_bytes {
        parts.push(memory_text(bytes));
    }
    match sys.driver.as_deref().and_then(bare_driver_version) {
        Some(ver) => parts.push(format!("Kosmodrom driver {ver}")),
        None => parts.push("Kosmodrom driver not active".to_owned()),
    }
    Heading { title, subtitle: parts.join(" · ") }
}

/// Formats an API's probed version as shown on the right of its row.
pub fn version_text(api: Api, version: &str) -> String {
    match api {
        Api::Direct3D12 | Api::Direct3D11 | Api::Direct3D9 => {
            format!("{}, feature level {version}", api.label())
        }
        Api::Vulkan | Api::OpenGl => format!("{} {version}", api.label()),
    }
}

/// Builds the Graphics APIs card rows in the order of `APIS`. The rate shown on a row belongs
/// only to `chip`; while the chip is unknown, no saved rate is shown.
pub fn api_rows(
    probing: bool,
    supports: Option<&[ApiSupport]>,
    results: &[BenchResult],
    chip: Option<&str>,
) -> Vec<ApiRow> {
    APIS.into_iter()
        .map(|api| {
            let title = api.label();
            let fps = reference::newest(results, api, Preset::STANDARD, chip).map(|r| format_fps(r.fps));
            let support = (!probing)
                .then(|| supports.and_then(|list| list.iter().find(|entry| entry.api == api)))
                .flatten();
            let (detail, note, version, pill) = match support.map(|entry| &entry.support) {
                None => ("Asking the driver…".to_owned(), None, None, None),
                Some(Support::Works { version, device }) => (
                    device.clone(),
                    None,
                    Some(version_text(api, version)),
                    Some(("Works".to_owned(), PillTone::Green)),
                ),
                Some(Support::Software { version, device }) => (
                    device.clone(),
                    Some("Draws on the processors, not on the Mac's GPU.".to_owned()),
                    Some(version_text(api, version)),
                    Some(("Software".to_owned(), PillTone::Amber)),
                ),
                Some(Support::Translated { by, into }) => (
                    format!("Games bring it along; it draws through {}.", into.label()),
                    None,
                    None,
                    Some((format!("Through {by}"), PillTone::Grey)),
                ),
                Some(Support::Missing(reason)) => {
                    (reason.clone(), None, None, Some(("Not here".to_owned(), PillTone::Grey)))
                }
                Some(Support::Failed(reason)) => {
                    (reason.clone(), None, None, Some(("Fails".to_owned(), PillTone::Red)))
                }
            };
            let mut spoken = vec![title.to_owned()];
            if let Some((word, _)) = &pill {
                spoken.push(word.clone());
            }
            if let Some(ver) = &version {
                spoken.push(ver.clone());
            }
            if let Some(rate) = &fps {
                spoken.push(rate.clone());
            }
            spoken.push(detail.clone());
            if let Some(extra) = &note {
                spoken.push(extra.clone());
            }
            ApiRow { title, detail, note, version, fps, pill, accessible_text: spoken.join(". ") }
        })
        .collect()
}

/// Where Kosmodrom looks for an installed GravityMark copy on `guest`.
pub fn install_hint(guest: Guest) -> &'static str {
    match guest {
        Guest::Linux => {
            "Run the installer in your home or Downloads folder. Kosmodrom looks for a GravityMark \
             folder in your home folder, ~/Applications, ~/Downloads and /opt."
        }
        Guest::Windows => {
            "Kosmodrom looks in Program Files, Program Files (x86), and %LOCALAPPDATA%\\Programs\\GravityMark."
        }
    }
}

/// One-line description of the GravityMark benchmark preset.
pub fn preset_text(preset: Preset, multiple_apis: bool) -> String {
    let suffix = if multiple_apis { " each" } else { "" };
    format!(
        "{} × {}, {} asteroids, about 3 minutes{suffix}",
        preset.width,
        preset.height,
        format_u32(preset.asteroids)
    )
}

/// Subset of `candidates` (in order) whose graphics driver works on the Mac's GPU.
pub fn runnable_apis(candidates: &[Api], supports: &[ApiSupport]) -> Vec<Api> {
    candidates
        .iter()
        .copied()
        .filter(|&api| {
            supports.iter().any(|entry| entry.api == api && matches!(entry.support, Support::Works { .. }))
        })
        .collect()
}

fn join_names(apis: &[Api]) -> String {
    match apis {
        [] => "None".to_owned(),
        [only] => only.label().to_owned(),
        [first, second] => format!("{} and {}", first.label(), second.label()),
        many => {
            let head: Vec<&str> = many[..many.len() - 1].iter().map(|a| a.label()).collect();
            format!("{} and {}", head.join(", "), many[many.len() - 1].label())
        }
    }
}

/// Plain-English explanation when none of GravityMark's candidate APIs works on the Mac's GPU.
pub fn no_runnable_api_reason(candidates: &[Api], supports: &[ApiSupport]) -> String {
    let names = join_names(candidates);
    let statuses: Vec<Option<&Support>> = candidates
        .iter()
        .map(|&api| supports.iter().find(|entry| entry.api == api).map(|entry| &entry.support))
        .collect();
    if !statuses.is_empty() && statuses.iter().all(|s| matches!(s, Some(Support::Software { .. }))) {
        let verb = if candidates.len() == 1 { "draws" } else { "draw" };
        format!("{names} {verb} on the processors here, not on the Mac's GPU.")
    } else if !statuses.is_empty() && statuses.iter().all(|s| matches!(s, Some(Support::Missing(_)))) {
        format!("None of the graphics APIs GravityMark uses ({names}) is available here.")
    } else {
        format!("None of the graphics APIs GravityMark uses ({names}) works on the Mac's GPU here.")
    }
}

/// Elapsed benchmark duration as `M:SS`.
pub fn elapsed_text(secs: u64) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Fill share in `[0.0, 0.96]` for the running progress bar over 170 seconds; never reaches `1.0`.
pub fn progress_share(elapsed_secs: f32) -> f32 {
    if !elapsed_secs.is_finite() || elapsed_secs <= 0.0 {
        return 0.0;
    }
    (elapsed_secs / EXPECTED_RUN_SECS).clamp(0.0, MAX_RUNNING_SHARE)
}

/// Notice shown after a finished run whose measured settings differed from `Preset::STANDARD`.
pub fn non_standard_notice(measured: Preset) -> Option<String> {
    if measured == Preset::STANDARD {
        return None;
    }
    if measured.width != Preset::STANDARD.width || measured.height != Preset::STANDARD.height {
        Some(format!("Measured at {} × {}, so it isn't compared.", measured.width, measured.height))
    } else {
        Some("Measured with different settings than the preset, so it isn't compared.".to_owned())
    }
}

#[cfg(test)]
#[path = "format_tests.rs"]
mod tests;
