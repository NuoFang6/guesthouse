// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::change::Medium;
use super::keys::{self, CERTIFICATE, GUESTHOUSE, Keys, MICROSOFT, SHA256, Signed, append, are_good, lists};
use super::*;

const SIZE: usize = 0x8_4000;
const LIVE: usize = 0x4_0000;

fn store() -> Store {
    Store::open(empty(SIZE, LIVE)).unwrap()
}

fn plain(name: &str, data: &[u8]) -> Variable {
    Variable {
        vendor: GLOBAL,
        name: name.into(),
        attributes: NON_VOLATILE | BOOT_SERVICE | RUNTIME,
        time: Time::default(),
        data: data.into(),
    }
}

fn certificate(size: u16, fill: u8) -> Vec<u8> {
    let mut der = vec![fill; usize::from(size) + 4];
    der[..2].copy_from_slice(&[0x30, 0x82]);
    der[2..4].copy_from_slice(&size.to_be_bytes());
    der
}

/// A signed change to a list of hashes, with a signature of `signature` bytes.
fn revocations(signature: usize, hashes: &[u8]) -> Vec<u8> {
    let mut update = Time::day(2025, 6, 11).0.to_vec();
    update.extend((24 + signature as u32).to_le_bytes());
    update.extend([0x00, 0x02, 0xf1, 0x0e]);
    update.extend([
        0x9d, 0xd2, 0xaf, 0x4a, 0xdf, 0x68, 0xee, 0x49, 0x8a, 0xa9, 0x34, 0x7d, 0x37, 0x56, 0x65, 0xa7,
    ]);
    update.resize(update.len() + signature, 0x77);
    update.extend(SHA256);
    update.extend([28 + 48 * hashes.len() as u32, 0, 48].iter().flat_map(|n| n.to_le_bytes()));
    for hash in hashes {
        update.extend(MICROSOFT);
        update.extend([*hash; 32]);
    }
    update
}

fn keys() -> Keys {
    Keys {
        platform: certificate(700, 1),
        exchange: vec![certificate(1500, 2), certificate(1400, 3)],
        allowed: vec![certificate(1501, 4)],
        revoked: Some(revocations(33, &[7, 8, 9])),
    }
}

#[test]
fn an_empty_store_is_what_edk2_makes() {
    // The header of the 4 MiB image in EDK2's OvmfPkg/Include/Fdf/VarStore.fdf.inc.
    let file = empty(SIZE, LIVE);
    assert_eq!(file[32..40], [0x00, 0x40, 0x08, 0, 0, 0, 0, 0]);
    assert_eq!(
        file[44..64],
        [0xff, 0xfe, 4, 0, 0x48, 0, 0xaf, 0xb8, 0, 0, 0, 2, 0x84, 0, 0, 0, 0, 0x10, 0, 0]
    );
    assert_eq!(file[88..100], [0xb8, 0xff, 3, 0, 0x5a, 0xfe, 0, 0, 0, 0, 0, 0]);
    assert!(store().variables().unwrap().is_empty());
}

#[test]
fn a_variable_is_where_the_firmware_looks_for_it() {
    let mut store = store();
    let first = Variable { time: Time::day(2026, 11, 17), ..plain("Ab", &[1, 2, 3]) };
    store.add(&first).unwrap();
    store.add(&plain("B", &[4])).unwrap();
    assert_eq!(store.variables().unwrap(), [first.clone(), plain("B", &[4])]);
    assert_eq!(store.add(&first).unwrap_err(), "Ab is there already");
    let file = store.into_file();
    #[rustfmt::skip]
    let expected = [
        0xaa, 0x55, 0x3f, 0, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0xea, 0x07, 11, 17, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 6, 0, 0, 0, 3, 0, 0, 0,
        0x61, 0xdf, 0xe4, 0x8b, 0xca, 0x93, 0xd2, 0x11, 0xaa, 0x0d, 0x00, 0xe0, 0x98, 0x03, 0x2b, 0x8c,
        b'A', 0, b'b', 0, 0, 0, 1, 2, 3, 0xff, 0xff, 0xff,
    ];
    assert_eq!(file[100..100 + expected.len()], expected);
    // The next one begins at a multiple of four.
    assert_eq!(file[100 + expected.len()..][..3], [0xaa, 0x55, 0x3f]);
}

