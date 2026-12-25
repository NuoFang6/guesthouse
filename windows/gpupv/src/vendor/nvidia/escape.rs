//! What the guest's driver asks its other half, NVIDIA's driver for the kernel, which the guest doesn't have. None
//! of it is passed on.
//!
//! Each gets a "not supported" in the form in which the Linux host gives it (`linux/backend-nvidia/src/escape`).
//! There only a few get one, as it knows the answers to the others. The call itself works, as a driver may take one
//! that fails for more than a no.

use guesthouse_messages::wire::{set_u32, u32_at};

use crate::vendor::Escape;

// The fields that every one has.
const HEADER_SIZE_FIELD: usize = 0x08;
const FUNCTION: usize = 0x10;
const ANSWERED: usize = 0x14;
const RESULT: usize = 0x2C;
const HEADER_SIZE: usize = 0x30;
const RESULT_OK: u32 = 1;
const RESULT_UNSUPPORTED: i32 = -23;

/// This one has a control for the kernel driver in it, with a number, a length and a status of its own.
const FUNCTION_CONTROL: u32 = 0x0500_002B;
const CONTROL: usize = 0x38;
const CONTROL_LENGTH: usize = 0x3C;
const CONTROL_STATUS: usize = 0x40;
const CONTROL_PARAMETERS: usize = 0x44;
const STATUS_NOT_SUPPORTED: u32 = 0x56;

/// Says no in the driver's own form. The log gets the number of what was asked for, and nothing else of it.
pub fn answer(data: &mut [u8]) -> Escape {
    let Ok(function) = u32_at(data, FUNCTION) else {
        return Escape::Refused("it names no function".into());
    };
    let word = |at| u32_at(data, at).unwrap_or(0);
    let (control, length) = (word(CONTROL), word(CONTROL_LENGTH));
    let is_control = function == FUNCTION_CONTROL;
    if data.len() < if is_control { CONTROL_PARAMETERS } else { HEADER_SIZE } {
        return Escape::Refused(format!("function {function:#x} has no room for an answer").into());
    }
    set_u32(data, ANSWERED, 1);
    if is_control {
        set_u32(data, RESULT, RESULT_OK);
        set_u32(data, CONTROL_STATUS, STATUS_NOT_SUPPORTED);
        return Escape::Declined(
            format!("function {function:#x}, control {control:#x} with {length} bytes").into(),
        );
    }
    set_u32(data, HEADER_SIZE_FIELD, HEADER_SIZE as u32);
    set_u32(data, RESULT, RESULT_UNSUPPORTED as u32);
    Escape::Declined(format!("function {function:#x}").into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One with something in each byte, so that a changed one is seen.
    fn asked(function: u32, bytes: usize) -> Vec<u8> {
        let mut data = vec![0x11; bytes];
        set_u32(&mut data, FUNCTION, function);
        data
    }

    fn with(mut data: Vec<u8>, words: &[(usize, u32)]) -> Vec<u8> {
        words.iter().for_each(|&(at, value)| set_u32(&mut data, at, value));
        data
    }

    fn declined(data: &mut [u8]) -> String {
        match answer(data) {
            Escape::Declined(what) => what.into_owned(),
            other => panic!("{other:?}"),
        }
    }

    /// The numbers are some that Direct3D asks for, and one that nobody knows.
    #[test]
    fn every_function_gets_the_drivers_own_no() {
        for function in [0x0100_0152, 0x0100_0090, 0x0100_006B, 0x0100_0001, 0x0100_0021, 0xFFFF_FFFF, 0] {
            for bytes in [0x30, 0x34, 0x37, 0xC0] {
                let before = asked(function, bytes);
                let mut data = before.clone();
                assert_eq!(declined(&mut data), format!("function {function:#x}"));
                let no = [(0x08, 0x30), (0x14, 1), (0x2C, -23i32 as u32)];
                assert_eq!(data, with(before, &no), "{function:#x}, {bytes:#x}");
            }
        }
    }

    #[test]
    fn a_control_gets_it_in_its_own_status() {
        for (control, bytes) in [(0x0080_9908, 0x44), (0x0090_010B, 0x48), (0x2080_0102, 0x200)] {
            let before = with(asked(0x0500_002B, bytes), &[(0x38, control), (0x3C, 0x20)]);
            let mut data = before.clone();
            let what = declined(&mut data);
            assert_eq!(what, format!("function 0x500002b, control {control:#x} with 32 bytes"));
            assert_eq!(data, with(before, &[(0x14, 1), (0x2C, 1), (0x40, 0x56)]), "{control:#x}");
        }
    }

    /// The log says which one it was, and nothing of what else is in it.
    #[test]
    fn the_log_has_nothing_of_the_content() {
        let mut data = with(asked(0x0700_0002, 0x60), &[(0x38, 0x5EC2E7), (0x3C, 0x5EC2E7)]);
        assert!(!declined(&mut data).contains("5ec2e7"));
        let mut data = with(asked(0x0500_002B, 0x60), &[(0x40, 0x5EC2E7), (0x44, 0x5EC2E7)]);
        assert!(!declined(&mut data).contains("5ec2e7"));
    }

    #[test]
    fn one_without_room_for_the_answer_stays_as_it_is() {
        let whole = [asked(0x0100_0152, 0x2F), asked(0x0500_002B, 0x43)];
        for whole in whole {
            for bytes in 0..=whole.len() {
                let mut data = whole[..bytes].to_vec();
                let Escape::Refused(why) = answer(&mut data) else { panic!("{bytes:#x}") };
                let name = if bytes < 0x14 { "no function" } else { "function 0x" };
                assert!(why.contains(name), "{why}");
                assert_eq!(data, whole[..bytes]);
            }
        }
    }
}
