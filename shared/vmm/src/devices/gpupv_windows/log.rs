// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The VMM's log, for what the guest's programs bring about.

use std::collections::BTreeSet;
use std::fmt::Display;
use std::io::{BufReader, Read};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use guesthouse_gpupv::{ProgramId, SURFACE_NOTE};

/// Lines in the log at once, and how long until there may be one more. That is for all of a guest's programs together.
///
/// Lines that begin with [`SURFACE_NOTE`] have as many of their own, so that neither kind takes the other's.
const MOST_LINES: u32 = 2000;
const A_LINE_EVERY: Duration = Duration::from_secs(10);
/// In characters, and as much of a line that a process writes for the log. The rest of a longer one is left out.
const LONGEST: usize = 1000;

#[derive(Default)]
pub struct Log {
    lines: Mutex<Lines>,
    surfaces: Mutex<Lines>,
}

struct Lines {
    left: u32,
    grown: Instant,
    /// It was said that there are none left. Once is enough.
    said_so: bool,
    /// What Windows calls the things that programs have shared so far.
    types: BTreeSet<&'static str>,
    /// How many were wanted, whether there was room for them or not.
    #[cfg(test)]
    wanted: u32,
}

impl Default for Lines {
    fn default() -> Self {
        Self {
            left: MOST_LINES,
            grown: Instant::now(),
            said_so: false,
            types: BTreeSet::new(),
            #[cfg(test)]
            wanted: 0,
        }
    }
}

impl Lines {
    /// Whether there may be one more.
    fn take(&mut self) -> bool {
        #[cfg(test)]
        {
            self.wanted += 1;
        }
        let more = self.grown.elapsed().as_secs() / A_LINE_EVERY.as_secs();
        if more > 0 {
            self.grown = Instant::now();
            self.left = MOST_LINES.min(self.left.saturating_add(more.min(u64::from(MOST_LINES)) as u32));
        }
        let is_one = self.left > 0;
        self.left = self.left.saturating_sub(1);
        is_one
    }

    /// Whether to say now that lines will be missing.
    fn has_run_out(&mut self) -> bool {
        self.left == 0 && !std::mem::replace(&mut self.said_so, true)
    }
}

fn write(lines: &mut Lines, of: &str, line: std::fmt::Arguments<'_>) {
    if lines.take() {
        eprintln!("guesthouse-vmm: the guest's graphics{line}");
        if lines.has_run_out() {
            let seconds = A_LINE_EVERY.as_secs();
            eprintln!("guesthouse-vmm: the guest's graphics: {of} have one line in {seconds} s from here on");
        }
    }
}

impl Log {
    fn lines(&self) -> MutexGuard<'_, Lines> {
        self.lines.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn surfaces(&self) -> MutexGuard<'_, Lines> {
        self.surfaces.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn say(&self, program: ProgramId, what: impl Display) {
        let line = as_a_line(&what.to_string());
        let (mut lines, of) = match line.starts_with(SURFACE_NOTE) {
            true => (self.surfaces(), "shared surfaces"),
            false => (self.lines(), "other things"),
        };
        write(&mut lines, of, format_args!(", program {:#x}: {line}", program.0));
    }

    /// What isn't about one program.
    pub fn say_of_all(&self, what: impl Display) {
        write(&mut self.lines(), "other things", format_args!(": {}", as_a_line(&what.to_string())));
    }

    /// A program shares something by a handle of this type. Each type is told once.
    pub fn say_type(&self, name: &'static str) {
        let is_new = self.lines().types.insert(name);
        if is_new {
            self.say_of_all(format_args!("what programs share has handles of the type {name}"));
        }
    }

    /// Those that were told.
    #[cfg(test)]
    pub fn types(&self) -> Vec<&'static str> {
        self.lines().types.iter().copied().collect()
    }

    /// How many lines it was asked for so far.
    #[cfg(test)]
    pub fn wanted(&self) -> u32 {
        self.lines().wanted
    }
}

/// Passes on what a process writes until it ends, cut into lines of a limited length.
pub fn each_line(from: impl Read, mut say: impl FnMut(&str)) {
    let mut from = BufReader::new(from);
    loop {
        let mut line = Vec::new();
        let mut byte = [0];
        while line.len() < LONGEST && line.last() != Some(&b'\n') {
            match from.read(&mut byte) {
                Ok(1) => line.push(byte[0]),
                _ => break,
            }
        }
        if line.is_empty() {
            return;
        }
        say(String::from_utf8_lossy(&line).trim_end());
    }
}

/// It should be a line already, and no long one, but what a process says isn't to be trusted.
fn as_a_line(text: &str) -> String {
    let mut left = text.chars();
    let begin = left.by_ref().take(LONGEST).map(|c| if c.is_control() { ' ' } else { c });
    let mut line: String = begin.collect();
    if left.next().is_some() {
        line.push_str(" (and more)");
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_type_is_told_once() {
        let log = Log::default();
        ["one", "other", "one", "one"].into_iter().for_each(|name| log.say_type(name));
        assert_eq!((log.types(), log.wanted()), (vec!["one", "other"], 2));
    }

    #[test]
    fn the_log_stays_in_lines_and_ends_somewhere() {
        assert_eq!(as_a_line("a\r\nb\u{1b}[2Jc"), "a  b [2Jc");
        let longest = "\u{e9}".repeat(LONGEST);
        assert_eq!(as_a_line(&longest), longest);
        assert_eq!(as_a_line(&"\u{e9}".repeat(4 << 20)), longest + " (and more)");
        let mut lines = Lines::default();
        assert_eq!((0..MOST_LINES * 2).filter(|_| lines.take()).count(), MOST_LINES as usize);
        lines.grown = Instant::now().checked_sub(A_LINE_EVERY * 3).unwrap();
        assert_eq!((0..10).filter(|_| lines.take()).count(), 3);
        assert!(lines.has_run_out() && !lines.has_run_out(), "it's said once");
    }

    #[test]
    fn surfaces_and_the_rest_take_no_lines_from_each_other() {
        let log = Log::default();
        (0..MOST_LINES + 1).for_each(|_| log.say(ProgramId(0x40), "anything"));
        assert_eq!((log.lines().left, log.surfaces().left), (0, MOST_LINES));
        log.say(ProgramId(0x40), format_args!("{SURFACE_NOTE}surface 1"));
        assert_eq!(log.surfaces().left, MOST_LINES - 1);
        assert!(log.lines().said_so && !log.surfaces().said_so);
    }
}
