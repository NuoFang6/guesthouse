// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Which names a guest may give a file or a folder. Each is one part of a path: the folders on the way are named one
//! by one, and never by what Windows makes of a longer text.

/// The most of a name that Windows' file systems hold, in units of UTF-16.
pub const LONGEST: usize = 255;

/// Why a name is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// It means something else to Windows than a file of that name, or nothing at all.
    NotPlain,
    TooLong,
}

/// `name` in UTF-16, if it's a plain one.
pub fn plain(name: &str) -> Result<Vec<u16>, Refused> {
    let units: Vec<u16> = name.encode_utf16().collect();
    if units.len() > LONGEST {
        return Err(Refused::TooLong);
    }
    if is_plain(name) { Ok(units) } else { Err(Refused::NotPlain) }
}

/// Neither `.` nor `..`, with no separator, no colon as before an alternate stream, no wildcard, and nothing at its
/// end that Windows' own programs take away. Nor is it a device's, which those programs would open in its place.
fn is_plain(name: &str) -> bool {
    let ends = |end: char| name.ends_with(end);
    !name.is_empty()
        && !ends('.')
        && !ends(' ')
        && !name.chars().any(|character| character < ' ' || r#"/\:<>"|?*"#.contains(character))
        && !is_device(name)
}

/// Whether Windows' own programs take the name for a device's. What is behind a dot doesn't matter to them, nor do
/// spaces before it.
fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ').to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return true;
    }
    let port = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"));
    // Windows takes the small raised digits as well.
    port.is_some_and(|number| {
        let mut digits = number.chars();
        matches!((digits.next(), digits.next()), (Some('0'..='9' | '¹' | '²' | '³'), None))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_name_is_let_through_as_it_is() {
        for name in [
            "a",
            ".git",
            "..a",
            "a b.txt",
            "Übergröße",
            "日本",
            "🦀",
            "con_",
            "console",
            "com10",
            "com",
            "lpt",
            "nul-1",
            "auxiliary.c",
            "$Extend",
            "a~1",
            "-",
            "%TEMP%",
            "[1]",
            "x;y,z=1&",
        ] {
            assert_eq!(plain(name).map(|units| String::from_utf16(&units).unwrap()), Ok(name.to_owned()));
        }
        assert_eq!(plain(&"n".repeat(LONGEST)).unwrap().len(), LONGEST);
    }

    #[test]
    fn a_name_that_leads_elsewhere_is_refused() {
        for name in [
            "",
            ".",
            "..",
            "...",
            "a/b",
            r"a\b",
            "/",
            r"\",
            r"..\a",
            "../a",
            "C:",
            "a:b",
            "a::$DATA",
            ":s",
            "a:$INDEX_ALLOCATION",
            "a*",
            "?",
            "a<",
            "a>",
            "a\"",
            "a|b",
            "a\0",
            "\0",
            "a\nb",
            "\x1f",
            "a.",
            "a ",
            "a. .",
        ] {
            assert_eq!(plain(name), Err(Refused::NotPlain), "{name:?}");
        }
    }

    #[test]
    fn a_devices_name_is_refused_however_it_is_written() {
        for name in [
            "con",
            "CON",
            "Prn",
            "aux",
            "nul",
            "NUL.txt",
            "nul.tar.gz",
            "nul .txt",
            "com1",
            "COM9.log",
            "com0",
            "lpt1",
            "LPT³",
            "com¹.x",
            "conin$",
            "CONOUT$",
            "aux.c",
        ] {
            assert_eq!(plain(name), Err(Refused::NotPlain), "{name:?}");
        }
    }

    #[test]
    fn a_name_is_measured_as_windows_does() {
        assert_eq!(plain(&"n".repeat(LONGEST + 1)), Err(Refused::TooLong));
        // Three bytes and one unit each, and four bytes and two.
        assert!(plain(&"日".repeat(LONGEST)).is_ok());
        assert_eq!(plain(&"🦀".repeat(128)), Err(Refused::TooLong));
    }
}
