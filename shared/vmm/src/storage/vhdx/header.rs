// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The two headers. They say which log is to be replayed and stand for each other: one is written while the
//! other holds, so a power cut in the middle of it leaves one that is whole.

use std::io;
use std::ops::Range;

use super::bits::{Guid, KIB, MIB, PAGE, Page, checksum, damaged, le16, le32, le64, unknown};
use super::medium::Medium;

const PLACES: [u64; 2] = [64 * KIB, 128 * KIB];
/// Nothing below this is anybody's to write but the headers' own.
pub(super) const HEADERS_END: u64 = 192 * KIB;

const SEQUENCE: usize = 8;
const FILE_GUID: usize = 16;
const DATA_GUID: usize = 32;
const LOG_GUID: usize = 48;
const LOG_VERSION: usize = 64;
const VERSION: usize = 66;
const LOG_LENGTH: usize = 68;
const LOG_OFFSET: usize = 72;

/// What a new header says that the last one didn't.
#[derive(Clone, Copy, Default)]
pub(super) struct News {
    /// The file is no longer what it was.
    pub(super) file: Option<Guid>,
    /// Nor is what the guest sees. A disk made on this one goes by it.
    pub(super) data: Option<Guid>,
    /// The log to replay, or [`Guid::ZERO`] for none.
    pub(super) log: Option<Guid>,
}

pub(super) struct Headers {
    /// The one that holds, and its place.
    current: Box<Page>,
    place: usize,
}

impl Headers {
    pub(super) fn read(medium: &Medium) -> io::Result<Self> {
        let mut found = Vec::new();
        for (place, at) in PLACES.into_iter().enumerate() {
            let mut page = Box::new([0; PAGE]);
            medium.read(at, &mut page[..])?;
            if &page[..4] == b"head" && le32(&page[..], 4) == checksum(&page[..], 4) {
                found.push(Self { current: page, place });
            }
        }
        if let [one, other] = &found[..]
            && one.sequence() == other.sequence()
            && one.current != other.current
        {
            return Err(damaged("its two headers contradict each other"));
        }
        let newest = found.into_iter().max_by_key(Self::sequence);
        let headers = newest.ok_or_else(|| damaged("neither of its two headers is whole"))?;
        let (version, log_version) =
            (le16(&headers.current[..], VERSION), le16(&headers.current[..], LOG_VERSION));
        if (version, log_version) != (1, 0) {
            return Err(unknown(format!("it is of version {version}, and its log of version {log_version}")));
        }
        Ok(headers)
    }

    fn sequence(&self) -> u64 {
        le64(&self.current[..], SEQUENCE)
    }

    pub(super) fn data_guid(&self) -> Guid {
        Guid::at(&self.current[..], DATA_GUID)
    }

    pub(super) fn log_guid(&self) -> Guid {
        Guid::at(&self.current[..], LOG_GUID)
    }

    /// Where the log is, in a file of `len` bytes.
    pub(super) fn log(&self, len: u64) -> io::Result<Range<u64>> {
        let start = le64(&self.current[..], LOG_OFFSET);
        let length = u64::from(le32(&self.current[..], LOG_LENGTH));
        let end = start.checked_add(length).filter(|end| *end <= len);
        match end {
            Some(end) if start >= MIB && length != 0 && (start | length).is_multiple_of(MIB) => {
                Ok(start..end)
            }
            _ => Err(damaged(format!("its log can't be at {start}, {length} bytes long"))),
        }
    }

    /// Writes both, one after the other, so that either has it. `sync` puts what is written on the disk.
    pub(super) fn update(
        &mut self,
        medium: &Medium,
        news: News,
        sync: impl Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        for _ in PLACES {
            let mut next = self.current.clone();
            for (place, guid) in [(FILE_GUID, news.file), (DATA_GUID, news.data), (LOG_GUID, news.log)] {
                if let Some(guid) = guid {
                    next[place..place + 16].copy_from_slice(&guid.0);
                }
            }
            let sequence =
                self.sequence().checked_add(1).ok_or_else(|| damaged("its headers have no number left"))?;
            next[SEQUENCE..SEQUENCE + 8].copy_from_slice(&sequence.to_le_bytes());
            let sum = checksum(&next[..], 4);
            next[4..8].copy_from_slice(&sum.to_le_bytes());
            let place = 1 - self.place;
            medium.write(PLACES[place], &next[..])?;
            sync()?;
            (self.current, self.place) = (next, place);
        }
        Ok(())
    }
}
