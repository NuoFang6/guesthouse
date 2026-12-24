//! What tells a machine from every other on this PC, those that are gone included: a number made at random
//! and kept in the machine's record. Windows lets the program that runs a machine at files by this
//! number, so a machine that gets another's would get at its files too.
//!
//! Nothing that Hyper-V has does for that. It knows a machine by an ID made from the machine's name, which a
//! new machine may have after it, and gives each run another ID besides. A network card's address stays, but a
//! copy has the same one.
//!
//! The record goes wherever the disk does, so it also says which disk the number was made for. At another
//! disk it's a copy's, which gets a number of its own.

use crate::record::Record;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::fmt;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct MachineId(pub u128);

impl fmt::Display for MachineId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

impl fmt::Debug for MachineId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MachineId({self})")
    }
}

/// As text, as many programs read a number in JSON with less than 128 bits.
impl Serialize for MachineId {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for MachineId {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let text = String::deserialize(from)?;
        let digits = text.len() == 32 && text.bytes().all(|digit| digit.is_ascii_hexdigit());
        let number = u128::from_str_radix(&text, 16).ok().filter(|_| digits);
        number.map(Self).ok_or_else(|| de::Error::custom("a machine's id is 32 hexadecimal digits"))
    }
}

/// A machine's id, and the disk it was made for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    id: MachineId,
    disk: String,
}

impl Identity {
    pub(crate) fn new(id: MachineId, disk: &Path) -> Self {
        Self { id, disk: full(disk).to_string_lossy().into_owned() }
    }

    fn is_for(&self, disk: &Path) -> bool {
        same_path(Path::new(&self.disk), &full(disk))
    }
}

impl Record {
    /// The id of the machine whose disk is `disk`, if this record of it has one that isn't another's.
    pub fn id(&self, disk: &Path) -> Option<MachineId> {
        self.identity.as_ref().filter(|identity| identity.is_for(disk)).map(|identity| identity.id)
    }

    /// The same, and if it has none, `new` makes one, which it has from then on. It's to be saved before
    /// the id is used.
    pub fn identify(
        &mut self,
        disk: &Path,
        new: impl FnOnce() -> Result<MachineId, String>,
    ) -> Result<MachineId, String> {
        if let Some(id) = self.id(disk) {
            return Ok(id);
        }
        let id = new()?;
        self.identity = Some(Identity::new(id, disk));
        Ok(id)
    }

    /// Says that the machine's disk is at `new` now, so the id goes on being the machine's there. True if it
    /// was `old`'s, and the record has changed.
    pub(crate) fn has_moved(&mut self, old: &Path, new: &Path) -> bool {
        let id = self.id(old);
        if let Some(id) = id {
            self.identity = Some(Identity::new(id, new));
        }
        id.is_some()
    }
}

/// `disk` from its drive on, however it was named.
fn full(disk: &Path) -> PathBuf {
    std::path::absolute(disk).unwrap_or_else(|_| disk.to_owned())
}

/// Whether two paths are the same file as Windows names them: the same whatever their case, and with
/// or without the `\\?\` Windows puts before a path it has resolved.
pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    let plain = |path: &Path| {
        let text = path.to_string_lossy().to_lowercase().replace('/', "\\");
        text.strip_prefix(r"\\?\").map(str::to_owned).unwrap_or(text)
    };
    plain(a) == plain(b)
}

#[cfg(test)]
pub(crate) mod tests;
