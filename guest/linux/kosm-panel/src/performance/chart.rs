//! Pure comparison chart and driver-history model for the Performance page, with no GPUI
//! dependency so every rule is tested on every system: separates this Mac's result from earlier
//! results on other chips, puts typical rate first under each bar, flags uneven frame pacing when
//! no own note is present, builds the per-API driver history card, caps references at 8, sorts
//! fastest first, and estimates steady height across offered APIs.

use super::format::{
    bare_driver_version, date_text, format_fps, format_u32, format_u64, non_standard_notice,
};
use super::model::{BenchResult, Preset};
use super::reference::{self, Reference};
use crate::monitor::model::Api;
use std::collections::BTreeMap;

/// Most reference bars shown beside this account's results.
const MAX_REFERENCES: usize = 8;
/// Most driver versions shown in the Driver history card.
const MAX_DRIVER_HISTORY: usize = 5;
/// Median and mean differing by more than this share of the mean triggers the uneven-rate note.
const UNEVEN_SHARE: f64 = 0.25;
/// Driver-to-driver changes within this percent count as "about the same".
const SAME_DRIVER_PERCENT: f64 = 5.0;
const UNEVEN_NOTE: &str = "Uneven: its pictures came at very different rates.";
const REFERENCE_CAPTION: &str = "Reference results were measured by the Kosmodrom project, one run each. \
    Other settings, other windows and heat change a result.";

/// Conservative metrics at the 600 px minimum window width so the Comparison section's reserved
/// height never underestimates a taller API and switching APIs does not shift controls above.
const CARD_BORDER_PX: f32 = 2.0;
const BARS_PAD_Y_PX: f32 = 24.0;
const BAR_LIST_GAP_PX: f32 = 12.0;
const BAR_ROW_GAP_PX: f32 = 4.0;
const BAR_TRACK_ROW_PX: f32 = 20.0;
const LABEL_LINE_PX: f32 = 20.0;
const LABEL_CHARS_PER_LINE: usize = 46;
const DETAIL_LINE_PX: f32 = 18.0;
const DETAIL_CHARS_PER_LINE: usize = 52;
const MESSAGE_PAD_Y_PX: f32 = 23.0;
const BODY_LINE_PX: f32 = 19.0;
const BODY_CHARS_PER_LINE: usize = 50;
const CAPTION_GAP_PX: f32 = 6.0;
const HISTORY_SECTION_GAP_PX: f32 = 14.0;
const HISTORY_HEAD_PX: f32 = 24.0;
const HISTORY_ROW_PAD_Y_PX: f32 = 19.0;
const HISTORY_ROW_LINE_PX: f32 = 19.0;

/// Which kind of measurement a bar represents, controlling its label, colour and emphasis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarKind {
    ThisMac,
    Earlier,
    Reference,
}

impl BarKind {
    fn rank(self) -> u8 {
        match self {
            BarKind::ThisMac => 0,
            BarKind::Earlier => 1,
            BarKind::Reference => 2,
        }
    }
}

/// Colour tone for a driver-history row's change against the older driver below it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeltaTone {
    Green,
    Amber,
    Grey,
}

/// Change of one driver version's rate against the row below it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverDelta {
    pub text: String,
    pub tone: DeltaTone,
}

/// One row of the Driver history card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverHistoryRow {
    pub text: String,
    pub delta: Option<DriverDelta>,
    pub accessible_text: String,
}

/// One horizontal bar in the Comparison card.
#[derive(Clone, Debug, PartialEq)]
pub struct Bar {
    pub kind: BarKind,
    pub label: String,
    pub fps_text: String,
    pub share: f32,
    pub details: String,
    pub note: Option<String>,
    pub accessible_text: String,
}

/// Everything the Comparison section renders for the chosen API.
#[derive(Clone, Debug, PartialEq)]
pub struct Comparison {
    pub bars: Vec<Bar>,
    pub message: Option<String>,
    pub caption: Option<String>,
    pub driver_history: Vec<DriverHistoryRow>,
}

/// Bar width fraction in `[0.0, 1.0]` relative to `max_fps`, safe for zero and huge rates.
pub fn bar_share(fps: f32, max_fps: f32) -> f32 {
    if !fps.is_finite() || fps <= 0.0 || !max_fps.is_finite() || max_fps <= 0.0 {
        return 0.0;
    }
    (f64::from(fps) / f64::from(max_fps)).clamp(0.0, 1.0) as f32
}

fn safe_fps(fps: f32) -> f32 {
    if fps.is_finite() && fps > 0.0 { fps } else { 0.0 }
}

