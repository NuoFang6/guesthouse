//! Pure helpers for graphics API probe results: API command-line words, control-character
//! stripping, software-renderer detection, OpenGL version parsing, and strict single-line JSON
//! serialization and parsing.

use crate::monitor::model::Api;
use crate::performance::model::Support;
use serde_json::{Value, json};

/// Renderer or adapter substrings that draw on the processors rather than a GPU.
const SOFTWARE_NAMES: [&str; 6] =
    ["llvmpipe", "softpipe", "lavapipe", "swiftshader", "gdi generic", "microsoft basic render driver"];

/// Command-line and wire word for an API.
pub(crate) fn api_word(api: Api) -> &'static str {
    match api {
        Api::Direct3D12 => "d3d12",
        Api::Vulkan => "vulkan",
        Api::Direct3D11 => "d3d11",
        Api::OpenGl => "opengl",
        Api::Direct3D9 => "d3d9",
    }
}

/// Parses a `--probe-api` or JSON API word.
pub(crate) fn api_from_word(word: &str) -> Option<Api> {
    match word {
        "d3d12" => Some(Api::Direct3D12),
        "vulkan" => Some(Api::Vulkan),
        "d3d11" => Some(Api::Direct3D11),
        "opengl" => Some(Api::OpenGl),
        "d3d9" => Some(Api::Direct3D9),
        _ => None,
    }
}

/// Drops control characters and surrounding whitespace from untrusted driver text.
pub(crate) fn sanitize(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_owned()
}

/// Whether a device or renderer name names a software rasterizer.
pub(crate) fn is_software_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SOFTWARE_NAMES.iter().any(|needle| lower.contains(needle))
}

/// Turns a probed version and device name into `Works` or `Software`, refusing empty strings.
pub(crate) fn classify(version: String, device: String, software: bool) -> Support {
    let version = sanitize(&version);
    let device = sanitize(&device);
    if version.is_empty() || device.is_empty() {
        return Support::Failed("the driver returned an empty version or device name".to_owned());
    }
    if software || is_software_name(&device) {
        Support::Software { version, device }
    } else {
        Support::Works { version, device }
    }
}

/// Extracts `major.minor` from a desktop OpenGL `GL_VERSION` string (such as `"4.6 (Core Profile)..."`).
pub(crate) fn parse_gl_version(raw: &str) -> Option<String> {
    let token = raw.trim().split_ascii_whitespace().next()?;
    let mut parts = token.split('.');
    let major = parts.next()?;
    let minor = parts.next()?;
    if major.is_empty()
        || minor.is_empty()
        || !major.bytes().all(|b| b.is_ascii_digit())
        || !minor.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let major: u32 = major.parse().ok()?;
    let minor: u32 = minor.parse().ok()?;
    Some(format!("{major}.{minor}"))
}

/// Serializes one probe answer as a single JSON line.
pub(super) fn to_json(support: &Support) -> String {
    let value = match support {
        Support::Works { version, device } => json!({
            "kind": "works",
            "version": sanitize(version),
            "device": sanitize(device),
        }),
        Support::Software { version, device } => json!({
            "kind": "software",
            "version": sanitize(version),
            "device": sanitize(device),
        }),
        Support::Translated { by, into } => json!({
            "kind": "translated",
            "by": sanitize(by),
            "into": api_word(*into),
        }),
        Support::Missing(reason) => json!({
            "kind": "missing",
            "reason": sanitize(reason),
        }),
        Support::Failed(reason) => json!({
            "kind": "failed",
            "reason": sanitize(reason),
        }),
    };
    value.to_string()
}