#[test]
fn deleted_variables_are_not_shown_and_one_being_replaced_is() {
    let mut store = store();
    for name in ["a", "b", "c"] {
        store.add(&plain(name, &[1])).unwrap();
    }
    let mut file = store.into_file();
    file[100 + 2] &= 0xfd;
    file[100 + 68 + 2] &= 0xfe;
    let names = |file: &[u8]| -> Vec<String> {
        Store::open(file.into()).unwrap().variables().unwrap().into_iter().map(|v| v.name).collect()
    };
    assert_eq!(names(&file), ["b", "c"]);
}

#[test]
fn a_store_takes_what_fits_and_no_damaged_one_is_read() {
    let mut store = store();
    assert!(store.add(&plain("none", &[])).is_err());
    assert!(store.add(&plain("large", &[0; MOST_BYTES])).is_err());
    let fits = MOST_BYTES - VARIABLE_HEADER - 4;
    let added =
        (b'a'..=b'z').take_while(|&n| store.add(&plain(&char::from(n).to_string(), &vec![1; fits])).is_ok());
    assert_eq!(added.count(), (LIVE - 100) / MOST_BYTES);

    let good = store.into_file();
    // One byte of each: volume mark, checksum, store format, health.
    for at in [40, 50, 72, 92, 93] {
        let mut bad = good.clone();
        bad[at] ^= 1;
        assert!(Store::open(bad).is_err(), "{at}");
    }
    assert!(Store::open(good[..SIZE - 1].into()).is_err());
    assert!(Store::open(Vec::new()).is_err());
    let mut bad = good;
    bad[100 + 40..100 + 44].fill(0xf0);
    assert_eq!(Store::open(bad).unwrap().variables().unwrap_err(), "the variable at 0x64 is damaged");
}

#[test]
fn keys_are_enrolled_with_their_owners_and_the_platform_key_last() {
    let mut store = store();
    let time = Time::day(2026, 11, 17);
    keys().enroll(&mut store, time).unwrap();
    let all = store.variables().unwrap();
    let names: Vec<_> = all.iter().map(|v| (v.name.as_str(), v.vendor, v.attributes, v.time)).collect();
    let of_revocations = Time::day(2025, 6, 11);
    assert_eq!(
        names,
        [
            ("dbx", SECURITY_DATABASE, 0x27, of_revocations),
            ("db", SECURITY_DATABASE, 0x27, time),
            ("KEK", GLOBAL, 0x27, time),
            ("PK", GLOBAL, 0x27, time),
        ]
    );
    let entries = |at: usize| -> Vec<_> {
        lists(&all[at].data).unwrap().into_iter().map(|list| (list.kind, list.entries)).collect()
    };
    let hashes = [7, 8, 9].map(|n| (MICROSOFT, vec![n; 32])).to_vec();
    assert_eq!(entries(0), [(SHA256, hashes)]);
    assert_eq!(entries(1), [(CERTIFICATE, vec![(MICROSOFT, certificate(1501, 4))])]);
    assert_eq!(
        entries(2),
        [
            (CERTIFICATE, vec![(MICROSOFT, certificate(1500, 2))]),
            (CERTIFICATE, vec![(MICROSOFT, certificate(1400, 3))]),
        ]
    );
    assert_eq!(entries(3), [(CERTIFICATE, vec![(keys::GUESTHOUSE, certificate(700, 1))])]);
}

