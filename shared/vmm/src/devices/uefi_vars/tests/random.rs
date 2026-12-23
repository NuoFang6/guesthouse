// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Messages of a guest that tries everything. Each run has the same ones, unless `FUZZ_SEED` picks others. `FUZZ_ROUNDS`
//! runs more of them.

use guesthouse_firmware_store::keys::are_good;

use super::*;

/// Numbers in an order that looks random, from Marsaglia's xorshift64.
pub(crate) struct Random(pub u64);

/// A number out of the environment, or this one.
pub(crate) fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name).map_or(default, |value| value.parse().unwrap())
}

impl Random {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A number below `end`.
    pub(crate) fn below(&mut self, end: usize) -> usize {
        (self.next() % end as u64) as usize
    }

    /// Change a few bytes, numbers or the length.
    pub(crate) fn spoil(&mut self, bytes: &mut Vec<u8>) {
        for _ in 0..self.below(4) {
            let at = self.below(bytes.len().max(1));
            match self.below(8) {
                0 => bytes.truncate(at),
                1 => bytes.extend((0..self.below(40)).map(|_| 0xff)),
                2..=4 => bytes.iter_mut().skip(at).take(1).for_each(|byte| *byte ^= 1 << self.below(8)),
                5 => bytes.iter_mut().skip(at).take(1).for_each(|byte| *byte = self.next() as u8),
                _ => {
                    let edges = [0, 1, 2, 0x7f, 0x80, 0xffff, 0x1_0000, u64::MAX, u64::MAX - 40, 1 << 63];
                    let number = edges[self.below(edges.len())].to_le_bytes();
                    let size = [2, 4, 8][self.below(3)];
                    bytes
                        .iter_mut()
                        .skip(at / 4 * 4)
                        .zip(&number[..size])
                        .for_each(|(byte, new)| *byte = *new);
                }
            }
        }
    }
}

fn set(vendor: Guid, name: &str, attributes: u32, data: &[u8]) -> Vec<u8> {
    let name: Vec<u8> = name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    let sizes = [data.len() as u64, name.len() as u64].map(u64::to_le_bytes).concat();
    [&3u64.to_le_bytes()[..], &[0; 8], &vendor, &sizes, &attributes.to_le_bytes(), &name, data].concat()
}

/// All that a message is made of, the good ones and the bad ones.
fn messages(random: &mut Random) -> (Guid, Vec<u8>) {
    let day = 1 + random.below(28) as u8;
    let (vendor, name) =
        [(GLOBAL, "PK"), (GLOBAL, "KEK"), (SECURITY_DATABASE, "db"), (SECURITY_DATABASE, "dbx")]
            [random.below(4)];
    let holder = [PLATFORM, EXCHANGE, STRANGER, STRANGER][random.below(4)];
    let attributes = KEYS | [0, APPEND][random.below(2)];
    let mut value =
        if holder == STRANGER { key(7) } else { [key(4), key(5), hash(2)][random.below(3)].clone() };
    if holder == STRANGER {
        random.spoil(&mut value);
    }
    let change = signed(vendor, name, attributes, day, &value, holder, random.below(2) == 1);
    let ours = [OURS, GLOBAL, ENABLE, CUSTOM][random.below(4)];
    let names =
        ["a", "b", "BootOrder", "Boot0001", "SecureBootEnable", "CustomMode", "dbDefault", "SecureBoot"];
    let plain = vec![random.below(3) as u8; random.below(40)];
    let kinds = [KEPT, KEPT | APPEND, NON_VOLATILE | BOOT_SERVICE, BOOT_SERVICE, 0, KEYS];
    let mut message = match random.below(12) {
        0..5 => set(vendor, name, attributes, &change),
        5..9 => set(ours, names[random.below(8)], kinds[random.below(6)], &plain),
        // To read one, for the next name, for the room there is, and all else.
        _ => {
            let mut other = set(ours, names[random.below(8)], KEPT, &plain);
            other[0] = random.below(14) as u8;
            other
        }
    };
    let whom = match random.below(40) {
        0 => {
            message = [&b"VCPC"[..], &1u32.to_le_bytes(), &(random.below(7) as u32).to_le_bytes(), &message]
                .concat();
            POLICIES
        }
        1 => END_OF_DXE,
        2 if random.below(10) == 0 => EXIT_BOOT_SERVICES,
        _ => VARIABLES,
    };
    random.spoil(&mut message);
    (whom, message)
}

fn keys(all: &[Variable]) -> Vec<(String, Vec<u8>)> {
    let mut keys: Vec<_> =
        all.iter().filter(|v| v.attributes == KEYS).map(|v| (v.name.clone(), v.data.clone())).collect();
    keys.sort();
    keys
}

/// Whatever the guest sends, nothing ends this process, the file only changes with a change that was accepted, and is
/// always whole. With a platform key only what the right ones have signed gets in, and without one still only keys.
#[test]
fn random_messages_change_only_what_they_may() {
    let seed = setting("FUZZ_SEED", 1);
    for locked in [true, false] {
        let (mut random, mut accepted, mut keys_changed) = (Random(seed), 0, 0);
        for round in 0..setting("FUZZ_ROUNDS", 40) {
            let file = if locked { with_keys() } else { super::file(&[]) };
            let guest = Guest::new(file.clone());
            let mut before = file.0.lock().unwrap().clone();
            let mut last = keys(&Store::open(before.clone()).unwrap().variables().unwrap());
            for turn in 0..300 {
                if turn == 150 {
                    guest.vars.reset();
                    guest.set_up();
                }
                let (whom, message) = messages(&mut random);
                let (status, answer) = guest.send(whom, &message);
                let after = file.0.lock().unwrap().clone();
                if after == before {
                    continue;
                }
                let at = format!("{seed}, {round}, {turn}");
                let done = status == 0 && whom == VARIABLES && answer.get(8..16) == Some(&[0; 8]);
                assert!(done && message[..8] == 3u64.to_le_bytes(), "{at}");
                let all = Store::open(after.clone()).unwrap().variables().unwrap();
                for host_s in [(ENABLE, "SecureBootEnable"), (CUSTOM, "CustomMode"), (GLOBAL, "dbDefault")] {
                    assert!(!all.iter().any(|variable| (variable.vendor, &*variable.name) == host_s), "{at}");
                }
                let now = keys(&all);
                assert!(now.iter().all(|(name, value)| are_good(value, name == "PK")), "{at}");
                if locked {
                    assert_eq!(now.len(), 4, "{at}: a key is gone");
                    let strange = now.iter().any(|(_, value)| value.windows(50).any(|part| part == [7; 50]));
                    assert!(!strange, "{at}: a stranger's key");
                }
                keys_changed += usize::from(now != last);
                (before, last, accepted) = (after, now, accepted + 1);
            }
        }
        // They would be worth nothing if none was good.
        assert!(accepted > 300 && keys_changed > 40, "{seed}: {accepted}, {keys_changed}");
    }
}
