//! Reading a Windows installer disc's `sources/lang.ini` so Setup is never asked for a UI language
//! the disc does not carry.

/// The file on a Windows installer disc that lists the languages its Setup carries.
pub const LANGUAGES_FILE: &str = "sources/lang.ini";

/// The language Setup is to show, from the disc's `sources/lang.ini`: the first of its
/// "Available UI Languages", written as Setup writes it (`en-US`). `None` when the file says none,
/// or something that is not a language's name.
pub fn disc_ui_language(lang_ini: &[u8]) -> Option<String> {
    let text = if lang_ini.starts_with(&[0xff, 0xfe]) {
        let units: Vec<u16> =
            lang_ini[2..].as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(lang_ini).into_owned()
    };
    let mut in_list = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_list = line.eq_ignore_ascii_case("[Available UI Languages]");
            continue;
        }
        if !in_list || line.is_empty() {
            continue;
        }
        let name = line.split('=').next().unwrap_or_default().trim();
        return language_name(name);
    }
    None
}

/// `en-us` as `en-US` and `sr-latn-rs` as `sr-Latn-RS`: the language in small letters, the region in capitals.
/// `None` for anything that is not two or three letters, a script of four if there is one, and a region of two.
pub fn language_name(name: &str) -> Option<String> {
    let (language, rest) = name.split_once('-')?;
    let (script, region) =
        rest.split_once('-').map_or((None, rest), |(script, region)| (Some(script), region));
    let letters = |part: &str, sizes: &[usize]| {
        sizes.contains(&part.len()) && part.chars().all(|c| c.is_ascii_alphabetic())
    };
    if !letters(language, &[2, 3])
        || !letters(region, &[2])
        || !script.is_none_or(|script| letters(script, &[4]))
    {
        return None;
    }
    let script = script.map(|script| {
        let (first, rest) = script.split_at(1);
        format!("-{}{}", first.to_ascii_uppercase(), rest.to_ascii_lowercase())
    });
    let (language, script) = (language.to_ascii_lowercase(), script.unwrap_or_default());
    Some(format!("{language}{script}-{}", region.to_ascii_uppercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_first_available_ui_language_in_utf8_and_utf16() {
        let english = b"[Available UI Languages]\r\nen-US = 3\r\n[Fallback Languages]\r\nen-US = en-us\r\n";
        assert_eq!(disc_ui_language(english).as_deref(), Some("en-US"));

        let intl = b"[Available UI Languages]\r\nen-gb = 3\r\n";
        assert_eq!(disc_ui_language(intl).as_deref(), Some("en-GB"));

        let two = b"[Available UI Languages]\nde-de = 3\nen-US = 0\n";
        assert_eq!(disc_ui_language(two).as_deref(), Some("de-DE"));

        let mut utf16 = vec![0xff, 0xfe];
        for unit in "[Available UI Languages]\r\nja-jp = 3\r\n".encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(disc_ui_language(&utf16).as_deref(), Some("ja-JP"));
    }

    #[test]
    fn a_language_may_have_a_script() {
        assert_eq!(language_name("sr-latn-rs").as_deref(), Some("sr-Latn-RS"));
        assert_eq!(language_name("SR-CYRL-RS").as_deref(), Some("sr-Cyrl-RS"));
        for not_one in ["sr-Latn", "sr-Lat-RS", "sr-La<n-RS", "sr-Latn-RS-x", "sr--RS", "en", ""] {
            assert_eq!(language_name(not_one), None, "{not_one}");
        }
    }

    #[test]
    fn rejects_missing_or_malformed_language_entries() {
        assert_eq!(disc_ui_language(b""), None);
        assert_eq!(disc_ui_language(b"[Fallback Languages]\nen-us = en-us\n"), None);
        assert_eq!(disc_ui_language(b"[Available UI Languages]\nenglish = 3\n"), None);
        assert_eq!(disc_ui_language(b"[Available UI Languages]\nen-us</UILanguage> = 3\n"), None);
    }
}
