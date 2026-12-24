//! What a copy of a machine has of its own. All else goes along as it is: the disk with its snapshots, the
//! firmware's settings and the TPM's state, in which Windows may keep the key to its disk. What two machines
//! can't both have is new: the number their files are let at by, the network card's address, and a
//! number that says the machine is a copy. By that a Linux guest gives itself what its installer made
//! for the original, and a Windows guest is given a list of paired devices of its own.

use crate::identity::{Identity, MachineId};
use crate::record::Record;
use std::path::Path;

/// How many random bytes [`Own::from_random`] takes.
pub const RANDOM: usize = 35;
/// Microsoft's prefix for the cards of its virtual machines, as every machine's here begins.
const CARDS: &str = "00-15-5D";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Own {
    /// What tells the machine from every other on this PC.
    id: MachineId,
    /// What tells its guest that it's a copy's. It isn't `id`, as that is nothing for a guest to know.
    guest: MachineId,
    /// Its network card's address.
    pub mac: String,
}

impl Own {
    pub fn from_random(bytes: &[u8; RANDOM]) -> Self {
        let number = |at: usize| {
            MachineId(u128::from_le_bytes(bytes[at..at + 16].try_into().expect("sixteen bytes were taken")))
        };
        let [a, b, c] = [bytes[32], bytes[33], bytes[34]];
        Self { id: number(0), guest: number(16), mac: format!("{CARDS}-{a:02X}-{b:02X}-{c:02X}") }
    }

    /// Makes `record`, the original's or one of its snapshots', the copy's, whose disk is `disk`. What the
    /// original never got the copy gets as any machine does. An id also says that the machine has run on
    /// Guesthouse's own VMM, so one that hasn't is given none.
    pub(crate) fn give(&self, record: &mut Record, disk: &Path) {
        if record.identity.is_some() {
            record.identity = Some(Identity::new(self.id, disk));
        }
        if record.mac.is_some() {
            record.mac = Some(self.mac.clone());
        }
        record.copy = Some(self.guest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own() -> Own {
        let mut bytes = [0; RANDOM];
        (bytes[0], bytes[16]) = (7, 9);
        bytes[32..].copy_from_slice(&[0x0A, 0xB6, 0x07]);
        Own::from_random(&bytes)
    }

    #[test]
    fn a_copy_has_an_id_and_an_address_of_its_own_where_the_original_had_them() {
        let (old, new) = (Path::new("/vms/a/a.vhdx"), Path::new("/vms/b/b.vhdx"));
        let mut record =
            Record { installed: true, mac: Some("00-15-5D-00-00-01".into()), ..Record::default() };
        record.identify(old, || Ok(MachineId(1))).unwrap();
        own().give(&mut record, new);
        assert_eq!((record.id(new), record.id(old)), (Some(MachineId(7)), None));
        assert_eq!(record.mac.as_deref(), Some("00-15-5D-0A-B6-07"));
        assert_eq!(record.copy, Some(MachineId(9)));

        // One that never ran on the own VMM doesn't look as if it had, and lost what it has there.
        let mut record = Record { installed: true, ..Record::default() };
        own().give(&mut record, new);
        assert_eq!((record.identity, record.mac, record.copy), (None, None, Some(MachineId(9))));
    }
}
