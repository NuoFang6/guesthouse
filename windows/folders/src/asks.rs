// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the server asks of the opener, which has the rights of the user who shares the folders, and what it's told.
//!
//! The guest may have taken the server over, so these are few and each has one form. An ask is [`HEADER`] bytes and
//! two paths behind them, and whatever isn't exactly as one is written here is no ask. An answer always has the
//! same length.

use std::io::{self, ErrorKind, Read, Write};

use crate::names::{LONGEST_PATH, is_path};

const HEADER: usize = 24;
const ANSWER: usize = 80;

/// What is to be done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum What {
    /// To say what is there.
    Look = 1,
    /// To open the file.
    File = 2,
    /// To make the file and open it.
    MakeFile = 3,
    /// To open the folder, for what is in it to be listed.
    Folder = 4,
    MakeFolder = 5,
    Remove = 6,
    Rename = 7,
    /// To change its times and whether it's read-only.
    Change = 8,
    /// To let the file have holes.
    Holes = 9,
}

/// What an ask may say beside that.
pub mod flag {
    pub const READ: u8 = 1;
    pub const WRITE: u8 = 2;
    /// It mustn't be there yet.
    pub const ANEW: u8 = 4;
    pub const READ_ONLY: u8 = 8;
    /// Whether it's read-only is to be changed.
    pub const CHANGES_READ_ONLY: u8 = 16;
    /// It's a folder that is to be removed.
    pub const FOLDER: u8 = 32;
}

impl What {
    const ALL: [What; 9] = [
        What::Look,
        What::File,
        What::MakeFile,
        What::Folder,
        What::MakeFolder,
        What::Remove,
        What::Rename,
        What::Change,
        What::Holes,
    ];

    fn flags(self) -> u8 {
        match self {
            What::File => flag::READ | flag::WRITE,
            What::MakeFile => flag::READ | flag::WRITE | flag::ANEW | flag::READ_ONLY,
            What::Remove => flag::FOLDER,
            What::Change => flag::READ_ONLY | flag::CHANGES_READ_ONLY,
            What::Look | What::Folder | What::MakeFolder | What::Rename | What::Holes => 0,
        }
    }

    /// Whether it can be asked of the shared folder itself, which nobody but its user may move or remove.
    fn is_for_the_whole(self) -> bool {
        matches!(self, What::Look | What::Folder | What::Change)
    }
}

/// One ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    pub what: What,
    pub flags: u8,
    /// Which of the shared folders, by its place among them.
    pub share: u16,
    /// The times that it is to have, in Windows' numbers, and zero for one that stays.
    pub accessed: i64,
    pub written: i64,
    /// From the shared folder on.
    pub path: Vec<u16>,
    /// The new one of what is renamed.
    pub to: Vec<u16>,
}

impl Ask {
    pub fn new(what: What, share: u16, path: &[u16]) -> Self {
        Ask { what, flags: 0, share, accessed: 0, written: 0, path: path.to_vec(), to: Vec::new() }
    }

    pub fn has(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }

    fn is_one(&self) -> bool {
        let times = [self.accessed, self.written];
        self.flags & !self.what.flags() == 0
            // Less than zero means something of its own to Windows.
            && times.iter().all(|&time| time == 0 || time > 0 && self.what == What::Change)
            && is_path(&self.path)
            && is_path(&self.to)
            && (self.what.is_for_the_whole() || !self.path.is_empty())
            && self.to.is_empty() == (self.what != What::Rename)
    }

    pub fn write(&self, mut to: impl Write) -> io::Result<()> {
        if !self.is_one() {
            return Err(io::Error::new(ErrorKind::InvalidInput, "this can't be asked"));
        }
        let mut ask = Vec::with_capacity(HEADER + 2 * (self.path.len() + self.to.len()));
        ask.extend([self.what as u8, self.flags]);
        ask.extend(self.share.to_le_bytes());
        ask.extend(self.accessed.to_le_bytes());
        ask.extend(self.written.to_le_bytes());
        ask.extend((self.path.len() as u16).to_le_bytes());
        ask.extend((self.to.len() as u16).to_le_bytes());
        ask.extend(self.path.iter().chain(&self.to).flat_map(|unit| unit.to_le_bytes()));
        to.write_all(&ask)
    }

    /// The next ask, if the other side hasn't closed its end.
    pub fn read(mut from: impl Read) -> io::Result<Option<Self>> {
        let mut header = [0; HEADER];
        // Nothing at all is the end, and a part is none.
        if from.read(&mut header[..1])? == 0 {
            return Ok(None);
        }
        from.read_exact(&mut header[1..])?;
        let none = || io::Error::new(ErrorKind::InvalidData, "what the server asks is no ask");
        let short = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
        let [path, to] = [20, 22].map(|at| usize::from(short(at)));
        if path.max(to) > LONGEST_PATH {
            return Err(none());
        }
        let mut units = |count: usize| -> io::Result<Vec<u16>> {
            let mut bytes = vec![0; 2 * count];
            from.read_exact(&mut bytes)?;
            Ok(bytes.chunks_exact(2).map(|unit| u16::from_le_bytes([unit[0], unit[1]])).collect())
        };
        let (path, to) = (units(path)?, units(to)?);
        let ask = Ask {
            what: What::ALL.into_iter().find(|what| *what as u8 == header[0]).ok_or_else(none)?,
            flags: header[1],
            share: short(2),
            accessed: long(&header, 4) as i64,
            written: long(&header, 12) as i64,
            path,
            to,
        };
        if ask.is_one() { Ok(Some(ask)) } else { Err(none()) }
    }
}

fn long(bytes: &[u8], at: usize) -> u64 {
    let mut long = [0; 8];
    long.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(long)
}

