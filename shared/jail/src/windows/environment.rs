//! The environment of a jailed program. It isn't its starter's, as there may be a password or a token in that
//! one, and whoever gets into the program gets to read it.

use super::wide;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;

/// What a jailed program gets from its starter's: where Windows is, which some of Windows' own libraries ask,
/// and whether to say where it was when it panics.
const PASSED_ON: [&str; 2] = ["SystemRoot", "RUST_BACKTRACE"];

/// Windows starts nothing in a container that has a profile without this. It puts the container's own folder
/// there instead of the user's.
const FOR_A_PROFILE: &str = "LOCALAPPDATA";

/// Those and the variables `given`, as Windows takes them: each with a zero at its end, by name, and one more
/// zero after the last.
pub(super) fn block(given: &[(OsString, OsString)], has_a_profile: bool) -> io::Result<Vec<u16>> {
    let names = PASSED_ON.iter().chain(has_a_profile.then_some(&FOR_A_PROFILE));
    let passed_on = names.filter_map(|name| Some((name.into(), std::env::var_os(name)?)));
    // Windows doesn't tell capitals from small letters in a name.
    let all: BTreeMap<OsString, (OsString, OsString)> = passed_on
        .chain(given.iter().cloned())
        .map(|(name, value)| (name.to_ascii_uppercase(), (name, value)))
        .collect();
    let mut block = Vec::new();
    for (name, value) in all.values() {
        let mut line = name.clone();
        line.push(OsStr::new("="));
        line.push(value);
        block.extend(wide(&line)?);
    }
    block.push(0);
    Ok(block)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_jailed_program_gets_what_it_is_given_and_little_of_its_starters() {
        let given = [("Zed", "1"), ("a", "b=c"), ("systemroot", "elsewhere")];
        let given = given.map(|(name, value)| (name.into(), value.into()));
        let text = String::from_utf16(&block(&given, false).unwrap()).unwrap();
        let lines: Vec<_> = text.split('\0').filter(|line| !line.starts_with("RUST_BACKTRACE=")).collect();
        assert_eq!(lines, ["a=b=c", "systemroot=elsewhere", "Zed=1", "", ""]);

        let text = String::from_utf16(&block(&[], false).unwrap()).unwrap();
        assert!(text.starts_with("RUST_BACKTRACE=") || text.starts_with("SystemRoot="), "{text}");
        assert!(text.ends_with("\0\0"));
        assert!(block(&[("a".into(), "b\0c=d".into())], false).is_err());
    }
}
