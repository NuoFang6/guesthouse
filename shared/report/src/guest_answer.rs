//! What a running Windows guest says about itself in a report: the answer of
//! `guest/windows/report.ps1`, which every host has its guest run. Its parts start with `=== name`;
//! `names` is the guest's computer, then its accounts, which are taken out of the rest and never go
//! in; `end` says the script got to its end.
//!
//! Asking the guest stays with each host, as it draws on the system: the Linux host sends the script
//! to its agent, the Mac host's agent carries it from the install on.

use regex::Regex;

const SECTION_START: &str = "=== ";
const NAMES: &str = "names";
const END: &str = "end";
const LOG_START: &str = "log ";
/// What a guest account's name becomes.
pub const GUEST_USER_MARK: &str = "<guest-user>";
/// What the guest's computer name becomes.
pub const GUEST_PC_MARK: &str = "<guest-pc>";
/// Accounts every Windows has, whose names are words in its own logs and say nothing of whose it is.
const BUILT_IN_ACCOUNTS: [&str; 4] = ["Administrator", "Guest", "DefaultAccount", "WDAGUtilityAccount"];
/// A name shorter than this is left: it would take letters out of ordinary words.
const SHORTEST_NAME: usize = 3;

/// What the guest's answer holds.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct GuestAnswer {
    /// Each part, by the file it becomes in the bundle.
    pub parts: Vec<(String, String)>,
    /// The guest's computer name, then its accounts, to take out of the parts.
    pub names: Vec<String>,
    /// Whether the script got to its end, rather than the time or the size running out.
    pub whole: bool,
}

impl GuestAnswer {
    /// The parts with the guest's computer and its own accounts' names taken out.
    pub fn without_names(&self) -> Vec<(String, String)> {
        let mut names: Vec<(&str, &str)> = Vec::new();
        if let Some((computer, accounts)) = self.names.split_first() {
            names.push((GUEST_PC_MARK, computer));
            let own = accounts.iter().filter(|account| {
                !BUILT_IN_ACCOUNTS.iter().any(|built_in| built_in.eq_ignore_ascii_case(account))
            });
            names.extend(own.map(|account| (GUEST_USER_MARK, account.as_str())));
        }
        self.parts.iter().map(|(name, text)| (name.clone(), scrub_names(text, &names))).collect()
    }
}

/// Splits the script's output into its parts.
pub fn read_answer(said: &str) -> GuestAnswer {
    let mut answer = GuestAnswer::default();
    let mut current: Option<(String, String)> = None;
    for line in said.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(name) = line.strip_prefix(SECTION_START) {
            if let Some(part) = current.take() {
                answer.parts.push(part);
            }
            if name == END {
                answer.whole = true;
                continue;
            }
            current = Some((file_name(name), String::new()));
            continue;
        }
        match &mut current {
            Some((name, _)) if name == NAMES => {
                let word = line.trim();
                if !word.is_empty() && !answer.names.iter().any(|known| known == word) {
                    answer.names.push(word.to_owned());
                }
            }
            Some((_, text)) => {
                text.push_str(line);
                text.push('\n');
            }
            None => {}
        }
    }
    if let Some(part) = current.take() {
        answer.parts.push(part);
    }
    answer.parts.retain(|(name, _)| name != NAMES);
    answer
}

/// `log nv-files.log` is that file, and anything else is a text file of its name. Only plain names
/// are taken, so the guest can't name a path.
fn file_name(part: &str) -> String {
    let name = part.strip_prefix(LOG_START).unwrap_or(part);
    let plain: String = name
        .chars()
        .filter(|letter| letter.is_ascii_alphanumeric() || matches!(letter, '-' | '_' | '.'))
        .collect();
    let plain = plain.trim_start_matches('.');
    if part == NAMES {
        NAMES.to_owned()
    } else if part.starts_with(LOG_START) {
        plain.to_owned()
    } else {
        format!("{plain}.txt")
    }
}

/// Takes each name out where it stands as a word, whatever its case, for names found along the way,
/// such as a guest's computer and accounts. A name shorter than a bare name may be is left.
pub fn scrub_names(text: &str, names: &[(&str, &str)]) -> String {
    let mut kept: Vec<(&str, &str)> =
        names.iter().copied().filter(|(_, name)| name.len() >= SHORTEST_NAME).collect();
    if kept.is_empty() {
        return text.to_owned();
    }
    // One pass, so a mark that holds a name, as `<guest-user>` holds `Guest`, isn't taken apart.
    kept.sort_by_key(|(_, name)| std::cmp::Reverse(name.len()));
    let words: Vec<String> = kept.iter().map(|(_, name)| regex::escape(name)).collect();
    let Ok(pattern) = Regex::new(&format!(r"(?i)\b(?:{})\b", words.join("|"))) else {
        return text.to_owned();
    };
    pattern
        .replace_all(text, |found: &regex::Captures| {
            let word = &found[0];
            kept.iter()
                .find(|(_, name)| name.eq_ignore_ascii_case(word))
                .map_or(word, |(mark, _)| mark)
                .to_owned()
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWER: &str = "=== names\r\nDESKTOP-QUILL7\r\nquillon\r\nquillon\r\nGuest\r\n\
                          === log nv-files.log\r\nplaced 41 files for quillon\r\n\
                          === log ../../evil\r\nnope\r\n\
                          === events\r\n2026-11-17T10:00:00 Display 4101 Warning: the driver stopped responding\r\n\
                          === windows\r\nMicrosoft Windows 11 Pro 10.0.26100.2314\r\n\
                          === dumps\r\nC:\\Windows\\Minidump\\111726-01.dmp, 2026-11-17T10:00:01, 1234 bytes\r\n\
                          === end\r\n";

    #[test]
    fn the_answer_splits_into_its_parts() {
        let answer = read_answer(ANSWER);
        let names: Vec<&str> = answer.parts.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["nv-files.log", "evil", "events.txt", "windows.txt", "dumps.txt"]);
        assert_eq!(answer.names, ["DESKTOP-QUILL7", "quillon", "Guest"]);
        assert!(answer.whole);
        assert_eq!(answer.parts[3].1, "Microsoft Windows 11 Pro 10.0.26100.2314\n");
    }

    #[test]
    fn an_answer_cut_short_says_so() {
        let answer = read_answer("=== names\nPC\n=== events\nhalf a li");
        assert!(!answer.whole);
        assert_eq!(answer.parts, [("events.txt".to_owned(), "half a li\n".to_owned())]);
    }

    #[test]
    fn the_guests_names_are_taken_out() {
        let parts = read_answer(ANSWER).without_names();
        let all: String = parts.iter().map(|(_, text)| text.as_str()).collect();
        assert!(!all.contains("quillon") && !all.contains("DESKTOP-QUILL7"), "{all}");
        assert!(all.contains("placed 41 files for <guest-user>"));
        assert!(!all.contains("<guest-user>-user"), "a built-in account's name isn't taken out of words");
        assert!(!parts.iter().any(|(name, _)| name.contains("names")), "the names never go in");
    }
}
