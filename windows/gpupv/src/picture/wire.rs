//! What the picture's part in a program's process says to the VMM.

const NOTE: u32 = 3;
const STANDS: u32 = 4;

/// The longest text of a [`FromProgram::Note`], and of the other lines.
pub const LONGEST_NOTE: usize = 300;

/// From a program's process to the VMM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FromProgram<'a> {
    /// A line for the VMM's log, as a jailed process has none.
    Note(&'a str),
    /// The same of a context that a copy waits for in vain, with the number of the shared fence that the text names.
    /// Only the VMM knows whose that is.
    Stands { fence: Option<u32>, text: &'a str },
}

fn cut(text: &str) -> &[u8] {
    &text.as_bytes()[..text.floor_char_boundary(LONGEST_NOTE)]
}

fn line(bytes: &[u8]) -> Option<&str> {
    str::from_utf8(bytes).ok().filter(|text| text.len() <= LONGEST_NOTE)
}

impl<'a> FromProgram<'a> {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Note(text) => [&NOTE.to_le_bytes()[..], cut(text)].concat(),
            Self::Stands { fence, text } => {
                [&STANDS.to_le_bytes()[..], &fence.unwrap_or(0).to_le_bytes(), cut(text)].concat()
            }
        }
    }

    pub fn parse(bytes: &'a [u8]) -> Option<Self> {
        let (kind, rest) = bytes.split_first_chunk()?;
        match u32::from_le_bytes(*kind) {
            NOTE => line(rest).map(Self::Note),
            STANDS => {
                let (fence, text) = rest.split_first_chunk()?;
                let fence = Some(u32::from_le_bytes(*fence)).filter(|&number| number != 0);
                line(text).map(|text| Self::Stands { fence, text })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_reads_back_and_nothing_else_does() {
        let bytes = FromProgram::Note("a line").encode();
        assert_eq!(FromProgram::parse(&bytes), Some(FromProgram::Note("a line")));
        for fence in [None, Some(0x100_0040)] {
            let stands = FromProgram::Stands { fence, text: "a line" };
            assert_eq!(FromProgram::parse(&stands.encode()), Some(stands));
        }
        let cut_short = &[4, 0, 0, 0, 1, 0, 0];
        for nonsense in [&[][..], &[1], &[0; 4], &[99, 0, 0, 0], &[3, 0, 0, 0, 0xFF], cut_short] {
            assert_eq!(FromProgram::parse(nonsense), None, "{nonsense:?}");
        }
    }

    #[test]
    fn a_note_is_cut_at_a_whole_letter() {
        let long = "\u{e9}".repeat(LONGEST_NOTE);
        let bytes = FromProgram::Note(&long).encode();
        assert_eq!(FromProgram::parse(&bytes), Some(FromProgram::Note(&long[..LONGEST_NOTE])));
        assert_eq!(FromProgram::parse(&[&bytes[..], b"xx"].concat()), None);
    }
}