fn is_uneven(mean: f32, median: f32) -> bool {
    if !mean.is_finite() || mean <= 0.0 || !median.is_finite() || median <= 0.0 {
        return false;
    }
    let (mean, median) = (f64::from(mean), f64::from(median));
    (median - mean).abs() > mean * UNEVEN_SHARE
}

/// The note shown under a result's bar: the entry's own note if it has one, otherwise the uneven
/// pacing notice when typical and mean rates are more than a quarter apart.
pub fn bar_note(entry: &BenchResult) -> Option<String> {
    if let Some(own) = entry.note.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(own.to_owned());
    }
    entry.median_fps.filter(|&median| is_uneven(entry.fps, median)).map(|_| UNEVEN_NOTE.to_owned())
}

fn bar_label(kind: BarKind, entry: &BenchResult) -> String {
    let mut parts = Vec::new();
    match kind {
        BarKind::ThisMac => parts.push("This Mac".to_owned()),
        BarKind::Earlier => parts.push("Your earlier result".to_owned()),
        BarKind::Reference => {}
    }
    if let Some(chip) = entry.chip.as_deref().filter(|c| !c.is_empty()) {
        parts.push(chip.to_owned());
    }
    parts.push(entry.guest.label().to_owned());
    if let Some(driver) = entry.driver.as_deref().and_then(bare_driver_version) {
        parts.push(format!("driver {driver}"));
    }
    parts.join(" · ")
}

fn guest_shape(vcpus: u32, memory_gib: u32) -> String {
    let cpus =
        if vcpus == 1 { "1 processor".to_owned() } else { format!("{} processors", format_u32(vcpus)) };
    format!("{cpus}, {} GB", format_u32(memory_gib))
}

fn bar_details(entry: &BenchResult, shape: Option<(u32, u32)>) -> String {
    let mut parts = Vec::new();
    if let Some(median) = entry.median_fps.filter(|v| v.is_finite() && *v > 0.0) {
        parts.push(format!("Typically {}", format_fps(median)));
    }
    if let Some(low) = entry.low_fps.filter(|v| v.is_finite() && *v > 0.0) {
        parts.push(format!("1% low {}", format_fps(low)));
    }
    if let Some(score) = entry.score {
        parts.push(format!("Score {}", format_u32(score)));
    }
    if let Some(date) = date_text(entry.unix) {
        parts.push(date);
    }
    if let Some((vcpus, memory_gib)) = shape {
        parts.push(guest_shape(vcpus, memory_gib));
    }
    parts.join(" · ")
}

fn driver_delta(curr: f32, prev: f32) -> Option<DriverDelta> {
    if !curr.is_finite() || curr <= 0.0 || !prev.is_finite() || prev <= 0.0 {
        return None;
    }
    let pct = (f64::from(curr) - f64::from(prev)) / f64::from(prev) * 100.0;
    if !pct.is_finite() {
        return None;
    }
    let rounded = pct.round();
    if rounded.abs() <= SAME_DRIVER_PERCENT {
        return Some(DriverDelta { text: "about the same".to_owned(), tone: DeltaTone::Grey });
    }
    let abs = rounded.abs();
    let mag = if abs >= u64::MAX as f64 { u64::MAX } else { abs as u64 };
    if rounded > 0.0 {
        Some(DriverDelta { text: format!("+{}%", format_u64(mag)), tone: DeltaTone::Green })
    } else {
        // U+2212 MINUS SIGN matches the rest of the page's typography.
        Some(DriverDelta { text: format!("\u{2212}{}%", format_u64(mag)), tone: DeltaTone::Amber })
    }
}

/// Per-driver history for `own`'s chip and comparable runs when at least two driver versions exist:
/// newest driver first (by order in `results`, not the clock), capped at 5 rows.
fn build_driver_history(
    own: Option<&BenchResult>,
    current_chip: Option<&str>,
    results: &[BenchResult],
) -> Vec<DriverHistoryRow> {
    let Some(own) = own else { return Vec::new() };
    let Some(chip) = current_chip.filter(|c| !c.is_empty()) else { return Vec::new() };
    let mut by_driver: BTreeMap<String, (usize, &BenchResult)> = BTreeMap::new();
    for (index, entry) in results.iter().enumerate() {
        if entry.chip.as_deref() != Some(chip) || !own.comparable(entry) {
            continue;
        }
        let Some(driver) = entry.driver.as_deref().and_then(bare_driver_version) else {
            continue;
        };
        // Later entries in file order replace earlier ones for the same driver and sort newer.
        by_driver.insert(driver, (index, entry));
    }
    if by_driver.len() < 2 {
        return Vec::new();
    }
    let mut ordered: Vec<(String, usize, &BenchResult)> =
        by_driver.into_iter().map(|(driver, (index, entry))| (driver, index, entry)).collect();
    ordered.sort_by_key(|entry| std::cmp::Reverse(entry.1));
    ordered.truncate(MAX_DRIVER_HISTORY);

    ordered
        .iter()
        .enumerate()
        .map(|(index, (driver, _, entry))| {
            let mut parts = vec![format!("Driver {driver}"), format_fps(entry.fps)];
            if let Some(date) = date_text(entry.unix) {
                parts.push(date);
            }
            let text = parts.join(" · ");
            let delta = ordered.get(index + 1).and_then(|(_, _, below)| driver_delta(entry.fps, below.fps));
            let accessible_text = match &delta {
                Some(change) => format!("{text}. {}", change.text),
                None => text.clone(),
            };
            DriverHistoryRow { text, delta, accessible_text }
        })
        .collect()
}