#[test]
fn what_is_no_key_is_refused() {
    let refused = |change: fn(&mut Keys)| {
        let mut keys = keys();
        change(&mut keys);
        keys.enroll(&mut store(), Time::default()).unwrap_err()
    };
    let der = "a certificate has to be X.509 in DER";
    assert_eq!(refused(|keys| keys.platform.clear()), der);
    assert_eq!(refused(|keys| keys.platform = b"-----BEGIN CERTIFICATE-----".into()), der);
    assert_eq!(refused(|keys| keys.allowed[0].push(0)), der);
    assert!(refused(|keys| keys.allowed.clear()).starts_with("without a key exchange key"));
    let signed = "the revocations have to be a signed update, as DBXUpdate.bin is";
    // The lists alone, without what comes before them in the file.
    assert_eq!(refused(|keys| keys.revoked = Some(revocations(0, &[1])[40..].into())), signed);
    assert_eq!(refused(|keys| keys.revoked = Some(Vec::new())), signed);
    assert_eq!(refused(|keys| keys.revoked = Some(revocations(8, &[]))), "the revocations name no program");
    assert_eq!(refused(|keys| keys.revoked.as_mut().unwrap().truncate(100)), "a list of keys is damaged");
}

/// A disk with a cache: what was written since the last sync reaches it in any part, or not at all.
struct Disk {
    file: Vec<u8>,
    /// Whether each write is lost that came after the last sync.
    waiting: Vec<(usize, Vec<u8>)>,
    /// The power goes after this many writes and syncs.
    left: usize,
}

impl Disk {
    fn step(&mut self) -> std::io::Result<()> {
        self.left = self.left.checked_sub(1).ok_or(std::io::ErrorKind::TimedOut)?;
        Ok(())
    }

    /// What is on it after the power cut, if of the last writes only the sectors `reached` says did.
    fn after(mut self, reached: impl Fn(usize) -> bool) -> Vec<u8> {
        for (at, bytes) in self.waiting {
            for (place, byte) in (at..).zip(bytes).filter(|(place, _)| reached(place / 512)) {
                self.file[place] = byte;
            }
        }
        self.file
    }
}

impl Medium for Disk {
    fn write(&mut self, at: usize, bytes: &[u8]) -> std::io::Result<()> {
        self.waiting.push((at, bytes.into()));
        self.step()
    }

    fn sync(&mut self) -> std::io::Result<()> {
        self.step()?;
        for (at, bytes) in self.waiting.drain(..) {
            self.file[at..at + bytes.len()].copy_from_slice(&bytes);
        }
        Ok(())
    }
}

/// Cut the power at each moment of a change, with every other sector lost, or the other ones, or all or none.
fn cut_everywhere(before: &[Variable], changed: &Variable, after: &[Variable]) {
    let mut start = store();
    for variable in before {
        start.add(variable).unwrap();
    }
    let start = start.into_file();
    let sorted = |mut all: Vec<Variable>| {
        all.sort_by(|a, b| a.name.cmp(&b.name));
        all
    };
    let (before, after) = (sorted(before.into()), sorted(after.into()));
    let mut seen = [false; 2];
    for left in 0.. {
        let mut ended = false;
        for reached in [|_| true, |_| false, |n| n % 2 == 0, |n| n % 2 == 1, |n| n % 5 < 2] {
            let mut disk = Disk { file: start.clone(), waiting: Vec::new(), left };
            let mut store = Store::open(start.clone()).unwrap();
            ended = match changed.data.as_slice() {
                [] => store.delete(changed.vendor, &changed.name, &mut disk).is_ok(),
                _ => store.put(changed, &mut disk).is_ok_and(|fits| fits),
            };
            let mut disk = Disk { file: disk.after(reached), waiting: Vec::new(), left: usize::MAX };
            let mut store = Store::open(disk.file.clone()).unwrap();
            store.recover(&mut disk).unwrap();
            let there = sorted(store.variables().unwrap());
            assert!(there == before || there == after, "after {left} steps");
            assert!(!ended || there == after, "a change that has ended is gone");
            seen[usize::from(there == after)] = true;
            // The next change finds a good store too.
            let next = plain("next", &[1; 3000]);
            assert!(store.put(&next, &mut disk).unwrap());
            let stored = Store::open(disk.after(|_| true)).unwrap().variables().unwrap();
            assert_eq!(stored, store.variables().unwrap());
            assert_eq!(stored.len(), there.len() + 1);
        }
        if ended {
            break;
        }
    }
    assert_eq!(seen, [true; 2]);
}

