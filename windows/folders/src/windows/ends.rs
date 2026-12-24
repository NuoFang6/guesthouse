// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The ends of the pipes between the VMM and the program that serves the folders. Whoever starts both makes the
//! pipes, and each of the two gets its ends by an option on its command line.

use std::io::{self, PipeReader, PipeWriter};
use std::os::windows::io::OwnedHandle;

use guesthouse_jail::windows::{name_handles, take_named};

/// How many connections there may be room for. A machine shares at most eight folders.
pub const MOST_ENDS: usize = 16;
const NAMES: [&str; 2] = ["from", "to"];

/// One side's ends of one pair of pipes, which carries one connection at a time.
#[derive(Debug)]
pub struct Ends {
    pub from: PipeReader,
    pub to: PipeWriter,
}

/// Both sides' ends of a new pair.
pub fn pair() -> io::Result<(Ends, Ends)> {
    let (here, to_here) = io::pipe()?;
    let (there, to_there) = io::pipe()?;
    Ok((Ends { from: here, to: to_there }, Ends { from: there, to: to_here }))
}

/// What the option says of `ends`, and the handles, which the program has to inherit.
pub fn name_ends(ends: Vec<Ends>) -> (String, Vec<OwnedHandle>) {
    let ends: Vec<[OwnedHandle; 2]> =
        ends.into_iter().map(|ends| [ends.from.into(), ends.to.into()]).collect();
    let words: Vec<_> = ends.iter().map(|ends| name_handles(NAMES, ends)).collect();
    (words.join(";"), ends.into_iter().flatten().collect())
}

/// Takes the ends that `option` names.
///
/// # Safety
/// Their handles have to be this process's for nothing but this, and may be taken only once.
pub unsafe fn take_ends(option: &str) -> io::Result<Vec<Ends>> {
    let invalid = |why: &str| io::Error::new(io::ErrorKind::InvalidInput, why.to_owned());
    let mut numbers: Vec<&str> =
        option.split([',', ';']).filter_map(|word| Some(word.split_once('=')?.1)).collect();
    numbers.sort_unstable();
    if numbers.windows(2).any(|two| two[0] == two[1]) {
        return Err(invalid("a pipe's end is there twice"));
    }
    if numbers.len() > MOST_ENDS * NAMES.len() {
        return Err(invalid("these are more pipes than there is room for"));
    }
    option
        .split(';')
        .map(|word| {
            // SAFETY: the caller says that they are for this, and none is there twice.
            let [from, to] = unsafe { take_named("folder server", NAMES, word) }?;
            Ok(Ends { from: from.into(), to: to.into() })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::windows::io::IntoRawHandle;

    #[test]
    fn both_sides_reach_each_other_by_the_ends_they_are_named() {
        let (ours, theirs): (Vec<_>, Vec<_>) = (0..3).map(|_| pair().unwrap()).unzip();
        let (option, handles) = name_ends(theirs);
        handles.into_iter().map(IntoRawHandle::into_raw_handle).for_each(drop);
        // SAFETY: nothing else has the handles any more.
        let theirs = unsafe { take_ends(&option) }.unwrap();
        assert_eq!(theirs.len(), 3);
        for (number, (mut ours, mut theirs)) in ours.into_iter().zip(theirs).enumerate() {
            let mut heard = [0; 2];
            ours.to.write_all(&[number as u8, 1]).unwrap();
            theirs.from.read_exact(&mut heard).unwrap();
            assert_eq!(heard, [number as u8, 1]);
            theirs.to.write_all(&[number as u8, 2]).unwrap();
            ours.from.read_exact(&mut heard).unwrap();
            assert_eq!(heard, [number as u8, 2]);
        }
    }

    /// Refused before any handle is looked at, so the numbers needn't be of any.
    #[test]
    fn an_option_that_names_no_ends_is_refused() {
        let many =
            (1..=MOST_ENDS + 1).map(|n| format!("from={},to={}", n * 8, n * 8 + 4)).collect::<Vec<_>>();
        for (option, why) in [
            ("", "names no handle"),
            ("from=4", "to is missing"),
            ("from=4,to=8;from=12,to=4", "there twice"),
            ("from=4,to=4", "there twice"),
            (&many.join(";"), "more pipes"),
        ] {
            // SAFETY: none of these is one that takes any handle.
            let error = unsafe { take_ends(option) }.unwrap_err();
            assert!(error.to_string().contains(why), "{option}: {error}");
        }
    }
}
