//! Built-in reference GravityMark results measured on real hardware, plus helpers to compare an
//! account's results against them and to pick its newest run for an API.

use super::model::{BenchResult, Preset};
use super::results::{FORMAT, FORMAT_VERSION, parse_entry};
use crate::monitor::model::Api;
use serde_json::{Map, Value};
use std::sync::OnceLock;

const REFERENCE_JSON: &str = include_str!("../../assets/benchmarks.json");

/// One built-in reference measurement together with the machine shape it ran on.
#[derive(Clone, Debug, PartialEq)]
pub struct Reference {
    pub result: BenchResult,
    pub vcpus: u32,
    pub memory_gib: u32,
}

/// All built-in reference results bundled with this program.
pub fn all() -> &'static [Reference] {
    static ALL: OnceLock<Vec<Reference>> = OnceLock::new();
    ALL.get_or_init(|| parse_strict(REFERENCE_JSON).unwrap_or_default())
}

/// The reference entries comparable to `own`, fastest FPS first.
pub fn compare<'a>(own: &BenchResult, all: &'a [Reference]) -> Vec<&'a Reference> {
    let mut matches: Vec<&'a Reference> = all.iter().filter(|entry| own.comparable(&entry.result)).collect();
    matches.sort_by(|a, b| b.result.fps.total_cmp(&a.result.fps));
    matches
}

/// This account's newest saved result for `api`, `preset` and `chip`, decided by the slice's
/// order rather than the clock. Returns `None` while the chip is unknown so another Mac's result
/// is never shown as this Mac's.
pub fn newest<'a>(
    results: &'a [BenchResult],
    api: Api,
    preset: Preset,
    chip: Option<&str>,
) -> Option<&'a BenchResult> {
    let chip = chip.filter(|c| !c.is_empty())?;
    results
        .iter()
        .rev()
        .find(|entry| entry.api == api && entry.preset == preset && entry.chip.as_deref() == Some(chip))
}

fn positive_u32(obj: &Map<String, Value>, key: &str) -> Result<u32, String> {
    let raw = obj.get(key).and_then(Value::as_u64).ok_or_else(|| format!("missing or invalid {key}"))?;
    let val = u32::try_from(raw).map_err(|_| format!("field {key} out of range"))?;
    (val > 0).then_some(val).ok_or_else(|| format!("field {key} must be positive"))
}

