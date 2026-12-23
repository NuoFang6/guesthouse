//! Plain-text summary for "Copy results": one heading line, the graphics APIs with their versions
//! or reasons, and this chip's newest benchmark result for each API. Never includes user names,
//! host names or file paths, and sends nothing anywhere.

use super::chart;
use super::format::{self, bare_driver_version, date_text, format_u32, format_u64};
use super::model::{APIS, ApiSupport, BenchResult, Preset, Support, System};
use super::reference;
use crate::monitor::model::Api;

fn clean_inline(text: &str) -> String {
    text.chars()
        .filter_map(|ch| if ch == '\t' { Some(' ') } else { (!ch.is_control()).then_some(ch) })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Formats a frame rate with two decimal places under 1,000 so copied text carries the precision
/// used for reference entries, and thousands separators above.
fn format_fps_precise(fps: f32) -> String {
    if !fps.is_finite() || fps <= 0.0 {
        return "0 FPS".to_owned();
    }
    let val = f64::from(fps);
    if val >= 1000.0 {
        let whole = if val >= u64::MAX as f64 { u64::MAX } else { val.round() as u64 };
        return format!("{} FPS", format_u64(whole));
    }
    let hundredths = (val * 100.0).round() as u64;
    if hundredths == 0 {
        "0 FPS".to_owned()
    } else if hundredths >= 100_000 {
        format!("{} FPS", format_u64(hundredths / 100))
    } else {
        format!("{}.{:02} FPS", hundredths / 100, hundredths % 100)
    }
}

fn api_version_part(api: Api, version: &str) -> String {
    let ver = clean_inline(version);
    match api {
        Api::Direct3D12 | Api::Direct3D11 | Api::Direct3D9 => format!("feature level {ver}"),
        Api::Vulkan | Api::OpenGl => ver,
    }
}

fn api_line(api: Api, support: Option<&Support>) -> String {
    let label = api.label();
    match support {
        None => format!("{label}: Not checked"),
        Some(Support::Works { version, device }) => {
            format!("{label}: Works · {} · {}", api_version_part(api, version), clean_inline(device))
        }
        Some(Support::Software { version, device }) => {
            format!("{label}: Software · {} · {}", api_version_part(api, version), clean_inline(device))
        }
        Some(Support::Translated { by, into }) => {
            format!("{label}: Through {} (draws through {})", clean_inline(by), into.label())
        }
        Some(Support::Missing(reason)) => format!("{label}: Not here · {}", clean_inline(reason)),
        Some(Support::Failed(reason)) => format!("{label}: Fails · {}", clean_inline(reason)),
    }
}

fn result_line(api: Api, entry: &BenchResult) -> String {
    let mut parts = vec![format_fps_precise(entry.fps)];
    if let Some(median) = entry.median_fps.filter(|v| v.is_finite() && *v > 0.0) {
        parts.push(format!("Typically {}", format_fps_precise(median)));
    }
    if let Some(low) = entry.low_fps.filter(|v| v.is_finite() && *v > 0.0) {
        parts.push(format!("1% low {}", format_fps_precise(low)));
    }
    if let Some(score) = entry.score {
        parts.push(format!("Score {}", format_u32(score)));
    }
    let version = clean_inline(&entry.program_version);
    if !version.is_empty() {
        parts.push(format!("GravityMark {version}"));
    }
    if let Some(driver) = entry.driver.as_deref().and_then(bare_driver_version) {
        parts.push(format!("driver {}", clean_inline(&driver)));
    }
    if let Some(date) = date_text(entry.unix) {
        parts.push(date);
    }
    if let Some(note) = chart::bar_note(entry) {
        let clean = clean_inline(&note);
        if !clean.is_empty() {
            parts.push(clean);
        }
    }
    format!("{}: {}", api.label(), parts.join(" · "))
}

/// Builds the plain-text clipboard summary for this machine, its APIs and this chip's newest
/// comparable benchmark results.
pub fn results_text(
    system: Option<&System>,
    supports: Option<&[ApiSupport]>,
    results: &[BenchResult],
) -> String {
    let heading = format::heading(system);
    let title = clean_inline(&heading.title);
    let subtitle = clean_inline(&heading.subtitle);
    let first_line = if subtitle.is_empty() { title } else { format!("{title} · {subtitle}") };

    let mut lines = vec![first_line];

    if let Some(supports) = supports {
        lines.push(String::new());
        lines.push("Graphics APIs".to_owned());
        for api in APIS {
            let support = supports.iter().find(|entry| entry.api == api).map(|entry| &entry.support);
            lines.push(api_line(api, support));
        }
    }

    let current_chip = system.and_then(|s| s.chip.as_deref()).filter(|c| !c.is_empty());
    let mut result_lines = Vec::new();
    for api in APIS {
        if let Some(entry) = reference::newest(results, api, Preset::STANDARD, current_chip) {
            result_lines.push(result_line(api, entry));
        }
    }
    if !result_lines.is_empty() {
        lines.push(String::new());
        lines.push(format!(
            "GravityMark ({} × {}, {} asteroids)",
            Preset::STANDARD.width,
            Preset::STANDARD.height,
            format_u32(Preset::STANDARD.asteroids)
        ));
        lines.extend(result_lines);
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::performance::model::Guest;

    #[test]
    fn results_text_formats_heading_apis_and_this_chips_newest_results_without_identifying_data() {
        // Made-up system, API probe answers and saved results across two chips.
        let sys = System {
            chip: Some("Apple M5".to_owned()),
            chip_missing: None,
            guest: "Windows 11 Pro 26H2".to_owned(),
            processors: Some(4),
            memory_bytes: Some(6 * (1 << 30)),
            driver: Some("ruxnwddm 0.4.4.0".to_owned()),
        };
        let supports = vec![
            ApiSupport {
                api: Api::Direct3D12,
                support: Support::Works { version: "12_1".to_owned(), device: "Apple M5".to_owned() },
            },
            ApiSupport {
                api: Api::Vulkan,
                support: Support::Software { version: "1.4".to_owned(), device: "llvmpipe".to_owned() },
            },
            ApiSupport {
                api: Api::Direct3D11,
                support: Support::Missing("no DXGI adapter was found".to_owned()),
            },
            ApiSupport {
                api: Api::OpenGl,
                support: Support::Failed("the graphics probe timed out".to_owned()),
            },
        ];
        let results = vec![
            // Older M5 D3D12 run that must be superseded by the newer one below.
            BenchResult {
                chip: Some("Apple M5".to_owned()),
                guest: Guest::Windows,
                api: Api::Direct3D12,
                preset: Preset::STANDARD,
                program_version: "1.89".to_owned(),
                driver: Some("0.4.3".to_owned()),
                score: Some(7000),
                fps: 40.0,
                median_fps: Some(40.5),
                low_fps: Some(25.0),
                unix: 1_797_900_000,
                note: None,
            },
            // Newest M5 D3D12 run with own note.
            BenchResult {
                chip: Some("Apple M5".to_owned()),
                guest: Guest::Windows,
                api: Api::Direct3D12,
                preset: Preset::STANDARD,
                program_version: "1.89".to_owned(),
                driver: Some("ruxnwddm 0.4.4.0".to_owned()),
                score: Some(8817),
                fps: 52.76,
                median_fps: Some(88.61),
                low_fps: Some(12.38),
                unix: 1_797_984_000,
                note: Some("Held back by regular stalls of about 75 ms.".to_owned()),
            },
            // Newest M5 Vulkan run with no own note and uneven median -> automatic uneven note.
            BenchResult {
                chip: Some("Apple M5".to_owned()),
                guest: Guest::Windows,
                api: Api::Vulkan,
                preset: Preset::STANDARD,
                program_version: "1.89".to_owned(),
                driver: None,
                score: None,
                fps: 30.0,
                median_fps: Some(50.0),
                low_fps: None,
                unix: 1_797_984_100,
                note: None,
            },
            // Another chip's result must never appear as this chip's.
            BenchResult {
                chip: Some("Apple M6".to_owned()),
                guest: Guest::Windows,
                api: Api::Direct3D11,
                preset: Preset::STANDARD,
                program_version: "1.89".to_owned(),
                driver: Some("0.4.4".to_owned()),
                score: Some(9906),
                fps: 59.3,
                median_fps: Some(59.86),
                low_fps: Some(29.79),
                unix: 1_797_984_200,
                note: None,
            },
        ];

        let text = results_text(Some(&sys), Some(&supports), &results);
        let first = text.lines().next().unwrap();
        assert_eq!(first, "Apple M5 · Windows 11 Pro 26H2 · 4 processors · 6 GB · Kosmodrom driver 0.4.4");
        assert!(text.contains("Direct3D 12: Works · feature level 12_1 · Apple M5"), "{text}");
        assert!(text.contains("Vulkan: Software · 1.4 · llvmpipe"), "{text}");
        assert!(text.contains("Direct3D 11: Not here · no DXGI adapter was found"), "{text}");
        assert!(text.contains("OpenGL: Fails · the graphics probe timed out"), "{text}");
        assert!(
            text.contains(
                "Direct3D 12: 52.76 FPS · Typically 88.61 FPS · 1% low 12.38 FPS · Score 8,817 · \
                 GravityMark 1.89 · driver 0.4.4 · 2026-12-23 · Held back by regular stalls of about 75 ms."
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "Vulkan: 30.00 FPS · Typically 50.00 FPS · GravityMark 1.89 · 2026-12-23 · \
                 Uneven: its pictures came at very different rates."
            ),
            "{text}"
        );
        // Older M5 run and M6 run are left out.
        assert!(!text.contains("0.4.3"), "{text}");
        assert!(!text.contains("Apple M6"), "{text}");
        assert!(!text.contains("59.30 FPS"), "{text}");

        // Nothing that names a person, a machine or a path appears in the copied text.
        assert!(!text.contains('/') && !text.contains('\\'), "path separator leaked: {text}");
        for var in ["USER", "USERNAME", "LOGNAME", "HOME", "USERPROFILE", "HOSTNAME", "COMPUTERNAME"] {
            if let Ok(value) = std::env::var(var)
                && value.len() >= 3
            {
                assert!(!text.contains(&value), "environment value {var} leaked into copied text: {text}");
            }
        }
    }

    #[test]
    fn unknown_chip_omits_results_and_translated_api_is_plain() {
        let sys = System {
            chip: None,
            chip_missing: Some("no Kosmodrom device page could be mapped".to_owned()),
            guest: "Fedora Linux 45".to_owned(),
            processors: Some(4),
            memory_bytes: Some(6 * (1 << 30)),
            driver: Some("0.1.25".to_owned()),
        };
        let supports = vec![ApiSupport {
            api: Api::Direct3D12,
            support: Support::Translated { by: "Proton".to_owned(), into: Api::Vulkan },
        }];
        let saved = vec![BenchResult {
            chip: Some("Apple M5".to_owned()),
            guest: Guest::Linux,
            api: Api::Vulkan,
            preset: Preset::STANDARD,
            program_version: "1.89".to_owned(),
            driver: Some("0.1.25".to_owned()),
            score: Some(1620),
            fps: 9.69,
            median_fps: None,
            low_fps: Some(7.62),
            unix: 1_798_044_147,
            note: None,
        }];
        let text = results_text(Some(&sys), Some(&supports), &saved);
        assert!(text.starts_with(
            "No Kosmodrom device page could be mapped · Fedora Linux 45 · 4 processors · 6 GB · Kosmodrom driver 0.1.25"
        ));
        assert!(text.contains("Direct3D 12: Through Proton (draws through Vulkan)"), "{text}");
        assert!(!text.contains("GravityMark"), "{text}");

        let inactive = System { driver: None, ..sys };
        let inactive_text = results_text(Some(&inactive), Some(&supports), &saved);
        assert!(inactive_text.contains("Kosmodrom driver not active"), "{inactive_text}");
    }
}
