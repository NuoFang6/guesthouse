// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What a TPM's process says to the user. A guest may have taken the process over, and then these are the guest's
//! words. So they are few, short and plain, and each stays on a line of its own.

use std::io::Read;

/// More than the process has to say in all its life.
const LINES: usize = 32;
const LINE: usize = 512;

/// Gives each line to `say` until the process ends. What is too much is read as well, so that the process never
/// waits for it, and is left out.
pub fn pass_on(mut from: impl Read, mut say: impl FnMut(&str)) {
    let (mut line, mut said) = (String::new(), 0);
    let mut end = |line: &mut String| {
        if !line.is_empty() && said < LINES {
            said += 1;
            say(line);
            if said == LINES {
                say("(it says more than it should, and the rest is left out)");
            }
        }
        line.clear();
    };
    let mut bytes = [0; 256];
    loop {
        let there = match from.read(&mut bytes) {
            Ok(0) => break,
            Ok(there) => there,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        for &byte in &bytes[..there] {
            match byte {
                b'\n' => end(&mut line),
                b' '..=b'~' if line.len() < LINE => line.push(char::from(byte)),
                b'\r' | b' '..=b'~' => {}
                _ if line.len() < LINE => line.push('?'),
                _ => {}
            }
        }
    }
    end(&mut line);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn passed_on(said: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        pass_on(said, |line| lines.push(line.to_owned()));
        lines
    }

    #[test]
    fn lines_come_through_as_they_are() {
        assert_eq!(passed_on(b"one\r\n\ntwo\nthe end"), ["one", "two", "the end"]);
    }

    #[test]
    fn a_guests_words_stay_few_short_and_plain() {
        assert_eq!(passed_on(b"\x1b[2Ja\0b\xff\n"), ["?[2Ja?b?"]);
        assert_eq!(passed_on(&[b'x'; 100_000]), ["x".repeat(LINE)]);
        assert_eq!(passed_on(&[b'\n'; 100_000]), [""; 0]);
        let lines = passed_on(&b"x\n".repeat(100_000));
        assert_eq!(lines.len(), LINES + 1);
        assert!(lines[LINES].contains("left out"));
    }
}
