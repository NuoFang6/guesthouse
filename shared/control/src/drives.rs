//! This PC's own drives and partitions, and which of them a machine starts from. Windows' number for
//! a drive can be another drive's after a restart or once one is plugged in, so a machine keeps what
//! tells its drive apart, and it's found by that each time.

use serde::{Deserialize, Serialize};

/// Some of the partitions of one of this PC's drives, which a Linux machine starts from in place of
/// a disk of its own. The drive's other partitions stay this PC's.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DriveSource {
    /// Windows' numbers for them when they were chosen. [`DriveSource::here`] has those of now.
    pub drive: u32,
    pub partitions: Vec<u32>,
    /// What tells them from any other. A machine from before this has none, and starts once the
    /// person has confirmed its drive (`Request::ConfirmDrive`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<DriveIdentity>,
}

/// What tells a drive and its chosen partitions from any other.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DriveIdentity {
    /// Its maker and model, only to be shown.
    pub name: String,
    pub serial: String,
    pub size: u64,
    /// Its partition table's own GUID.
    pub guid: String,
    /// The chosen partitions, in the order of `DriveSource::partitions`.
    pub partitions: Vec<PartitionIdentity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PartitionIdentity {
    pub guid: String,
    /// Where it starts on the drive, in bytes.
    pub start: u64,
    pub size: u64,
}

/// One of this PC's GPT drives, as `Drives` lists them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostDrive {
    pub number: u32,
    pub name: String,
    pub size: u64,
    pub partitions: Vec<HostPartition>,
    /// Whether Windows runs from it: none of its partitions can be given to a machine, as its EFI
    /// partition is the one this PC boots from.
    #[serde(default)]
    pub windows: bool,
    #[serde(default)]
    pub serial: String,
    /// Its partition table's own GUID.
    #[serde(default)]
    pub guid: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostPartition {
    pub number: u32,
    pub size: u64,
    /// What its GPT type says it is, in words: "EFI system", "Linux root", "Windows data" and so on.
    pub kind: String,
    /// Its GPT name, which may be empty.
    pub name: String,
    /// Where Windows has it mounted. A mounted partition can't be given to a machine.
    pub mounted: Vec<String>,
    #[serde(default)]
    pub guid: String,
    /// Where it starts on the drive, in bytes.
    #[serde(default)]
    pub start: u64,
}

impl HostDrive {
    /// Its partitions with these numbers as a machine's choice, if it has them all.
    pub fn source(&self, partitions: &[u32]) -> Option<DriveSource> {
        let chosen = partitions
            .iter()
            .map(|number| self.partitions.iter().find(|part| part.number == *number))
            .map(|part| part.map(|part| (part.guid.clone(), part.start, part.size)))
            .map(|part| part.map(|(guid, start, size)| PartitionIdentity { guid, start, size }))
            .collect::<Option<Vec<_>>>()?;
        Some(DriveSource {
            drive: self.number,
            partitions: partitions.to_vec(),
            identity: Some(DriveIdentity {
                name: self.name.clone(),
                serial: self.serial.clone(),
                size: self.size,
                guid: self.guid.clone(),
                partitions: chosen,
            }),
        })
    }

    fn words(&self) -> String {
        drive_words(&self.name, self.size)
    }
}

impl DriveIdentity {
    /// Its name and size, for the person.
    pub fn words(&self) -> String {
        drive_words(&self.name, self.size)
    }

    /// Whether `drive` is this one, whatever is on it now.
    pub fn same_drive(&self, drive: &HostDrive) -> bool {
        self.guid == drive.guid && self.serial == drive.serial
    }

    /// The numbers that the partitions have on `drive`, or what `drive` has that this one doesn't.
    /// `numbers` are those they had, for the words.
    fn numbers_on(&self, drive: &HostDrive, numbers: &[u32]) -> Result<Vec<u32>, Vec<String>> {
        let mut differs = Vec::new();
        if self.guid.is_empty() || self.guid != drive.guid {
            differs.push("its partition table is another one".to_owned());
        }
        if self.serial != drive.serial {
            differs.push("it has another serial number".to_owned());
        }
        if self.size != drive.size {
            differs.push("it has another size".to_owned());
        }
        if self.partitions.is_empty() || self.partitions.len() != numbers.len() {
            differs.push("the machine's settings don't say which partitions".to_owned());
        }
        let mut found = Vec::new();
        for (part, number) in self.partitions.iter().zip(numbers) {
            let mut same = drive.partitions.iter().filter(|other| other.guid == part.guid);
            match (same.next(), same.next()) {
                (Some(one), None) if one.start == part.start && one.size == part.size => {
                    found.push(one.number)
                }
                (Some(_), None) => {
                    differs.push(format!("partition {number} has another place or size on it"))
                }
                (Some(_), Some(_)) => {
                    differs.push(format!("two partitions on it say that they are partition {number}"))
                }
                (None, _) => differs.push(format!("partition {number} isn't on it")),
            }
        }
        if differs.is_empty() { Ok(found) } else { Err(differs) }
    }
}

impl DriveSource {
    /// Partitions by Windows' numbers alone, as they were kept once. Nothing starts from these.
    pub fn numbered(drive: u32, partitions: &[u32]) -> Self {
        DriveSource { drive, partitions: partitions.to_vec(), identity: None }
    }