/// The newest comparable result (by file order) for each chip other than `current_chip`, plus one
/// group for results saved without a chip. While `current_chip` is `None`, all saved chips count
/// as earlier.
fn earlier_results<'a>(
    api: Api,
    current_chip: Option<&str>,
    own: Option<&BenchResult>,
    results: &'a [BenchResult],
) -> Vec<&'a BenchResult> {
    let mut by_chip: BTreeMap<Option<&'a str>, &'a BenchResult> = BTreeMap::new();
    for entry in results {
        let comparable = match own {
            Some(own_result) => own_result.comparable(entry),
            None => entry.api == api && entry.preset == Preset::STANDARD,
        };
        if !comparable {
            continue;
        }
        let entry_chip = entry.chip.as_deref().filter(|c| !c.is_empty());
        if current_chip.is_some() && entry_chip == current_chip {
            continue;
        }
        by_chip.insert(entry_chip, entry);
    }
    by_chip.into_values().collect()
}

struct Entry<'a> {
    kind: BarKind,
    label: String,
    result: &'a BenchResult,
    shape: Option<(u32, u32)>,
}

/// Builds the comparison bars, hint message, caption and driver history for `api`.
pub fn comparison(
    api: Api,
    chip: Option<&str>,
    results: &[BenchResult],
    references: &[Reference],
) -> Comparison {
    let current_chip = chip.filter(|c| !c.is_empty());
    let own = reference::newest(results, api, Preset::STANDARD, current_chip);
    let earlier = earlier_results(api, current_chip, own, results);
    let driver_history = build_driver_history(own, current_chip, results);
    let mut entries: Vec<Entry<'_>> = Vec::new();
    let (has_refs, message) = match own {
        Some(own_result) => {
            let mut matched = reference::compare(own_result, references);
            matched.truncate(MAX_REFERENCES);
            let msg = if matched.is_empty() {
                let other_ver =
                    references.iter().any(|r| r.result.api == api && r.result.preset == Preset::STANDARD);
                if other_ver {
                    Some(format!(
                        "No reference results for GravityMark {} on {} yet.",
                        own_result.program_version,
                        api.label()
                    ))
                } else {
                    Some(format!("No reference results for {} yet.", api.label()))
                }
            } else {
                None
            };
            entries.push(Entry {
                kind: BarKind::ThisMac,
                label: bar_label(BarKind::ThisMac, own_result),
                result: own_result,
                shape: None,
            });
            for entry in earlier {
                entries.push(Entry {
                    kind: BarKind::Earlier,
                    label: bar_label(BarKind::Earlier, entry),
                    result: entry,
                    shape: None,
                });
            }
            for entry in &matched {
                entries.push(Entry {
                    kind: BarKind::Reference,
                    label: bar_label(BarKind::Reference, &entry.result),
                    result: &entry.result,
                    shape: Some((entry.vcpus, entry.memory_gib)),
                });
            }
            (!matched.is_empty(), msg)
        }
        None => {
            let mut matched: Vec<&Reference> = references
                .iter()
                .filter(|r| r.result.api == api && r.result.preset == Preset::STANDARD)
                .collect();
            matched.sort_by(|a, b| safe_fps(b.result.fps).total_cmp(&safe_fps(a.result.fps)));
            matched.truncate(MAX_REFERENCES);
            let non_standard = current_chip.and_then(|c| {
                results
                    .iter()
                    .rev()
                    .find(|r| r.api == api && r.preset != Preset::STANDARD && r.chip.as_deref() == Some(c))
            });
            let msg = match non_standard {
                Some(non_std) => {
                    let base = non_standard_notice(non_std.preset).unwrap_or_default();
                    if matched.is_empty() {
                        Some(format!("{base} No reference results for {} yet.", api.label()))
                    } else {
                        Some(base)
                    }
                }
                None if matched.is_empty() => Some(format!(
                    "No reference results for {} yet. Run GravityMark to see this Mac here.",
                    api.label()
                )),
                None => Some("Run GravityMark to see this Mac here.".to_owned()),
            };
            for entry in earlier {
                entries.push(Entry {
                    kind: BarKind::Earlier,
                    label: bar_label(BarKind::Earlier, entry),
                    result: entry,
                    shape: None,
                });
            }
            for entry in &matched {
                entries.push(Entry {
                    kind: BarKind::Reference,
                    label: bar_label(BarKind::Reference, &entry.result),
                    result: &entry.result,
                    shape: Some((entry.vcpus, entry.memory_gib)),
                });
            }
            (!matched.is_empty(), msg)
        }
    };

    entries.sort_by(|a, b| {
        safe_fps(b.result.fps)
            .total_cmp(&safe_fps(a.result.fps))
            .then_with(|| a.kind.rank().cmp(&b.kind.rank()))
            .then_with(|| a.label.cmp(&b.label))
    });

    let max_fps = entries.iter().map(|entry| safe_fps(entry.result.fps)).fold(0.0f32, f32::max);
    let bars = entries
        .into_iter()
        .map(|entry| {
            let fps_text = format_fps(entry.result.fps);
            let details = bar_details(entry.result, entry.shape);
            let note = bar_note(entry.result);
            let mut spoken = vec![format!("{}: {fps_text}", entry.label)];
            if !details.is_empty() {
                spoken.push(details.clone());
            }
            if let Some(extra) = &note {
                spoken.push(extra.clone());
            }
            Bar {
                kind: entry.kind,
                label: entry.label,
                fps_text,
                share: bar_share(entry.result.fps, max_fps),
                details,
                note,
                accessible_text: spoken.join(". "),
            }
        })
        .collect();

    let caption = has_refs.then(|| REFERENCE_CAPTION.to_owned());
    Comparison { bars, message, caption, driver_history }
}

