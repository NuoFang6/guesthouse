//! Handles that a program inherits, as an option on its command line names them. A handle that is inherited has
//! the same number there, so `Jail::spawn_with` and the number are all it takes.

use super::*;

/// What the option says of `handles`: each by its name in `names`, with its number.
pub fn name_handles<const N: usize>(names: [&str; N], handles: &[OwnedHandle; N]) -> String {
    let numbers = handles.iter().map(|handle| handle.as_raw_handle() as usize);
    let words = names.iter().zip(numbers).map(|(name, number)| format!("{name}={number}"));
    words.collect::<Vec<_>>().join(",")
}

/// Takes the handles that `option` names, in the order of `names`, and has no child of this process inherit them.
/// `whose` is what they lead to, for the errors.
///
/// # Safety
/// They have to be this process's for nothing but this, and may be taken only once.
pub unsafe fn take_named<const N: usize>(
    whose: &str,
    names: [&str; N],
    option: &str,
) -> io::Result<[OwnedHandle; N]> {
    let invalid = |why: String| io::Error::new(io::ErrorKind::InvalidInput, why);
    let mut numbers = [0usize; N];
    for word in option.split(',') {
        let known = word.split_once('=').and_then(|(name, number)| {
            let place = names.iter().position(|known| *known == name)?;
            Some((place, number.parse().ok().filter(|number| *number != 0)?))
        });
        let Some((place, number)) = known else {
            return Err(invalid(format!("{word:?} names no handle of a {whose}")));
        };
        if numbers.contains(&number) || numbers[place] != 0 {
            return Err(invalid(format!("{word:?} is there twice")));
        }
        numbers[place] = number;
    }
    if let Some(missing) = numbers.iter().position(|number| *number == 0) {
        return Err(invalid(format!("the {whose}'s {} is missing", names[missing])));
    }
    for (name, number) in names.iter().zip(numbers) {
        // SAFETY: no memory is passed, and Windows checks the handle.
        check(unsafe { SetHandleInformation(number as HANDLE, HANDLE_FLAG_INHERIT, 0) })
            .map_err(|error| io::Error::new(error.kind(), format!("the {whose}'s {name}: {error}")))?;
    }
    // SAFETY: each handle is open, as it was just changed, and the caller says that it is for this.
    Ok(numbers.map(|number| unsafe { OwnedHandle::from_raw_handle(number as _) }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::windows::io::IntoRawHandle;

    const NAMES: [&str; 2] = ["out", "in"];

    /// Refused before any handle is looked at, so the numbers needn't be of any.
    #[test]
    fn an_option_that_does_not_name_each_handle_once_is_refused() {
        for (option, why) in [
            ("", "names no handle of a pipe"),
            ("out=4", "the pipe's in is missing"),
            ("out=4,in=0", "names no handle"),
            ("out=4,in=x", "names no handle"),
            ("out=4,off=8", "names no handle"),
            ("out=4,in=4", "is there twice"),
            ("out=4,in=8,out=12", "is there twice"),
        ] {
            // SAFETY: none of these is one that takes any handle.
            let error = unsafe { take_named("pipe", NAMES, option) }.unwrap_err();
            assert!(error.to_string().contains(why), "{option}: {error}");
        }
    }

    #[test]
    fn what_is_named_is_what_is_taken() {
        let (reader, writer) = io::pipe().unwrap();
        let handles = [writer.into(), reader.into()];
        let option = name_handles(NAMES, &handles);
        let _ = handles.map(IntoRawHandle::into_raw_handle);
        // In another order than they were named in.
        let turned: Vec<&str> = option.split(',').rev().collect();
        // SAFETY: nothing else has the handles any more.
        let [writer, reader] = unsafe { take_named("pipe", NAMES, &turned.join(",")) }.unwrap();
        io::PipeWriter::from(writer).write_all(b"through").unwrap();
        let mut heard = String::new();
        io::PipeReader::from(reader).read_to_string(&mut heard).unwrap();
        assert_eq!(heard, "through");
    }
}