#[test]
fn a_power_cut_leaves_the_old_value_or_the_new_one() {
    let (a, b) = (plain("a", &[1; 5000]), plain("b", &[2; 700]));
    // The new value could itself pass for variables.
    let fake = change::record(&plain("fake", &[9; 9])).repeat(90);
    let new = plain("a", &fake);
    cut_everywhere(&[a.clone(), b.clone()], &new, &[new.clone(), b.clone()]);
    cut_everywhere(std::slice::from_ref(&b), &new, &[new.clone(), b.clone()]);
    cut_everywhere(&[a.clone(), b.clone()], &plain("a", &[]), &[b]);
}

#[test]
fn a_damaged_store_is_refused_and_stays_as_it_is() {
    let mut store = store();
    keys().enroll(&mut store, Time::day(2026, 11, 17)).unwrap();
    let good = store.into_file();
    let ends: Vec<_> = {
        let store = Store::open(good.clone()).unwrap();
        let places = store.places_of_all().unwrap();
        places.0.iter().map(|(at, _)| *at).chain([places.1]).collect()
    };
    let refused = |file: Vec<u8>, what: &str| {
        let mut disk = Disk { file: file.clone(), waiting: Vec::new(), left: usize::MAX };
        let mut store = Store::open(file.clone()).unwrap();
        let why = store.recover(&mut disk).expect_err(what).to_string();
        assert!(why.contains("0x"), "{why}");
        assert_eq!(why, store.variables().unwrap_err());
        assert!(store.put(&plain("a", &[1]), &mut disk).is_err());
        assert!(disk.waiting.is_empty() && disk.after(|_| true) == file, "{what}");
    };
    // A whole new store that waits for its place counts, and is looked at as well.
    let mut copied = good.clone();
    copied.copy_within(..LIVE, SIZE / 2);
    copied[SIZE / 2 + ends[1]] ^= 1;
    let mut disk = Disk { file: copied.clone(), waiting: Vec::new(), left: usize::MAX };
    assert!(Store::open(copied.clone()).unwrap().recover(&mut disk).is_err());
    assert!(disk.after(|_| true) == copied);
    for &at in &ends {
        // Each bit of its mark, or of what is empty behind all.
        for bit in 0..16 {
            let mut bad = good.clone();
            bad[at + bit / 8] ^= 1 << (bit % 8);
            refused(bad, &format!("0x{at:x}, bit {bit}"));
        }
    }
    for &at in &ends[..ends.len() - 1] {
        // A state no step of a change leaves, a name without its end, and sizes that lead into another variable.
        for (place, bit) in [(STATE, 2), (STATE, 5), (36, 0), (36, 1), (40, 2), (40, 5), (43, 7)] {
            let mut bad = good.clone();
            bad[at + place] ^= 1 << bit;
            refused(bad, &format!("0x{at:x} + {place}, bit {bit}"));
        }
    }
}

#[test]
fn a_full_store_is_written_anew_without_what_is_deleted() {
    let fill = |n: u8| plain(&char::from(n).to_string(), &vec![n; 30000]);
    let full: Vec<Variable> = (b'a'..=b'h').map(fill).collect();
    let new = plain("c", &[7; 29000]);
    let mut after = full.clone();
    after[2] = new.clone();
    cut_everywhere(&full, &new, &after);

    let mut store = store();
    let mut disk = Disk { file: empty(SIZE, LIVE), waiting: Vec::new(), left: usize::MAX };
    for variable in &full {
        assert!(store.put(variable, &mut disk).unwrap());
    }
    assert!(!store.put(&fill(b'i'), &mut disk).unwrap());
    assert_eq!(store.variables().unwrap(), full);
}