fn parse_strict(text: &str) -> Result<Vec<Reference>, String> {
    let root: Value =
        serde_json::from_str(text).map_err(|why| format!("reference benchmarks JSON is invalid: {why}"))?;
    let obj = root.as_object().ok_or_else(|| "reference benchmarks root is not an object".to_owned())?;
    if obj.get("format").and_then(Value::as_str) != Some(FORMAT)
        || obj.get("version").and_then(Value::as_u64) != Some(FORMAT_VERSION)
    {
        return Err("reference benchmarks file has an unexpected format or version".to_owned());
    }
    let items =
        obj.get("results").and_then(Value::as_array).ok_or_else(|| "missing results array".to_owned())?;
    let mut out = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let result = parse_entry(item).map_err(|why| format!("entry {index}: {why}"))?;
        let item_obj = item.as_object().ok_or_else(|| format!("entry {index}: not an object"))?;
        let vcpus = positive_u32(item_obj, "vcpus").map_err(|why| format!("entry {index}: {why}"))?;
        let memory_gib =
            positive_u32(item_obj, "memory_gib").map_err(|why| format!("entry {index}: {why}"))?;
        let _ = positive_u32(item_obj, "gpu_cores").map_err(|why| format!("entry {index}: {why}"))?;
        out.push(Reference { result, vcpus, memory_gib });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::bundle::utc;
    use crate::performance::format::bare_driver_version;
    use crate::performance::model::Guest;

    #[test]
    fn bundled_reference_entries_all_parse_and_meet_requirements() {
        let raw: Value = serde_json::from_str(REFERENCE_JSON).unwrap();
        let raw_count = raw["results"].as_array().unwrap().len();
        let parsed = parse_strict(REFERENCE_JSON).unwrap();
        assert!(!parsed.is_empty(), "reference benchmarks file must not be empty");
        assert_eq!(parsed.len(), raw_count, "no reference entry may be left out");
        assert_eq!(all(), parsed.as_slice());

        for entry in &parsed {
            let driver = entry
                .result
                .driver
                .as_deref()
                .filter(|d| !d.is_empty())
                .expect("reference entry is missing a driver version");
            assert_eq!(
                bare_driver_version(driver).as_deref(),
                Some(driver),
                "reference driver must be a bare version: {driver:?}"
            );
            assert_eq!(
                entry.result.preset,
                Preset::STANDARD,
                "reference entry does not use Preset::STANDARD: {entry:?}"
            );
            assert!(entry.result.chip.as_deref().is_some_and(|chip| chip.starts_with("Apple ")));
            assert!(!entry.result.program_version.is_empty());
            assert!(entry.result.fps.is_finite() && entry.result.fps > 0.0);
            assert!(entry.result.median_fps.is_none_or(|m| m.is_finite() && m > 0.0));
            assert!(entry.vcpus > 0 && entry.memory_gib > 0);
            assert!(utc(entry.result.unix).as_str() > "2026-12-22", "{}", utc(entry.result.unix));
        }

        let find_ref = |chip: &str, api: Api| {
            parsed
                .iter()
                .find(|entry| entry.result.chip.as_deref() == Some(chip) && entry.result.api == api)
                .expect("expected reference entry")
        };
        assert_eq!(find_ref("Apple M6", Api::Vulkan).result.median_fps, Some(12.44));
        assert_eq!(find_ref("Apple M6", Api::Direct3D11).result.median_fps, Some(59.86));
        let m6_d3d12 = find_ref("Apple M6", Api::Direct3D12);
        assert_eq!(m6_d3d12.result.median_fps, Some(88.61));
        assert_eq!(m6_d3d12.result.note.as_deref(), Some("Held back by regular stalls of about 75 ms."));
        for entry in &parsed {
            let result = &entry.result;
            assert!(result.median_fps.is_some() && result.low_fps.is_some(), "a rate is missing: {entry:?}");
        }
    }

    #[test]
    fn compare_filters_comparable_and_sorts_fastest_first() {
        // Made-up results for ordering and comparability checks.
        let make_ref = |api, fps, guest| Reference {
            result: BenchResult {
                chip: Some("Apple M6".into()),
                guest,
                api,
                preset: Preset::STANDARD,
                program_version: "1.89".into(),
                driver: Some("0.1.0".into()),
                score: None,
                fps,
                median_fps: None,
                low_fps: None,
                unix: 1,
                note: None,
            },
            vcpus: 8,
            memory_gib: 18,
        };
        let refs = [
            make_ref(Api::Vulkan, 15.0, Guest::Linux),
            make_ref(Api::Direct3D12, 60.0, Guest::Windows),
            make_ref(Api::Vulkan, 25.0, Guest::Windows),
        ];
        let own = make_ref(Api::Vulkan, 20.0, Guest::Linux).result;
        let compared = compare(&own, &refs);
        assert_eq!(compared.len(), 2);
        assert_eq!(compared[0].result.fps, 25.0);
        assert_eq!(compared[1].result.fps, 15.0);
    }

    #[test]
    fn newest_picks_last_by_order_for_api_preset_and_chip() {
        // Made-up account results across chips, out-of-order timestamps, APIs and presets.
        let make = |chip: Option<&str>, api, preset, unix, fps| BenchResult {
            chip: chip.map(str::to_owned),
            guest: Guest::Linux,
            api,
            preset,
            program_version: "1.89".into(),
            driver: None,
            score: None,
            fps,
            median_fps: None,
            low_fps: None,
            unix,
            note: None,
        };
        let shrunk = Preset { height: 1050, ..Preset::STANDARD };
        let list = [
            make(Some("Apple M5"), Api::Vulkan, Preset::STANDARD, 900, 12.0),
            make(Some("Apple M5"), Api::Vulkan, Preset::STANDARD, 800, 18.0),
            // Later in file order despite an earlier clock value: must still win.
            make(Some("Apple M5"), Api::Vulkan, Preset::STANDARD, 100, 15.0),
            make(Some("Apple M6"), Api::Vulkan, Preset::STANDARD, 350, 42.0),
            make(None, Api::Vulkan, Preset::STANDARD, 360, 22.0),
            make(Some("Apple M5"), Api::Vulkan, shrunk, 400, 99.0),
            make(Some("Apple M5"), Api::OpenGl, Preset::STANDARD, 500, 88.0),
        ];
        let picked = newest(&list, Api::Vulkan, Preset::STANDARD, Some("Apple M5")).unwrap();
        assert_eq!(picked.unix, 100);
        assert_eq!(picked.fps, 15.0);
        let other = newest(&list, Api::Vulkan, Preset::STANDARD, Some("Apple M6")).unwrap();
        assert_eq!(other.fps, 42.0);
        assert!(newest(&list, Api::Vulkan, Preset::STANDARD, None).is_none());
        assert!(newest(&list, Api::Vulkan, Preset::STANDARD, Some("Apple M4")).is_none());
        assert!(newest(&list, Api::Direct3D12, Preset::STANDARD, Some("Apple M5")).is_none());
    }
}
