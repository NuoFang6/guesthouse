// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the log says of the card's memory that Windows counts for a program's process.

/// Of one program, what was seen and said so far.
#[derive(Default)]
pub struct Count {
    /// Looks at which Windows gave no number.
    missed: u32,
    /// It was said that there is none, or after the first number that there is none any more.
    said_none: bool,
    /// The first was told.
    said_one: bool,
}

impl Count {
    /// A look, with what `Starter::memory_of` says and what the program has by its account. Gives a line for the log: once
    /// if there is no number when there should be one, once for the first number, and once if there is none after that.
    /// One that is zero while the program has nothing says nothing, so it isn't taken for the first.
    pub fn look(&mut self, windows: Option<Option<u64>>, account: u64) -> Option<String> {
        match windows {
            // Nobody has looked yet.
            None => None,
            Some(None) => {
                self.missed = self.missed.saturating_add(1);
                if account == 0 || self.said_none {
                    return None;
                }
                self.said_none = true;
                Some("Windows gives no number for the card's memory that its process has".into())
            }
            Some(Some(bytes)) => {
                if bytes.max(account) == 0 || self.said_one {
                    return None;
                }
                self.said_one = true;
                self.said_none = false;
                let before = match self.missed {
                    0 => String::new(),
                    missed => format!(", after {missed} looks without a number"),
                };
                Some(format!(
                    "Windows counts {bytes:#x} bytes of the card's memory for its process, and its account has \
                     {account:#x}{before}"
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_number_is_told_once_beside_the_account() {
        let mut count = Count::default();
        assert_eq!(count.look(None, 0x1000), None);
        assert_eq!(count.look(Some(Some(0)), 0), None);
        let line =
            "Windows counts 0x3000 bytes of the card's memory for its process, and its account has 0x2000";
        assert_eq!(count.look(Some(Some(0x3000)), 0x2000).as_deref(), Some(line));
        for windows in [Some(0x5000), Some(0)] {
            assert_eq!(count.look(Some(windows), 0x2000), None);
        }
    }

    #[test]
    fn a_number_that_comes_later_is_told_too() {
        let mut count = Count::default();
        assert_eq!(count.look(Some(None), 0), None, "it has nothing yet");
        assert!(count.look(Some(None), 0x2000).unwrap().starts_with("Windows gives no number "));
        assert_eq!(count.look(Some(None), 0x2000), None);
        let line = "Windows counts 0x0 bytes of the card's memory for its process, and its account has 0x2000, \
                    after 3 looks without a number";
        assert_eq!(count.look(Some(Some(0)), 0x2000).as_deref(), Some(line));
        // And that it went away again.
        assert!(count.look(Some(None), 0x2000).unwrap().starts_with("Windows gives no number "));
        for windows in [None, Some(0x5000), None] {
            assert_eq!(count.look(Some(windows), 0x2000), None);
        }
    }
}