/// Strictly parses a single JSON line produced by a `--probe-api` child.
pub(super) fn from_json(line: &str) -> Result<Support, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err("the probe printed no answer".to_owned());
    }
    let value: Value = serde_json::from_str(trimmed).map_err(|_| "the probe output is not valid JSON")?;
    let map = value.as_object().ok_or("the probe output is not a JSON object")?;
    let kind = map.get("kind").and_then(Value::as_str).ok_or("the probe answer has no kind")?;
    let field = |name: &str| -> Result<String, String> {
        let raw = map
            .get(name)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("the probe answer is missing '{name}'"))?;
        let clean = sanitize(raw);
        if clean.is_empty() {
            return Err(format!("the probe answer has an empty '{name}'"));
        }
        Ok(clean)
    };
    match kind {
        "works" if map.len() == 3 => {
            Ok(Support::Works { version: field("version")?, device: field("device")? })
        }
        "software" if map.len() == 3 => {
            Ok(Support::Software { version: field("version")?, device: field("device")? })
        }
        "translated" if map.len() == 3 => {
            let by = field("by")?;
            let into_word = field("into")?;
            let into = api_from_word(&into_word)
                .ok_or_else(|| format!("the probe answer named an unknown API '{into_word}'"))?;
            Ok(Support::Translated { by, into })
        }
        "missing" if map.len() == 2 => Ok(Support::Missing(field("reason")?)),
        "failed" if map.len() == 2 => Ok(Support::Failed(field("reason")?)),
        _ => Err(format!("unexpected probe answer kind '{kind}' or fields")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_round_trips_every_variant_and_refuses_junk() {
        let cases = [
            Support::Works { version: "1.4".to_owned(), device: "Apple M5".to_owned() },
            Support::Software { version: "4.5".to_owned(), device: "llvmpipe".to_owned() },
            Support::Translated { by: "Proton".to_owned(), into: Api::Vulkan },
            Support::Missing("Vulkan loader is not installed".to_owned()),
            Support::Failed("vkCreateDevice failed (-3)".to_owned()),
        ];
        for case in cases {
            let encoded = to_json(&case);
            assert!(!encoded.contains('\n'));
            assert_eq!(from_json(&encoded), Ok(case));
        }

        // Control characters in incoming strings are dropped.
        let with_ctrl = r#"{"kind":"works","version":"1.4\u0007","device":"Apple\n M5"}"#;
        assert_eq!(
            from_json(with_ctrl),
            Ok(Support::Works { version: "1.4".to_owned(), device: "Apple M5".to_owned() })
        );

        // Strict rejection of malformed, incomplete, extra-field, or empty-field JSON.
        for bad in [
            "",
            "not json",
            "[]",
            "{}",
            r#"{"kind":"unknown","reason":"x"}"#,
            r#"{"kind":"works","version":"1.4"}"#,
            r#"{"kind":"works","version":"1.4","device":"Apple M5","extra":1}"#,
            r#"{"kind":"works","version":"","device":"Apple M5"}"#,
            r#"{"kind":"missing","reason":"\u0001\t "}"#,
            r#"{"kind":"translated","by":"Proton","into":"metal"}"#,
            "{\"kind\":\"missing\",\"reason\":\"x\"}\nextra",
        ] {
            assert!(from_json(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn software_renderers_are_detected() {
        for name in [
            "llvmpipe (LLVM 19.1.7, 128 bits)",
            "softpipe",
            "lavapipe",
            "SwiftShader Device (Subzero)",
            "GDI Generic",
            "Microsoft Basic Render Driver",
            "zink Vulkan 1.4(llvmpipe (LLVM 19.1.7, 128 bits))",
        ] {
            assert!(is_software_name(name), "expected software for {name:?}");
            assert!(matches!(classify("1.4".to_owned(), name.to_owned(), false), Support::Software { .. }));
        }

        for hardware in ["Apple M5", "KosmicKrisp", "zink Vulkan 1.4(Apple M5)"] {
            assert!(!is_software_name(hardware), "expected hardware for {hardware:?}");
            assert!(matches!(classify("1.4".to_owned(), hardware.to_owned(), false), Support::Works { .. }));
            // Explicit API flag (Vulkan CPU or DXGI software flag) marks it Software regardless of name.
            assert!(matches!(
                classify("1.4".to_owned(), hardware.to_owned(), true),
                Support::Software { .. }
            ));
        }

        assert!(matches!(classify(String::new(), "Apple M5".to_owned(), false), Support::Failed(_)));
    }

    #[test]
    fn gl_version_extracts_major_and_minor() {
        assert_eq!(parse_gl_version("4.6 (Core Profile) Mesa 26.0.0"), Some("4.6".to_owned()));
        assert_eq!(parse_gl_version("4.5.0 NVIDIA 550.10"), Some("4.5".to_owned()));
        assert_eq!(parse_gl_version("1.1.0"), Some("1.1".to_owned()));
        assert_eq!(parse_gl_version("OpenGL ES 3.2 Mesa 26.0"), None);
        assert_eq!(parse_gl_version(""), None);
        assert_eq!(parse_gl_version("4"), None);
    }
}
