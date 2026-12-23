// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The firmware's own limits for variables, as EDK2's `VariablePolicy.h` describes them: how large one may be,
//! which attributes it may have, and from when on nobody may change it. The firmware names them while it starts,
//! when they don't bind it yet. Then it closes the list, and they hold until the machine restarts.

use guesthouse_firmware_store::Guid;

use super::service::{ALREADY, INVALID, NO_ROOM, Refused, WRITE_PROTECTED};

/// `VARIABLE_POLICY_ENTRY` without what follows it.
const HEADER: usize = 44;
const REVISION: u32 = 0x0001_0000;
const APPEND: u32 = 1 << 6;
/// The guest decides how many there are, up to this.
const MOST: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Lock {
    Open,
    Now,
    /// As soon as the variable is there.
    Created,
    /// While this other variable has this value.
    While(Guid, String, u8),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Policy {
    vendor: Guid,
    /// `None` for all of the vendor's. A `#` in it stands for one hexadecimal digit.
    name: Option<String>,
    sizes: (u32, u32),
    needs: u32,
    forbids: u32,
    lock: Lock,
}

#[derive(Default)]
pub(super) struct Policies {
    all: Vec<Policy>,
    locked: bool,
}

fn number(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn short(bytes: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?)))
}

/// A name with its terminator, and nothing behind it.
pub(super) fn name(bytes: &[u8]) -> Option<String> {
    let units = bytes.as_chunks().0.iter().map(|unit| u16::from_le_bytes(*unit)).collect::<Vec<_>>();
    let name = units.strip_suffix(&[0]).filter(|name| bytes.len().is_multiple_of(2) && !name.contains(&0))?;
    String::from_utf16(name).ok()
}

impl Policy {
    fn read(bytes: &[u8]) -> Option<Self> {
        let (size, name_at) = (short(bytes, 4)?, short(bytes, 6)?);
        let entry = bytes.get(..size).filter(|_| number(bytes, 0) == Some(REVISION))?;
        let lock = entry.get(HEADER..name_at)?;
        let lock = match (entry[40], lock) {
            (0, []) => Lock::Open,
            (1, []) => Lock::Now,
            (2, []) => Lock::Created,
            (3, [_, ..]) => Lock::While(lock.get(..16)?.try_into().ok()?, name(lock.get(18..)?)?, lock[16]),
            _ => return None,
        };
        let sizes = (number(entry, 24)?, number(entry, 28)?);
        Some(Self {
            vendor: entry[8..24].try_into().ok()?,
            name: if name_at == size { None } else { Some(name(&entry[name_at..])?) },
            sizes: Some(sizes).filter(|&(least, most)| most > 0 && least <= most)?,
            needs: number(entry, 32)?,
            forbids: number(entry, 36)?,
            lock,
        })
    }

    /// How many digits it leaves open, if it is about this variable. The fewer, the more it counts.
    fn matches(&self, vendor: &Guid, name: &str) -> Option<usize> {
        if self.vendor != *vendor {
            return None;
        }
        let Some(pattern) = &self.name else { return Some(usize::MAX) };
        let fits = |(p, c): (char, char)| p == c && p != '#' || p == '#' && c.is_ascii_hexdigit();
        let good =
            pattern.chars().count() == name.chars().count() && pattern.chars().zip(name.chars()).all(fits);
        good.then(|| pattern.matches('#').count())
    }
}

impl Policies {
    /// No more of them, and from now on they hold.
    pub(super) fn lock(&mut self) {
        self.locked = true;
    }

    pub(super) fn register(&mut self, entry: &[u8]) -> Result<(), Refused> {
        self.add(Policy::read(entry).ok_or(INVALID)?)
    }

    /// Once they hold, nobody changes this one.
    pub(super) fn lock_variable(&mut self, vendor: Guid, name: String) -> Result<(), Refused> {
        let sizes = (0, u32::MAX);
        self.add(Policy { vendor, name: Some(name), sizes, needs: 0, forbids: 0, lock: Lock::Now })
    }

    fn add(&mut self, policy: Policy) -> Result<(), Refused> {
        if self.locked {
            return Err(WRITE_PROTECTED);
        }
        if self.all.iter().any(|other| (other.vendor, &other.name) == (policy.vendor, &policy.name)) {
            return Err(ALREADY);
        }
        if self.all.len() == MOST {
            return Err(NO_ROOM);
        }
        self.all.push(policy);
        Ok(())
    }

    /// Whether a variable may be set like this. `value` looks one up.
    pub(super) fn allow<'a>(
        &self,
        vendor: &Guid,
        name: &str,
        attributes: u32,
        size: usize,
        value: impl Fn(&Guid, &str) -> Option<&'a [u8]>,
    ) -> Result<(), Refused> {
        if !self.locked {
            return Ok(());
        }
        let matching = self.all.iter().filter_map(|policy| Some((policy.matches(vendor, name)?, policy)));
        let Some((_, policy)) = matching.min_by_key(|(open, _)| *open) else { return Ok(()) };
        let locked = match &policy.lock {
            Lock::Open => false,
            Lock::Now => true,
            Lock::Created => value(vendor, name).is_some(),
            Lock::While(vendor, name, locked) => value(vendor, name) == Some(&[*locked]),
        };
        if locked {
            return Err(WRITE_PROTECTED);
        }
        let deletes = size == 0 && attributes & APPEND == 0;
        let fits = (policy.sizes.0 as usize..=policy.sizes.1 as usize).contains(&size)
            && attributes & policy.needs == policy.needs
            && attributes & policy.forbids == 0;
        if deletes || fits { Ok(()) } else { Err(INVALID) }
    }
}
