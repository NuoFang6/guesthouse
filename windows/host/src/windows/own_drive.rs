//! Whether a drive of Windows' is the one that Guesthouse's own target serves. Windows gives a number
//! for it, but a number may be another drive's a moment later, and the host has real drives. So what is
//! set offline or online, or given to a machine, is asked first for what no other drive can say: that
//! it's on iSCSI, the serial number and identifier made for this run, and its exact size.

use guesthouse_hcs::host_drive::{HostDrive, Says};

/// How many drives are looked at for one that says the same.
const MOST_DRIVES: u32 = 64;

/// What our target says of the drive that it serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnDrive {
    pub serial: String,
    /// `guesthouse_iscsi_target::naa` of the target's `id`.
    pub naa: [u8; 8],
    pub bytes: u64,
}

/// The host's drives by their numbers, or a stand-in for them.
pub trait Drives {
    type Drive: Drive;
    /// The drive with this number now, open only to be asked.
    fn to_ask(&self, number: u32) -> Result<Option<Self::Drive>, String>;
    /// The same, open to be set offline or online.
    fn to_set(&self, number: u32) -> Result<Option<Self::Drive>, String>;
}

/// An open drive, which stays the same one whatever becomes of its number.
pub trait Drive {
    fn says(&self) -> Result<Says, String>;
    fn set_offline(&self, offline: bool) -> Result<(), String>;
}

/// Windows' own.
pub struct HostDrives;

impl Drives for HostDrives {
    type Drive = HostDrive;

    fn to_ask(&self, number: u32) -> Result<Option<HostDrive>, String> {
        HostDrive::to_ask(number).map_err(|error| error.to_string())
    }

    fn to_set(&self, number: u32) -> Result<Option<HostDrive>, String> {
        HostDrive::to_set(number).map_err(|error| error.to_string())
    }
}

impl Drive for HostDrive {
    fn says(&self) -> Result<Says, String> {
        HostDrive::says(self).map_err(|error| error.to_string())
    }

    fn set_offline(&self, offline: bool) -> Result<(), String> {
        HostDrive::set_offline(self, offline).map_err(|error| error.to_string())
    }
}

impl OwnDrive {
    /// Refuses drive `number` unless it's this one and no other drive says the same of itself. This
    /// only asks. It holds for now: whoever gives the number to somebody asks again right before.
    pub fn check(&self, drives: &impl Drives, number: u32) -> Result<(), String> {
        let drive = drives.to_ask(number)?.ok_or_else(|| gone(number))?;
        self.is(number, &drive)?;
        let same = (0..MOST_DRIVES).filter(|other| *other != number).find(|other| {
            // One that can't be asked doesn't say the same.
            let says = drives.to_ask(*other).ok().flatten().and_then(|drive| drive.says().ok());
            says.is_some_and(|says| self.differences(&says).is_empty())
        });
        match same {
            Some(other) => Err(format!(
                "Drives {number} and {other} say the same of themselves, so it isn't certain which one \
                 Guesthouse serves."
            )),
            None => Ok(()),
        }
    }

    /// Sets drive `number` offline, or online again, if it's this one. The drive is asked once more
    /// through the same handle that it's set with, so it can't be another one by then.
    pub fn set_offline(&self, drives: &impl Drives, number: u32, offline: bool) -> Result<(), String> {
        self.check(drives, number)?;
        let drive = drives.to_set(number)?.ok_or_else(|| gone(number))?;
        self.is(number, &drive)?;
        drive.set_offline(offline)
    }

    fn is(&self, number: u32, drive: &impl Drive) -> Result<(), String> {
        let differences = self.differences(&drive.says()?);
        if differences.is_empty() {
            return Ok(());
        }
        Err(format!("Drive {number} isn't the one that Guesthouse serves: {}.", differences.join(", ")))
    }

    /// What `says` has that this drive wouldn't say. Either of the serial number and the identifier
    /// may be missing, as Windows doesn't promise them, but not both, and neither may be wrong.
    fn differences(&self, says: &Says) -> Vec<String> {
        let mut found = Vec::new();
        if !says.iscsi {
            found.push("it isn't on iSCSI".to_owned());
        }
        if says.serial.is_empty() && says.naa.is_empty() {
            found.push("it has no serial number and no identifier".to_owned());
        }
        if !says.serial.is_empty() && says.serial != self.serial {
            found.push(format!("its serial number is {:?} and not {:?}", says.serial, self.serial));
        }
        if !says.naa.is_empty() && !says.naa.iter().any(|name| name[..] == self.naa) {
            let found_names: Vec<String> = says.naa.iter().map(|name| hex(name)).collect();
            found.push(format!("its identifier is {} and not {}", found_names.join(" and "), hex(&self.naa)));
        }
        if says.bytes != self.bytes {
            found.push(format!("it has {} bytes and not {}", says.bytes, self.bytes));
        }
        found
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn gone(number: u32) -> String {
    format!("Windows has no drive {number} any more.")
}

#[cfg(test)]
mod tests;
