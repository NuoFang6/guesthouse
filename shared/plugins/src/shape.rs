//! The shapes a manifest's words and paths must have. A manifest is read by a person before a plugin
//! is added, and its ids end up in file names, service names and port names, so each is held to the
//! narrowest shape that does its job.

use crate::failure::{Failure, Result};
use guesthouse_basics::text::is_hidden;
use std::fmt;

pub const ID_LONGEST: usize = 40;
pub const NAME_LONGEST: usize = 40;
pub const DESCRIPTION_LONGEST: usize = 160;
/// A path inside the plugin's folder, or inside its payload for a guest.
pub const PATH_LONGEST: usize = 200;
const ID_SHORTEST: usize = 2;
const SHA256_HEX: usize = 64;

/// One line of plain text: nothing that could pass for a second line, or draw over a dialog.
pub fn plain_line(what: &str, text: &str, longest: usize) -> Result<()> {
    if text.trim().is_empty() {
        return Err(Failure(format!("The plugin's {what} is empty.")));
    }
    if text.chars().count() > longest {
        return Err(Failure(format!("The plugin's {what} is longer than {longest} characters.")));
    }
    if text.chars().any(is_hidden) {
        return Err(Failure(format!("The plugin's {what} must be one line of plain text.")));
    }
    Ok(())
}

/// What is shown of a word that was refused: no control characters, and never more than a line.
pub fn shown(text: &str) -> String {
    text.chars().filter(|c| !is_hidden(*c)).take(PATH_LONGEST).collect()
}

/// Lowercase letters, digits and hyphens, a letter first and no hyphen last. It names a folder on this
/// PC, a service and a folder in the guest, and a serial port's name, and each of those takes it as it is.
pub fn is_word(text: &str, longest: usize, joiner: char) -> bool {
    let first = text.chars().next().unwrap_or(' ');
    let last = text.chars().last().unwrap_or(' ');
    (ID_SHORTEST.min(longest)..=longest).contains(&text.len())
        && first.is_ascii_lowercase()
        && last != joiner
        && text.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == joiner)
}

pub fn id_problem(id: &str) -> Option<String> {
    (!is_word(id, ID_LONGEST, '-')).then(|| {
        format!(
            "\"{}\" is not an id a plugin can have. An id is {ID_SHORTEST} to {ID_LONGEST} lowercase \
             letters, digits and hyphens, starting with a letter.",
            shown(id)
        )
    })
}

/// A file inside a folder, named from that folder: parts of letters, digits and `. _ -` between
/// forward slashes, none of them `.` or `..`. It can't leave the folder, and means the same on Linux
/// and in Windows.
pub fn path_problem(what: &str, path: &str) -> Option<String> {
    let part_fine = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    let fine = path.len() <= PATH_LONGEST && path.split('/').all(part_fine);
    (!fine).then(|| {
        format!(
            "The plugin's {what}, \"{}\", is not a path inside its folder. A path is letters, digits \
             and . _ - between forward slashes, at most {PATH_LONGEST} characters.",
            shown(path)
        )
    })
}

pub fn is_sha256(text: &str) -> bool {
    text.len() == SHA256_HEX && text.chars().all(|c| c.is_ascii_digit() || matches!(c, 'a'..='f'))
}

/// A version as three numbers, such as `1.2.0`, which is how Guesthouse's own versions are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let mut number = || {
            let part = parts.next()?;
            let digits = !part.is_empty() && part.len() <= 9 && part.chars().all(|c| c.is_ascii_digit());
            digits.then(|| part.parse().ok()).flatten()
        };
        let version = Self { major: number()?, minor: number()?, patch: number()? };
        parts.next().is_none().then_some(version)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

pub fn version_problem(what: &str, text: &str) -> Option<String> {
    Version::parse(text)
        .is_none()
        .then(|| format!("The plugin's {what}, \"{}\", is not a version such as 1.2.0.", shown(text)))
}
