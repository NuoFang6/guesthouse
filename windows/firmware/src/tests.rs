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
    let signed = "the revocations have to be a signed update, as dbx_x64.efiauth2 is";
    // The lists alone, without what comes before them in the file.
    assert_eq!(refused(|keys| keys.revoked = Some(revocations(0, &[1])[40..].into())), signed);
    assert_eq!(refused(|keys| keys.revoked = Some(Vec::new())), signed);
    assert_eq!(refused(|keys| keys.revoked = Some(revocations(8, &[]))), "the revocations name no program");
    assert_eq!(refused(|keys| keys.revoked.as_mut().unwrap().truncate(100)), "a list of keys is damaged");
}

/// A disk with a cache: what was written since the last sync reaches it in any part, or not at all.
#[derive(Clone)]
struct Disk {
    file: Vec<u8>,
    waiting: Vec<(usize, Vec<u8>)>,
    /// What the system has and gives to whoever reads.
    cache: Vec<u8>,
    /// The power goes after this many writes and syncs.
    left: usize,
    /// After this many one fails, but the power stays. If it is a sync, what was waiting is lost as by a power cut,
    /// though the cache still has it.
    fails: usize,
    /// Which sectors reach the disk of what was waiting then.
    reached: fn(usize) -> bool,
}

const EACH_WAY: [fn(usize) -> bool; 5] =
    [|_| true, |_| false, |n| n.is_multiple_of(2), |n| !n.is_multiple_of(2), |n| n % 5 < 2];

impl Disk {
    fn new(file: &[u8], reached: fn(usize) -> bool) -> Self {
        let (file, cache) = (file.to_vec(), file.to_vec());
        Self { file, waiting: Vec::new(), cache, left: usize::MAX, fails: usize::MAX, reached }
    }

    fn step(&mut self) -> std::io::Result<()> {
        self.left = self.left.checked_sub(1).ok_or(std::io::ErrorKind::TimedOut)?;
        let fails = self.fails == 0;
        self.fails = self.fails.wrapping_sub(1);
        if fails { Err(std::io::ErrorKind::Other.into()) } else { Ok(()) }
    }

    fn lose(&mut self) {
        for (at, bytes) in self.waiting.drain(..) {
            for (place, byte) in (at..).zip(bytes).filter(|(place, _)| (self.reached)(place / 512)) {
                self.file[place] = byte;
            }
        }
    }

    /// What is on it after the power cut.
    fn after(mut self) -> Vec<u8> {
        self.lose();
        self.file
    }
}

impl Medium for Disk {
    fn read(&mut self) -> std::io::Result<Vec<u8>> {
        Ok(self.cache.clone())
    }

    fn write(&mut self, at: usize, bytes: &[u8]) -> std::io::Result<()> {
        self.waiting.push((at, bytes.into()));
        self.cache[at..at + bytes.len()].copy_from_slice(bytes);
        self.step()
    }

    fn sync(&mut self) -> std::io::Result<()> {
        let done = self.step();
        match done {
            Ok(()) => {
                for (at, bytes) in self.waiting.drain(..) {
                    self.file[at..at + bytes.len()].copy_from_slice(&bytes);
                }
            }
            Err(_) if self.left > 0 => self.lose(),
            Err(_) => {}
        }
        done
    }
}