    /// The same with only `partitions` of them.
    pub fn only(&self, partitions: &[u32]) -> Self {
        let kept = |at: &usize| partitions.contains(&self.partitions[*at]);
        let at: Vec<usize> = (0..self.partitions.len()).filter(kept).collect();
        DriveSource {
            drive: self.drive,
            partitions: at.iter().map(|at| self.partitions[*at]).collect(),
            identity: self.identity.as_ref().map(|known| DriveIdentity {
                partitions: at.iter().filter_map(|at| known.partitions.get(*at).cloned()).collect(),
                ..known.clone()
            }),
        }
    }

    /// The same partitions with the numbers they have now, among this PC's `drives`: the one drive on
    /// which everything fits. Otherwise what was expected and what is there, for the person.
    pub fn here(&self, drives: &[HostDrive]) -> Result<DriveSource, String> {
        let numbered = drives.iter().find(|drive| drive.number == self.drive);
        let now = |drive: Option<&HostDrive>| match drive {
            Some(drive) => format!("Drive {} is {} now", drive.number, drive.words()),
            None => format!("There is no drive {} with a GPT now", self.drive),
        };
        let Some(known) = &self.identity else {
            return Err(format!(
                "Only the number of its drive was kept, {}, and Windows can give that to another drive. {}. \
                 Confirm the drive in the app, on the machine's Storage page.",
                self.drive,
                now(numbered)
            ));
        };
        if let Some(alike) = self.alike(drives) {
            return Err(alike);
        }
        let fitting =
            |drive: &HostDrive| Some((drive.number, known.numbers_on(drive, &self.partitions).ok()?));
        if let Some((drive, partitions)) = drives.iter().find_map(fitting) {
            return Ok(DriveSource { drive, partitions, identity: self.identity.clone() });
        }
        let nearest = drives.iter().find(|drive| known.same_drive(drive)).or(numbered);
        let why = nearest.and_then(|drive| known.numbers_on(drive, &self.partitions).err());
        Err(format!(
            "It starts from {} of {}, which isn't there as it was. {}{}. Nothing on it was touched. If you \
             changed that drive yourself, confirm it in the app, on the machine's Storage page.",
            partition_words(&self.partitions),
            known.words(),
            now(nearest),
            why.map(|why| format!(": {}", why.join(", "))).unwrap_or_default()
        ))
    }

    /// What to say if two of this PC's `drives` fit alike, as one and its copy do: then no one can tell
    /// which of them is meant.
    pub fn alike(&self, drives: &[HostDrive]) -> Option<String> {
        let known = self.identity.as_ref()?;
        let mut fitting = drives.iter().filter(|drive| known.numbers_on(drive, &self.partitions).is_ok());
        let (one, other) = (fitting.next()?.number, fitting.next()?.number);
        Some(format!(
            "Drives {one} and {other} both say that they are {}, with the same serial number and partitions, \
             so it isn't certain which one is meant. Take one of them out.",
            known.words()
        ))
    }

    /// The partitions on this PC's `drives` that the person is asked about when these have to be
    /// confirmed: on the same drive if it's there, and else on the one that has its number.
    pub fn to_confirm(&self, drives: &[HostDrive]) -> Option<DriveSource> {
        let same = self.identity.as_ref().and_then(|known| {
            let drive = drives.iter().find(|drive| known.same_drive(drive))?;
            let number = |guid: &str| drive.partitions.iter().find(|part| part.guid == guid);
            let numbers: Option<Vec<u32>> =
                known.partitions.iter().map(|part| number(&part.guid).map(|part| part.number)).collect();
            drive.source(&numbers.unwrap_or_else(|| self.partitions.clone()))
        });
        same.or_else(|| drives.iter().find(|drive| drive.number == self.drive)?.source(&self.partitions))
    }

    /// Whether these are the same partitions of the same drive, wherever and however large they are now.
    /// With only numbers known of one, it isn't certain, so they aren't.
    pub fn same_partitions(&self, other: &DriveSource) -> bool {
        let (Some(one), Some(two)) = (&self.identity, &other.identity) else { return false };
        let guids = |known: &DriveIdentity| {
            let mut guids: Vec<String> = known.partitions.iter().map(|part| part.guid.clone()).collect();
            guids.sort_unstable();
            guids
        };
        one.serial == two.serial && one.guid == two.guid && guids(one) == guids(two)
    }

    /// Whether a partition is in both. With only numbers known of one, the numbers decide.
    pub fn overlaps(&self, other: &DriveSource) -> bool {
        match (&self.identity, &other.identity) {
            (Some(one), Some(two)) => {
                one.serial == two.serial
                    && one
                        .partitions
                        .iter()
                        .any(|part| two.partitions.iter().any(|two| two.guid == part.guid))
            }
            _ => {
                self.drive == other.drive
                    && self.partitions.iter().any(|part| other.partitions.contains(part))
            }
        }
    }

    /// Which partitions of which drive, for the person.
    pub fn words(&self) -> String {
        let parts = partition_words(&self.partitions);
        match &self.identity {
            Some(known) => format!("{parts} of {}", known.words()),
            None => format!("{parts} of drive {}", self.drive),
        }
    }
}

fn partition_words(numbers: &[u32]) -> String {
    let numbers: Vec<String> = numbers.iter().map(u32::to_string).collect();
    format!("partition{} {}", if numbers.len() == 1 { "" } else { "s" }, numbers.join(", "))
}

/// A drive's name with its size as its maker says it, in powers of ten.
fn drive_words(name: &str, size: u64) -> String {
    let gb = size as f64 / 1e9;
    if gb >= 1000.0 { format!("{name} ({:.1} TB)", gb / 1000.0) } else { format!("{name} ({gb:.0} GB)") }
}

#[cfg(test)]
mod tests;