/// The answer, in numbers whose meaning depends on what was asked. The first is an error's, or zero.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Answer(pub [u64; ANSWER / 8]);

impl Answer {
    pub fn write(&self, mut to: impl Write) -> io::Result<()> {
        let mut answer = [0; ANSWER];
        for (bytes, number) in answer.chunks_exact_mut(8).zip(self.0) {
            bytes.copy_from_slice(&number.to_le_bytes());
        }
        to.write_all(&answer)
    }

    pub fn read(mut from: impl Read) -> io::Result<Self> {
        let mut answer = [0; ANSWER];
        from.read_exact(&mut answer)?;
        Ok(Answer(std::array::from_fn(|index| long(&answer, 8 * index))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(path: &str) -> Vec<u16> {
        path.encode_utf16().collect()
    }

    fn ask(what: What, path: &str) -> Ask {
        Ask::new(what, 3, &units(path))
    }

    #[test]
    fn asks_and_answers_come_out_as_they_went_in() {
        let asks = [
            ask(What::Look, ""),
            Ask { flags: flag::READ | flag::WRITE, ..ask(What::File, r"a\b") },
            Ask { flags: flag::WRITE | flag::ANEW | flag::READ_ONLY, ..ask(What::MakeFile, "日本") },
            ask(What::Folder, ""),
            ask(What::MakeFolder, "a"),
            Ask { flags: flag::FOLDER, ..ask(What::Remove, "a") },
            Ask { to: units(r"b\c"), ..ask(What::Rename, "a") },
            Ask { flags: flag::CHANGES_READ_ONLY, accessed: 1, written: i64::MAX, ..ask(What::Change, "") },
            ask(What::Holes, "a"),
        ];
        let mut pipe = Vec::new();
        asks.iter().for_each(|ask| ask.write(&mut pipe).unwrap());
        let mut from = &pipe[..];
        for ask in asks {
            assert_eq!(Ask::read(&mut from).unwrap(), Some(ask));
        }
        assert_eq!(Ask::read(&mut from).unwrap(), None);
        let answer = Answer(std::array::from_fn(|index| u64::MAX - index as u64));
        let mut pipe = Vec::new();
        answer.write(&mut pipe).unwrap();
        assert_eq!((pipe.len(), Answer::read(&pipe[..]).unwrap()), (ANSWER, answer));
    }

    /// The bytes of an ask that `write` wouldn't write.
    fn bytes(ask: &Ask) -> Vec<u8> {
        let mut bytes = Vec::new();
        Ask::new(What::Look, ask.share, &[]).write(&mut bytes).unwrap();
        bytes[0] = ask.what as u8;
        bytes[1] = ask.flags;
        bytes[4..12].copy_from_slice(&ask.accessed.to_le_bytes());
        bytes[12..20].copy_from_slice(&ask.written.to_le_bytes());
        bytes[20..22].copy_from_slice(&(ask.path.len() as u16).to_le_bytes());
        bytes[22..24].copy_from_slice(&(ask.to.len() as u16).to_le_bytes());
        bytes.extend(ask.path.iter().chain(&ask.to).flat_map(|unit| unit.to_le_bytes()));
        bytes
    }

    #[test]
    fn what_is_no_ask_is_refused() {
        let good = Ask { to: units("b"), ..ask(What::Rename, "a") };
        assert_eq!(Ask::read(&bytes(&good)[..]).unwrap(), Some(good.clone()));
        for wrong in [
            ask(What::Look, r"..\a"),
            ask(What::Look, r"\a"),
            ask(What::Look, "a:b"),
            ask(What::Look, r"a\nul"),
            ask(What::Look, r"\??\C:\a"),
            Ask { path: vec![0xd800], ..ask(What::Look, "") },
            Ask { flags: flag::WRITE, ..ask(What::Look, "a") },
            Ask { flags: flag::ANEW, ..ask(What::File, "a") },
            Ask { flags: 0x80, ..ask(What::MakeFile, "a") },
            Ask { written: 1, ..ask(What::File, "a") },
            Ask { written: -1, ..ask(What::Change, "a") },
            Ask { accessed: i64::MIN, ..ask(What::Change, "a") },
            Ask { to: units("b"), ..ask(What::Remove, "a") },
            Ask { to: units(r"..\b"), ..good.clone() },
            ask(What::Rename, "a"),
            Ask { path: Vec::new(), ..good },
            ask(What::Remove, ""),
            ask(What::File, ""),
            ask(What::MakeFile, ""),
            ask(What::MakeFolder, ""),
            ask(What::Holes, ""),
        ] {
            assert_eq!(
                Ask::read(&bytes(&wrong)[..]).unwrap_err().kind(),
                ErrorKind::InvalidData,
                "{wrong:?}"
            );
            assert!(wrong.write(Vec::new()).is_err(), "{wrong:?}");
        }
        let mut unknown = bytes(&ask(What::Look, "a"));
        for what in [0, 10, 255] {
            unknown[0] = what;
            assert_eq!(Ask::read(&unknown[..]).unwrap_err().kind(), ErrorKind::InvalidData);
        }
        // Too long is said before there is room for it, and one that isn't all there is none.
        let mut long = bytes(&ask(What::Look, ""));
        long[20..22].copy_from_slice(&(LONGEST_PATH as u16 + 1).to_le_bytes());
        assert_eq!(Ask::read(&long[..]).unwrap_err().kind(), ErrorKind::InvalidData);
        let whole = bytes(&ask(What::Look, "abc"));
        for length in 1..whole.len() {
            assert_eq!(Ask::read(&whole[..length]).unwrap_err().kind(), ErrorKind::UnexpectedEof);
        }
    }
}