fn sorted(mut all: Vec<Variable>) -> Vec<Variable> {
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

fn file_with(variables: &[Variable]) -> Vec<u8> {
    let mut store = store();
    variables.iter().for_each(|variable| store.add(variable).unwrap());
    store.into_file()
}

/// What the next process finds in the file.
fn found(file: Vec<u8>) -> Vec<Variable> {
    let mut disk = Disk::new(&file, |_| true);
    let mut store = Store::open(file).unwrap();
    store.recover(&mut disk).unwrap();
    let there = sorted(store.variables().unwrap());
    // And the one after that, which has nothing to do.
    assert!(sorted(Store::open(disk.after()).unwrap().variables().unwrap()) == there);
    there
}

/// Set the variable, or delete it if it has no value. Whether that ended.
fn change(store: &mut Store, variable: &Variable, disk: &mut Disk) -> bool {
    match variable.data.as_slice() {
        [] => store.delete(variable.vendor, &variable.name, disk).is_ok(),
        _ => store.put(variable, disk).is_ok_and(|fits| fits),
    }
}

fn with(variables: &[Variable], changed: &Variable) -> Vec<Variable> {
    let mut all: Vec<_> = variables.iter().filter(|other| other.name != changed.name).cloned().collect();
    all.extend((!changed.data.is_empty()).then(|| changed.clone()));
    sorted(all)
}

/// Cut the power at each moment of a change, with every other sector lost, or the other ones, or all or none.
/// Then once more at each moment of a second change.
fn cut_everywhere(before: &[Variable], changed: &Variable) {
    let start = file_with(before);
    let (before, after) = (sorted(before.into()), with(before, changed));
    let mut seen = [false; 2];
    for left in 0.. {
        let mut ended = false;
        for reached in EACH_WAY {
            let mut disk = Disk { left, ..Disk::new(&start, reached) };
            let mut store = Store::open(start.clone()).unwrap();
            ended = change(&mut store, changed, &mut disk);
            let same_process = ended.then(|| (store.file, disk.clone()));
            let cut = disk.after();
            let there = found(cut.clone());
            assert!(there == before || there == after, "after {left} steps");
            assert!(!ended || there == after, "a change that has ended is gone");
            seen[usize::from(there == after)] = true;

            // Another one, a new value and none. Whatever the first cut has left, no older value may come back.
            let name = changed.name.as_str();
            for next in [plain("next", &[1; 3000]), plain(name, &[3; 90]), plain(name, &[])] {
                let then = with(&there, &next);
                let mut next_process = Disk::new(&cut, reached);
                let mut store = Store::open(cut.clone()).unwrap();
                store.recover(&mut next_process).unwrap();
                for (file, disk) in same_process.iter().chain([&(store.file, next_process)]) {
                    for left in 0.. {
                        let mut disk = Disk { left, ..disk.clone() };
                        let mut store = Store::open(file.clone()).unwrap();
                        let ended = change(&mut store, &next, &mut disk);
                        assert!(!ended || sorted(store.variables().unwrap()) == then);
                        let there_now = found(disk.after());
                        assert!(there_now == then || (!ended && there_now == there), "{left}, {}", next.name);
                        if ended {
                            break;
                        }
                    }
                }
            }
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
    cut_everywhere(&[a.clone(), b.clone()], &new);
    cut_everywhere(std::slice::from_ref(&b), &new);
    cut_everywhere(&[a, b], &plain("a", &[]));
}

#[test]
fn an_older_value_is_marked_as_deleted_when_it_is_found() {
    // As a power cut leaves it: the new value counts, and the old one was not marked yet.
    let (old, new, other) = (plain("a", &[1; 40]), plain("a", &[2; 40]), plain("b", &[3]));
    let mut file = file_with(&[old.clone(), other.clone()]);
    let end = Store::open(file.clone()).unwrap().places_of_all().unwrap().end;
    let record = change::record(&new);
    file[end..end + record.len()].copy_from_slice(&record);
    assert_eq!(Store::open(file.clone()).unwrap().variables().unwrap(), [other.clone(), new]);

    let (mut store, mut disk) = (Store::open(file.clone()).unwrap(), Disk::new(&file, |_| true));
    store.recover(&mut disk).unwrap();
    assert_eq!(disk.after()[100 + STATE], ADDED & !2);
    // A delete does it too, whoever opened the file.
    let (mut store, mut disk) = (Store::open(file.clone()).unwrap(), Disk::new(&file, |_| true));
    store.delete(GLOBAL, "a", &mut disk).unwrap();
    assert_eq!(found(disk.after()), [other]);
}

/// Something fails, and later the disk is fine again. What was refused must not be there then, wherever the power
/// goes on the way.
#[test]
fn after_a_failed_write_the_store_is_written_again() {
    let few = vec![plain("a", &[1; 5000]), plain("b", &[2; 700])];
    let full: Vec<Variable> = (b'a'..=b'h').map(|n| plain(&char::from(n).to_string(), &[n; 30000])).collect();
    for (before, changed) in
        [(&few, plain("a", &[3; 900])), (&few, plain("a", &[])), (&full, plain("c", &[7; 29000]))]
    {
        let (start, after) = (file_with(before), with(before, &changed));
        for fails in 0.. {
            let mut ended = false;
            for reached in EACH_WAY {
                let mut disk = Disk { fails, ..Disk::new(&start, reached) };
                let mut store = Store::open(start.clone()).unwrap();
                ended = change(&mut store, &changed, &mut disk);
                // The next process instead of this one.
                for left in 0..20 {
                    let mut disk = Disk { left, ..disk.clone() };
                    let mut store = Store::open(disk.read().unwrap()).unwrap();
                    let shown = store.recover(&mut disk).map(|()| sorted(store.variables().unwrap()));
                    let there = found(disk.after());
                    assert!(there == *before || there == after, "{fails}, {left}");
                    assert!(shown.is_err() || shown.is_ok_and(|shown| shown == there));
                }
                for left in 0.. {
                    let mut disk = Disk { left, ..disk.clone() };
                    if ended {
                        break;
                    }
                    let mut store = Store::open(store.file.clone()).unwrap();
                    let mended = store.write_again(before, &mut disk).is_ok();
                    let there = found(disk.after());
                    assert!(there == *before || (!mended && there == after), "{fails}, {left}");
                    if mended {
                        assert!(sorted(store.variables().unwrap()) == *before);
                        break;
                    }
                }
            }
            if ended {
                break;
            }
        }
    }
}

#[test]
fn a_damaged_store_is_refused_and_stays_as_it_is() {
    let mut store = store();
    keys().enroll(&mut store, Time::day(2026, 11, 17)).unwrap();
    let good = store.into_file();
    let ends: Vec<_> = {
        let store = Store::open(good.clone()).unwrap();
        let places = store.places_of_all().unwrap();
        places.all.iter().map(|(at, _)| *at).chain([places.end]).collect()
    };
    let refused = |file: Vec<u8>, what: &str| {
        let mut disk = Disk::new(&file, |_| true);
        let mut store = Store::open(file.clone()).unwrap();
        let why = store.recover(&mut disk).expect_err(what).to_string();
        assert!(why.contains("0x"), "{why}");
        assert_eq!(why, store.variables().unwrap_err());
        assert!(store.put(&plain("a", &[1]), &mut disk).is_err());
        assert!(disk.waiting.is_empty() && disk.after() == file, "{what}");
    };
    // A whole new store that waits for its place counts, and is looked at as well.
    let mut copied = good.clone();
    copied.copy_within(..LIVE, SIZE / 2);
    copied[SIZE / 2 + ends[1]] ^= 1;
    let mut disk = Disk::new(&copied, |_| true);
    assert!(Store::open(copied.clone()).unwrap().recover(&mut disk).is_err());
    assert!(disk.after() == copied);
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
    cut_everywhere(&full, &plain("c", &[7; 29000]));

    let mut store = store();
    let mut disk = Disk::new(&empty(SIZE, LIVE), |_| true);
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