fn wrapped_lines(text: &str, chars_per_line: usize) -> f32 {
    text.chars().count().max(1).div_ceil(chars_per_line) as f32
}

/// Conservative rendered height in pixels for a Comparison section's card, caption and driver history.
pub fn comparison_body_height(cmp: &Comparison) -> f32 {
    let mut height = CARD_BORDER_PX;
    if !cmp.bars.is_empty() {
        height += BARS_PAD_Y_PX + BAR_LIST_GAP_PX * cmp.bars.len().saturating_sub(1) as f32;
        for bar in &cmp.bars {
            height += wrapped_lines(&bar.label, LABEL_CHARS_PER_LINE) * LABEL_LINE_PX
                + BAR_ROW_GAP_PX
                + BAR_TRACK_ROW_PX;
            if !bar.details.is_empty() {
                height +=
                    BAR_ROW_GAP_PX + wrapped_lines(&bar.details, DETAIL_CHARS_PER_LINE) * DETAIL_LINE_PX;
            }
            if let Some(note) = &bar.note {
                height += BAR_ROW_GAP_PX + wrapped_lines(note, DETAIL_CHARS_PER_LINE) * DETAIL_LINE_PX;
            }
        }
    }
    if let Some(msg) = &cmp.message {
        height += MESSAGE_PAD_Y_PX + wrapped_lines(msg, BODY_CHARS_PER_LINE) * BODY_LINE_PX;
    }
    if let Some(cap) = &cmp.caption {
        height += CAPTION_GAP_PX + wrapped_lines(cap, BODY_CHARS_PER_LINE) * BODY_LINE_PX;
    }
    if !cmp.driver_history.is_empty() {
        height += HISTORY_SECTION_GAP_PX
            + HISTORY_HEAD_PX
            + CARD_BORDER_PX
            + cmp.driver_history.len() as f32 * (HISTORY_ROW_PAD_Y_PX + HISTORY_ROW_LINE_PX);
    }
    height
}

/// Tallest Comparison body height among `apis` so switching APIs keeps controls above stationary.
pub fn comparison_min_height(
    apis: &[Api],
    chip: Option<&str>,
    results: &[BenchResult],
    references: &[Reference],
) -> Option<f32> {
    if apis.len() <= 1 {
        return None;
    }
    apis.iter()
        .map(|&api| comparison_body_height(&comparison(api, chip, results, references)))
        .reduce(f32::max)
}

#[cfg(test)]
#[path = "chart_tests.rs"]
mod tests;