/// One list of keys as it is in a variable.
fn list_of(kind: Guid, owner: Guid, entries: &[Vec<u8>]) -> Vec<u8> {
    let entry = 16 + entries[0].len() as u32;
    let sizes = [28 + entry * entries.len() as u32, 0, entry].map(u32::to_le_bytes).concat();
    let entries: Vec<u8> = entries.iter().flat_map(|bytes| [&owner[..], bytes].concat()).collect();
    [&kind[..], &sizes, &entries].concat()
}

#[test]
fn only_whole_keys_of_a_known_kind_are_good() {
    let (one, two) = (certificate(700, 1), certificate(700, 2));
    let good = list_of(CERTIFICATE, GUESTHOUSE, std::slice::from_ref(&one));
    assert!(are_good(&good, false) && are_good(&good, true));
    let hashes = list_of(SHA256, MICROSOFT, &[vec![1; 32], vec![2; 32]]);
    let both = [&good[..], &hashes].concat();
    assert!(are_good(&both, false));
    // A platform key is one certificate.
    for bad in [&both, &hashes, &list_of(CERTIFICATE, GUESTHOUSE, &[one, two]), &Vec::new()] {
        assert!(!are_good(bad, true));
    }
    assert!(!are_good(&list_of(GUESTHOUSE, MICROSOFT, &[vec![1; 32]]), false));
    assert!(!are_good(&list_of(SHA256, MICROSOFT, &[vec![1; 31]]), false));
    assert!(!are_good(&list_of(CERTIFICATE, MICROSOFT, &[vec![0x30; 700]]), false));
    // A list without entries, and good ones that are cut off.
    assert!(!are_good(&[&SHA256[..], &[28, 0, 0, 0, 0, 0, 0, 0, 48, 0, 0, 0]].concat(), false));
    for end in 1..both.len() {
        assert_eq!(are_good(&both[..end], false), end == good.len(), "{end}");
    }
}

#[test]
fn what_is_appended_is_only_what_was_not_there() {
    let hashes = |fills: &[u8]| {
        let entries: Vec<_> = fills.iter().map(|&fill| vec![fill; 32]).collect();
        list_of(SHA256, MICROSOFT, &entries)
    };
    let old = [hashes(&[1, 2]), list_of(CERTIFICATE, MICROSOFT, &[certificate(700, 1)])].concat();
    assert_eq!(append(&old, &old).unwrap(), old);
    assert_eq!(append(&old, &hashes(&[2, 3, 1, 4])).unwrap(), [old.clone(), hashes(&[3, 4])].concat());
    assert_eq!(append(&[], &old).unwrap(), old);
    // The same by another owner is another entry.
    let other = list_of(SHA256, GUESTHOUSE, &[vec![1; 32]]);
    assert_eq!(append(&old, &other).unwrap(), [old.clone(), other].concat());
    assert!(append(&old, &old[1..]).is_err());
    assert_eq!(keys::certificates(&old), [certificate(700, 1)]);
    assert!(keys::certificates(&old[1..]).is_empty());
}

#[test]
fn a_signed_change_is_taken_apart_only_if_it_is_whole() {
    let update = revocations(100, &[7; 32]);
    let change = Signed::read(&update).unwrap();
    assert_eq!((change.signature.len(), change.time.0), (100, Time::day(2025, 6, 11).0));
    assert!(are_good(change.value, false));
    let value_at = update.len() - change.value.len();
    for end in 0..value_at {
        assert!(Signed::read(&update[..end]).is_none(), "{end}");
    }
    // Its length, revision and kind.
    for (at, byte) in [(16, 23), (20, 1), (22, 0), (24, 0)] {
        let mut bad = update.clone();
        bad[at] = byte;
        if at == 16 {
            bad[17] = 0;
        }
        assert!(Signed::read(&bad).is_none(), "{at}");
    }
}
