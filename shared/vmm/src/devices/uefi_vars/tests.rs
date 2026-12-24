// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use std::sync::atomic::{AtomicBool, Ordering};

use guesthouse_firmware_store::keys::{CERTIFICATE, GUESTHOUSE, MICROSOFT, SHA256};
use guesthouse_firmware_store::{
    BOOT_SERVICE, GLOBAL, Guid, NON_VOLATILE, RUNTIME, SECURITY_DATABASE, TIME_BASED_AUTHENTICATED, Time,
    Variable, empty, guid,
};

use super::service::{
    ALREADY, INVALID, NO_ROOM, NOT_FOUND, Phase, Refused, TOO_SMALL, VIOLATION, WRITE_PROTECTED,
};
use super::*;

mod random;

const KEPT: u32 = NON_VOLATILE | BOOT_SERVICE | RUNTIME;
const KEYS: u32 = KEPT | TIME_BASED_AUTHENTICATED;
const APPEND: u32 = 1 << 6;
const OURS: Guid = GUESTHOUSE;
const ENABLE: Guid = guid(0xf0a3_0bc7, 0xaf08, 0x4556, [0x99, 0xc4, 0x00, 0x10, 0x09, 0xc9, 0x3a, 0x44]);
const CUSTOM: Guid = guid(0xc076_ec0c, 0x7028, 0x4399, [0xa0, 0x72, 0x71, 0xee, 0x5c, 0x44, 0x8b, 0x9f]);

/// A file in memory.
#[derive(Clone, Default)]
struct Bytes(Arc<Mutex<Vec<u8>>>);

impl Medium for Bytes {
    fn read(&mut self) -> io::Result<Vec<u8>> {
        Ok(self.0.lock().unwrap().clone())
    }

    fn write(&mut self, at: usize, bytes: &[u8]) -> io::Result<()> {
        self.0.lock().unwrap()[at..at + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }

    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Stands in for a certificate. Its holder signs by putting it before the content.
fn certificate(holder: u8) -> Vec<u8> {
    let mut der = vec![holder; 304];
    der[..4].copy_from_slice(&[0x30, 0x82, 0x01, 0x2c]);
    der
}

fn check(signature: &[u8], content: &[u8], certificate: &[u8], issued: bool) -> bool {
    let by = [certificate, content].concat();
    // A holder whose certificate is signed by this one says so with one more byte.
    signature == by || (issued && signature == [&[1], by.as_slice()].concat())
}

fn list(kind: Guid, owner: Guid, entry: &[u8]) -> Vec<u8> {
    let sizes = [28 + 16 + entry.len() as u32, 0, 16 + entry.len() as u32];
    [&kind[..], &sizes.map(u32::to_le_bytes).concat(), &owner, entry].concat()
}

fn key(holder: u8) -> Vec<u8> {
    list(CERTIFICATE, OURS, &certificate(holder))
}

fn hash(fill: u8) -> Vec<u8> {
    list(SHA256, MICROSOFT, &[fill; 32])
}

/// A change as `SetVariable` gets it, signed by `holder`.
fn signed(
    vendor: Guid,
    name: &str,
    attributes: u32,
    day: u8,
    value: &[u8],
    holder: u8,
    issued: bool,
) -> Vec<u8> {
    let time = Time::day(2026, 12, day).0;
    let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let content = [&name, &vendor[..], &attributes.to_le_bytes(), &time, value].concat();
    let mut signature = if issued { vec![1] } else { Vec::new() };
    signature.extend([certificate(holder), content].concat());
    let kind = [0x00, 0x02, 0xf1, 0x0e];
    let pkcs7 = guid(0x4aaf_d29d, 0x68df, 0x49ee, [0x8a, 0xa9, 0x34, 0x7d, 0x37, 0x56, 0x65, 0xa7]);
    let length = (24 + signature.len() as u32).to_le_bytes();
    [&time[..], &length, &kind, &pkcs7, &signature, value].concat()
}

const PLATFORM: u8 = 1;
const EXCHANGE: u8 = 2;
const STRANGER: u8 = 9;

fn service(file: &Bytes) -> Service<Bytes> {
    service_of(file, SecureBoot::default())
}

fn service_of(file: &Bytes, host: SecureBoot) -> Service<Bytes> {
    let store = Store::open(file.0.lock().unwrap().clone()).unwrap();
    Service::new(store, file.clone(), check, host).unwrap()
}

fn file(variables: &[(Guid, &str, u32, Vec<u8>)]) -> Bytes {
    let mut store = Store::open(empty(0x8_4000, 0x4_0000)).unwrap();
    for (vendor, name, attributes, data) in variables {
        let (vendor, name, attributes, data) = (*vendor, (*name).into(), *attributes, data.clone());
        store.add(&Variable { vendor, name, attributes, time: Time::day(2026, 11, 17), data }).unwrap();
    }
    Bytes(Arc::new(Mutex::new(store.into_file())))
}

/// As the firmware's build makes it.
fn with_keys() -> Bytes {
    file(&[
        (SECURITY_DATABASE, "dbx", KEYS, hash(1)),
        (SECURITY_DATABASE, "db", KEYS, key(3)),
        (GLOBAL, "KEK", KEYS, key(EXCHANGE)),
        (GLOBAL, "PK", KEYS, key(PLATFORM)),
    ])
}

fn value<M: Medium>(service: &Service<M>, vendor: Guid, name: &str) -> Result<Vec<u8>, Refused> {
    service.get(&vendor, name).map(|variable| variable.data.clone())
}

fn modes<M: Medium>(service: &Service<M>) -> [Vec<u8>; 2] {
    ["SecureBoot", "SetupMode"].map(|name| value(service, GLOBAL, name).unwrap())
}

#[test]
fn what_is_set_is_there_after_a_restart_and_in_a_new_process() {
    let file = file(&[]);
    let mut vars = service(&file);
    vars.set(OURS, "kept", KEPT, b"one").unwrap();
    vars.set(OURS, "passing", BOOT_SERVICE | RUNTIME, b"two").unwrap();
    vars.set(OURS, "kept", KEPT, b"three").unwrap();
    vars.set(OURS, "kept", KEPT | APPEND, b"!").unwrap();
    assert_eq!(value(&vars, OURS, "kept").unwrap(), b"three!");
    assert_eq!(value(&vars, OURS, "passing").unwrap(), b"two");
    vars.restart();
    assert_eq!(value(&vars, OURS, "kept").unwrap(), b"three!");
    assert_eq!(value(&vars, OURS, "passing"), Err(NOT_FOUND));
    assert_eq!(value(&service(&file), OURS, "kept").unwrap(), b"three!");
    vars.set(OURS, "kept", KEPT, b"").unwrap();
    assert_eq!(value(&service(&file), OURS, "kept"), Err(NOT_FOUND));
    assert_eq!(vars.set(OURS, "kept", 0, b""), Err(NOT_FOUND));
}

const SWITCH: u32 = NON_VOLATILE | BOOT_SERVICE;

#[test]
fn only_the_host_turns_secure_boot_on_or_off() {
    assert_eq!(modes(&service(&file(&[]))), [[0], [1]]);
    // As another hypervisor could have left it: off, and open for every key.
    let file = with_keys();
    let mut store = Store::open(file.0.lock().unwrap().clone()).unwrap();
    for (vendor, name, value) in [(ENABLE, "SecureBootEnable", 0), (CUSTOM, "CustomMode", 1)] {
        let (name, time, data) = (name.into(), Time::default(), vec![value]);
        store.add(&Variable { vendor, name, attributes: SWITCH, time, data }).unwrap();
    }
    *file.0.lock().unwrap() = store.into_file();
    for on in [true, false] {
        let host = SecureBoot { on, ..SecureBoot::default() };
        let mut vars = service_of(&file, host);
        let as_ever = |vars: &Service<Bytes>| {
            assert_eq!(modes(vars), [[u8::from(on)], [0]]);
            if vars.phase() < Phase::System {
                assert_eq!(value(vars, ENABLE, "SecureBootEnable").unwrap(), [u8::from(on)]);
                assert_eq!(value(vars, CUSTOM, "CustomMode").unwrap(), [0]);
            }
        };
        as_ever(&vars);
        for phase in [Phase::Firmware, Phase::Programs, Phase::System] {
            vars.reach(phase);
            for (vendor, name, other) in
                [(ENABLE, "SecureBootEnable", u8::from(!on)), (CUSTOM, "CustomMode", 1)]
            {
                for (attributes, data) in
                    [(SWITCH, &[other][..]), (SWITCH, &[1, 1]), (KEPT, &[other]), (SWITCH, &[]), (0, &[])]
                {
                    assert_eq!(vars.set(vendor, name, attributes, data), Err(WRITE_PROTECTED), "{name}");
                }
            }
            as_ever(&vars);
        }
        vars.restart();
        as_ever(&vars);
        // The setup screen writes what is there again when it is left.
        vars.set(ENABLE, "SecureBootEnable", SWITCH, &[u8::from(on)]).unwrap();
        vars.set(CUSTOM, "CustomMode", SWITCH, &[0]).unwrap();
        as_ever(&vars);
    }
    let left = Store::open(file.0.lock().unwrap().clone()).unwrap().variables().unwrap();
    assert!(left.iter().all(|variable| [GLOBAL, SECURITY_DATABASE].contains(&variable.vendor)));
}

#[test]
fn what_starts_before_the_system_is_the_firmware_s_to_say() {
    let mut vars = service(&with_keys());
    for phase in [Phase::Programs, Phase::System] {
        vars.reach(phase);
        for name in ["DriverOrder", "Driver0000", "SysPrepOrder", "SysPrep0000"] {
            assert_eq!(vars.set(GLOBAL, name, KEPT, &[0; 2]), Err(WRITE_PROTECTED));
        }
    }
    vars.set(GLOBAL, "BootOrder", KEPT, &[0; 2]).unwrap();
    for name in ["SecureBoot", "SetupMode", "SignatureSupport", "VendorKeys"] {
        assert_eq!(vars.set(GLOBAL, name, BOOT_SERVICE | RUNTIME, &[0]), Err(WRITE_PROTECTED));
    }
    // A later phase doesn't end because somebody names an earlier one.
    vars.reach(Phase::Firmware);
    assert_eq!(vars.phase(), Phase::System);
}

#[test]
fn keys_change_only_by_the_right_signature() {
    let file = with_keys();
    let mut vars = service(&file);
    vars.reach(Phase::System);
    let sign = |name, day, value: &[u8], holder, issued| {
        let vendor = if matches!(name, "PK" | "KEK") { GLOBAL } else { SECURITY_DATABASE };
        (vendor, name, signed(vendor, name, KEYS, day, value, holder, issued))
    };
    let new = key(5);
    let refused = [
        sign("db", 1, &new, STRANGER, false),
        sign("dbx", 1, &hash(2), STRANGER, false),
        sign("KEK", 1, &new, EXCHANGE, false),
        sign("KEK", 1, &new, PLATFORM, true),
        sign("PK", 1, &new, EXCHANGE, false),
        // Its own signature counts only where there is no key yet.
        sign("PK", 1, &new, 5, false),
        // Without a value, which would delete it.
        sign("PK", 1, &[], STRANGER, false),
        sign("dbx", 1, &[], STRANGER, false),
        // Older than what is there, as an old list of revoked programs would be.
        (SECURITY_DATABASE, "dbx", {
            let mut old = signed(SECURITY_DATABASE, "dbx", KEYS, 1, &hash(2), EXCHANGE, false);
            old[..2].copy_from_slice(&2020u16.to_le_bytes());
            old
        }),
        // Signed for another variable, or for other content.
        (SECURITY_DATABASE, "db", signed(SECURITY_DATABASE, "dbx", KEYS, 1, &new, EXCHANGE, false)),
        (SECURITY_DATABASE, "db", signed(SECURITY_DATABASE, "db", KEYS | APPEND, 1, &new, EXCHANGE, false)),
        (
            SECURITY_DATABASE,
            "db",
            [signed(SECURITY_DATABASE, "db", KEYS, 1, &new, EXCHANGE, false), hash(3)].concat(),
        ),
        (SECURITY_DATABASE, "db", new.clone()),
        (SECURITY_DATABASE, "db", Vec::new()),
    ];
    let before = file.0.lock().unwrap().clone();
    for (index, (vendor, name, change)) in refused.iter().enumerate() {
        assert_eq!(vars.set(*vendor, name, KEYS, change), Err(VIOLATION), "{index}");
        assert!(vars.set(*vendor, name, KEPT, change).is_err());
        assert!(vars.set(*vendor, name, 0, &[]).is_err());
    }
    assert!(*file.0.lock().unwrap() == before);

    for (vendor, name, change) in [
        sign("db", 2, &new, EXCHANGE, false),
        sign("db", 3, &new, EXCHANGE, true),
        sign("db", 4, &new, PLATFORM, false),
        sign("KEK", 2, &new, PLATFORM, false),
    ] {
        vars.set(vendor, name, KEYS, &change).unwrap();
        assert_eq!(value(&vars, vendor, name).unwrap(), new);
        // Once only.
        assert_eq!(vars.set(vendor, name, KEYS, &change), Err(VIOLATION));
    }
    let bad = [&hash(1)[..], &[0]].concat();
    for not_a_list in [&bad[..], b"text", &list(OURS, OURS, &[1; 32]), &list(SHA256, OURS, &[1; 31])] {
        let (vendor, name, change) = sign("db", 9, not_a_list, PLATFORM, false);
        assert_eq!(vars.set(vendor, name, KEYS, &change), Err(INVALID));
    }
}

#[test]
fn a_list_grows_by_what_is_new_in_it() {
    let mut vars = service(&with_keys());
    let more = [hash(1), hash(2)].concat();
    let change = signed(SECURITY_DATABASE, "dbx", KEYS | APPEND, 5, &more, EXCHANGE, true);
    vars.set(SECURITY_DATABASE, "dbx", KEYS | APPEND, &change).unwrap();
    assert_eq!(value(&vars, SECURITY_DATABASE, "dbx").unwrap(), more);
    // Windows sends the same one again after each start.
    vars.set(SECURITY_DATABASE, "dbx", KEYS | APPEND, &change).unwrap();
    assert_eq!(value(&vars, SECURITY_DATABASE, "dbx").unwrap(), more);
    // One that came late doesn't let an older list in.
    let late = signed(SECURITY_DATABASE, "dbx", KEYS | APPEND, 3, &hash(3), EXCHANGE, true);
    vars.set(SECURITY_DATABASE, "dbx", KEYS | APPEND, &late).unwrap();
    let old = signed(SECURITY_DATABASE, "dbx", KEYS, 4, &hash(1), EXCHANGE, true);
    assert_eq!(vars.set(SECURITY_DATABASE, "dbx", KEYS, &old), Err(VIOLATION));
}

#[test]
fn the_platform_key_s_holder_can_take_it_out_and_the_next_one_put_theirs_in() {
    let file = with_keys();
    let mut vars = service(&file);
    let delete = signed(GLOBAL, "PK", KEYS, 1, &[], PLATFORM, false);
    vars.set(GLOBAL, "PK", KEYS, &delete).unwrap();
    assert_eq!(modes(&vars), [[0], [1]]);
    // The setup screen hides its switch then.
    assert_eq!(value(&vars, ENABLE, "SecureBootEnable"), Err(NOT_FOUND));
    // No signature counts in setup mode, but the value still has to be keys.
    let two = [key(5), key(6)].concat();
    for bad in [&two, &hash(1)] {
        let change = signed(GLOBAL, "PK", KEYS, 2, bad, STRANGER, false);
        assert_eq!(vars.set(GLOBAL, "PK", KEYS, &change), Err(INVALID));
    }
    // And be newer than what is there.
    let sign = |day| signed(GLOBAL, "KEK", KEYS, day, &key(6), STRANGER, false);
    let mut old = sign(1);
    old[..2].copy_from_slice(&2020u16.to_le_bytes());
    assert_eq!(vars.set(GLOBAL, "KEK", KEYS, &old), Err(VIOLATION));
    vars.set(GLOBAL, "KEK", KEYS, &sign(3)).unwrap();
    assert_eq!(vars.set(GLOBAL, "KEK", KEYS, &sign(3)), Err(VIOLATION));

    let change = signed(GLOBAL, "PK", KEYS, 2, &key(5), STRANGER, false);
    vars.set(GLOBAL, "PK", KEYS, &change).unwrap();
    assert_eq!(modes(&vars), [[1], [0]]);
    assert_eq!(modes(&service(&file)), [[1], [0]]);
    // From here on a signature is needed again.
    assert_eq!(vars.set(GLOBAL, "KEK", KEYS, &sign(4)), Err(VIOLATION));
}

/// The setup screen would take what it finds in the `Default` ones as keys, when it is asked to reset those.
#[test]
fn the_specification_s_own_names_are_as_it_has_them() {
    const PASSING: u32 = BOOT_SERVICE | RUNTIME;
    let only_read = [
        ["PKDefault", "KEKDefault", "dbDefault", "dbxDefault", "dbtDefault", "dbrDefault"],
        ["SecureBoot", "SetupMode", "AuditMode", "DeployedMode", "SignatureSupport", "VendorKeys"],
    ];
    let mut store = Store::open(with_keys().0.lock().unwrap().clone()).unwrap();
    for name in only_read.concat() {
        let (name, time, data) = (name.into(), Time::default(), key(7));
        store.add(&Variable { vendor: GLOBAL, name, attributes: KEPT, time, data }).unwrap();
    }
    let mut vars = service(&Bytes(Arc::new(Mutex::new(store.into_file()))));
    // What the firmware itself writes while it starts.
    vars.set(GLOBAL, "OsIndicationsSupported", PASSING, &[1; 8]).unwrap();
    for phase in [Phase::Firmware, Phase::Programs, Phase::System] {
        vars.reach(phase);
        for name in only_read.concat() {
            for (attributes, data) in [(KEPT, &key(7)[..]), (PASSING, &[1]), (0, &[])] {
                assert_eq!(vars.set(GLOBAL, name, attributes, data), Err(WRITE_PROTECTED), "{name}");
            }
            assert_ne!(value(&vars, GLOBAL, name), Ok(key(7)), "{name}");
        }
    }

    for phase in [Phase::Programs, Phase::System] {
        // A name, its attributes, a size it can have and others it can't.
        let mut allowed = vec![
            ("BootOrder", KEPT, 6, vec![1, 5]),
            ("Boot00AF", KEPT, 40, vec![5]),
            ("Key0000", KEPT, 14, vec![8, 11, 26]),
            ("BootNext", KEPT, 2, vec![1, 4]),
            ("Timeout", KEPT, 2, vec![1, 4]),
            ("HwErrRecSupport", KEPT, 2, vec![1, 4]),
            ("OsIndications", KEPT, 8, vec![4, 9]),
            ("Lang", KEPT, 4, vec![]),
            ("PlatformLang", KEPT, 6, vec![]),
            ("ConIn", KEPT, 30, vec![3]),
            ("ConOut", KEPT, 30, vec![3]),
            ("ErrOut", KEPT, 30, vec![3]),
        ];
        if phase == Phase::Programs {
            allowed.extend([
                ("BootCurrent", PASSING, 2, vec![1, 4]),
                ("BootOptionSupport", PASSING, 4, vec![2]),
                ("PlatformRecovery0000", PASSING, 40, vec![5]),
                ("LangCodes", PASSING, 7, vec![]),
                ("PlatformLangCodes", PASSING, 7, vec![]),
                ("ConInDev", PASSING, 30, vec![3]),
                ("ConOutDev", PASSING, 30, vec![3]),
                ("ErrOutDev", PASSING, 30, vec![3]),
            ]);
        }
        let mut vars = service(&with_keys());
        vars.reach(phase);
        for (name, attributes, size, wrong) in allowed {
            for size in wrong {
                assert_eq!(vars.set(GLOBAL, name, attributes, &vec![0; size]), Err(INVALID), "{name} {size}");
            }
            for other in [KEPT, PASSING, BOOT_SERVICE, SWITCH] {
                let done = vars.set(GLOBAL, name, other, &vec![0; size]);
                assert_eq!(done.is_ok(), other == attributes, "{name} {other:x}");
                if done.is_ok() {
                    vars.set(GLOBAL, name, other, &[]).unwrap();
                }
            }
        }
        for (vendor, name) in [
            (GLOBAL, "Mine"),
            (GLOBAL, "Boot"),
            (GLOBAL, "Boot00af"),
            (GLOBAL, "Boot00000"),
            (GLOBAL, "bootorder"),
            (GLOBAL, "\u{e9}\u{e9}"),
            (GLOBAL, "db"),
            (SECURITY_DATABASE, "PK"),
            (SECURITY_DATABASE, "DB"),
        ] {
            assert_eq!(vars.set(vendor, name, KEPT, &[0; 40]), Err(INVALID), "{name}");
            assert_eq!(vars.set(vendor, name, 0, &[]), Err(NOT_FOUND), "{name}");
        }
        for data in [&[1; 8][..], &[]] {
            let done = vars.set(GLOBAL, "OsIndicationsSupported", PASSING, data);
            assert_eq!(done, Err(WRITE_PROTECTED));
        }
    }
}

/// Even the firmware can't, unless the host has allowed it: a hole in it would be one for the keys as well.
#[test]
fn nobody_changes_keys_without_a_signature_until_the_host_unlocks_them() {
    let keys = [(GLOBAL, "PK"), (GLOBAL, "KEK"), (SECURITY_DATABASE, "db"), (SECURITY_DATABASE, "dbx")];
    for keys_unlocked in [false, true] {
        for phase in [Phase::Firmware, Phase::Programs, Phase::System] {
            let may = keys_unlocked && phase != Phase::System;
            let file = with_keys();
            let before = file.0.lock().unwrap().clone();
            let mut vars = service_of(&file, SecureBoot { keys_unlocked, ..SecureBoot::default() });
            // Each start anew, but not in a new process.
            for day in [1, 2] {
                let open = vars.set(CUSTOM, "CustomMode", SWITCH, &[1]);
                assert_eq!(open, if keys_unlocked { Ok(()) } else { Err(WRITE_PROTECTED) });
                vars.reach(phase);
                for (vendor, name) in keys {
                    let change = signed(vendor, name, KEYS, day, &key(7), STRANGER, false);
                    let done = vars.set(vendor, name, KEYS, &change);
                    assert_eq!(done, if may { Ok(()) } else { Err(VIOLATION) }, "{name}");
                    let delete = signed(vendor, name, KEYS, 9, &[], STRANGER, false);
                    assert!(name == "PK" || may == vars.set(vendor, name, KEYS, &delete).is_ok());
                }
                assert!(may || *file.0.lock().unwrap() == before);
                // The next start is without it.
                vars.restart();
                assert_eq!(value(&vars, CUSTOM, "CustomMode").unwrap(), [0]);
            }
        }
    }
}

/// Without a platform key the setup screen puts keys in as ever, but the first one closes that.
#[test]
fn setup_mode_ends_with_the_platform_key() {
    let mut vars = service(&file(&[]));
    vars.set(CUSTOM, "CustomMode", SWITCH, &[1]).unwrap();
    for (vendor, name) in [(SECURITY_DATABASE, "db"), (GLOBAL, "KEK"), (GLOBAL, "PK")] {
        vars.set(vendor, name, KEYS, &signed(vendor, name, KEYS, 1, &key(7), STRANGER, false)).unwrap();
    }
    assert_eq!(value(&vars, CUSTOM, "CustomMode").unwrap(), [1]);
    let change = signed(SECURITY_DATABASE, "db", KEYS, 2, &key(8), STRANGER, false);
    assert_eq!(vars.set(SECURITY_DATABASE, "db", KEYS, &change), Err(VIOLATION));
    vars.set(CUSTOM, "CustomMode", SWITCH, &[0]).unwrap();
    assert_eq!(vars.set(CUSTOM, "CustomMode", SWITCH, &[1]), Err(WRITE_PROTECTED));
}

#[test]
fn the_system_sees_and_changes_only_what_is_its_own() {
    let mut vars = service(&file(&[]));
    vars.set(OURS, "firmware's", NON_VOLATILE | BOOT_SERVICE, b"a").unwrap();
    vars.set(OURS, "both", KEPT, b"b").unwrap();
    vars.set(OURS, "passing", BOOT_SERVICE | RUNTIME, b"c").unwrap();
    assert_eq!(vars.set(OURS, "both", NON_VOLATILE | BOOT_SERVICE, b"b"), Err(INVALID));
    assert_eq!(vars.set(OURS, "no", NON_VOLATILE | RUNTIME, b"b"), Err(INVALID));
    assert_eq!(vars.set(OURS, "", KEPT, b"b"), Err(INVALID));
    vars.reach(Phase::System);
    assert_eq!(value(&vars, OURS, "firmware's"), Err(NOT_FOUND));
    for (name, attributes) in
        [("firmware's", NON_VOLATILE | BOOT_SERVICE), ("passing", BOOT_SERVICE | RUNTIME)]
    {
        assert_eq!(vars.set(OURS, name, attributes, b"x"), Err(WRITE_PROTECTED));
        assert_eq!(vars.set(OURS, name, attributes, b""), Err(WRITE_PROTECTED));
    }
    assert_eq!(vars.set(OURS, "new", BOOT_SERVICE | RUNTIME, b"x"), Err(INVALID));
    vars.set(OURS, "both", KEPT, b"y").unwrap();
    let mut names = Vec::new();
    let mut last = (OURS, String::new());
    while let Ok(next) = vars.next(&last.0, &last.1) {
        assert!(next.attributes & RUNTIME != 0);
        last = (next.vendor, next.name.clone());
        names.push(last.1.clone());
    }
    names.sort();
    assert_eq!(names, ["SecureBoot", "SetupMode", "SignatureSupport", "VendorKeys", "both", "passing"]);
    assert_eq!(vars.next(&OURS, "never there").err(), Some(INVALID));
}

#[test]
fn a_full_store_still_has_room_for_the_firmware() {
    let mut vars = service(&file(&[]));
    vars.reach(Phase::System);
    let fill = vec![7; 30_000];
    let mut names = (0..100).map(|n| n.to_string());
    let last = names.find(|name| vars.set(OURS, name, KEPT, &fill).is_err()).unwrap();
    assert_eq!(vars.set(OURS, &last, KEPT, &fill), Err(NO_ROOM));
    let [_, left, _] = vars.room(KEPT).unwrap();
    vars.set(OURS, &last, KEPT, &vec![7; left as usize - 100]).unwrap();
    assert_eq!(vars.set(OURS, "one more", KEPT, &[7; 200]), Err(NO_ROOM));
    // Those that are there can still change.
    vars.set(OURS, "1", KEPT, &vec![8; 30_000]).unwrap();
    vars.restart();
    vars.set(GLOBAL, "BootOrder", KEPT, &[0; 9000]).unwrap();
}

#[test]
fn only_one_machine_at_a_time_has_the_file() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("vars.fd");
    std::fs::write(&path, &*with_keys().0.lock().unwrap()).unwrap();
    let mem = Arc::new(GuestMemory::new_shm(0, 0x10_0000).unwrap());
    let open = |mem| UefiVars::open(&path, mem, SecureBoot::default());
    let first = open(Arc::clone(&mem)).unwrap();
    assert!(open(Arc::clone(&mem)).err().unwrap().contains("vars.fd"));
    first.state().service.set(OURS, "kept", KEPT, b"one").unwrap();
    // It can still be looked at.
    std::fs::read(&path).unwrap();
    drop(first);
    let next = open(Arc::clone(&mem)).unwrap();
    assert_eq!(next.state().service.get(&OURS, "kept").unwrap().data, b"one");
    drop(next);
    std::fs::write(&path, b"nothing like it").unwrap();
    assert!(open(mem).is_err());
}

/// A machine's memory with the device beside it, spoken to as OVMF does.
struct Guest {
    mem: Arc<GuestMemory>,
    vars: UefiVars<Bytes>,
}

const BUFFER: u64 = 0x5000;
const VARIABLES: Guid = guid(0xed32_d533, 0x99e6, 0x4209, [0x9c, 0xc0, 0x2d, 0x72, 0xcd, 0xd9, 0x98, 0xa7]);
const POLICIES: Guid = guid(0xda1b_0d11, 0xd1a7, 0x46c4, [0x9d, 0xc9, 0xf3, 0x71, 0x48, 0x75, 0xc6, 0xeb]);
const END_OF_DXE: Guid = guid(0x02ce_967a, 0xdd7e, 0x4ffc, [0x9e, 0xe7, 0x81, 0x0c, 0xf0, 0x47, 0x08, 0x80]);
const EXIT_BOOT_SERVICES: Guid =
    guid(0x27ab_f055, 0xb1b8, 0x4c26, [0x80, 0x48, 0x74, 0x8f, 0x37, 0xba, 0xa2, 0xdf]);

impl Guest {
    fn new(file: Bytes) -> Self {
        let mem = Arc::new(GuestMemory::new_shm(0, 0x10_0000).unwrap());
        let store = Store::open(file.0.lock().unwrap().clone()).unwrap();
        let vars = UefiVars::new(store, file, Arc::clone(&mem), check, SecureBoot::default()).unwrap();
        let guest = Self { mem, vars };
        guest.set_up();
        guest
    }

    fn set_up(&self) {
        assert_eq!(self.vars.read(REG_MAGIC, 2), 0xef1);
        self.vars.write(REG_COMMAND, 2, COMMAND_RESET);
        assert_eq!(self.vars.read(REG_COMMAND, 2), 0);
        self.vars.write(REG_SIZE, 4, 0x1_0000);
        self.vars.write(REG_ADDRESS, 4, BUFFER);
        self.vars.write(REG_ADDRESS_HIGH, 4, 0);
    }

    fn send(&self, whom: Guid, body: &[u8]) -> (u64, Vec<u8>) {
        let message = [&whom[..], &(body.len() as u64).to_le_bytes(), body].concat();
        self.mem.write_bytes(BUFFER, &message).unwrap();
        self.vars.write(REG_COMMAND, 2, COMMAND_MESSAGE);
        let mut answer = vec![0; body.len()];
        self.mem.read_bytes(BUFFER + 24, &mut answer).unwrap();
        (self.vars.read(REG_COMMAND, 2), answer)
    }

    fn call(&self, function: u64, payload: &[u8]) -> (u64, Vec<u8>) {
        let (status, answer) =
            self.send(VARIABLES, &[&function.to_le_bytes()[..], &[0; 8], payload].concat());
        assert_eq!(status, 0);
        (u64::from_le_bytes(answer[8..16].try_into().unwrap()), answer[16..].to_vec())
    }

    fn about(&self, function: u64, name: &str, attributes: u32, data: &[u8]) -> (u64, Vec<u8>) {
        let name: Vec<u8> = name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        let sizes = [data.len() as u64, name.len() as u64].map(u64::to_le_bytes).concat();
        let (status, answer) =
            self.call(function, &[&OURS[..], &sizes, &attributes.to_le_bytes(), &name, data].concat());
        assert_eq!(answer[24..32], (name.len() as u64).to_le_bytes());
        (status, answer[36 + name.len()..].to_vec())
    }
}

#[test]
fn the_firmware_s_messages_are_understood() {
    let guest = Guest::new(file(&[]));
    let (status, size) = guest.call(11, &[0; 8]);
    // With both headers it has to fit into the 64 KiB OVMF has for a message.
    let payload = u64::from_le_bytes(size.try_into().unwrap());
    assert_eq!(status, 0);
    assert!((0x8400..=0x1_0000 - 40).contains(&payload));

    assert_eq!(guest.about(3, "colour", KEPT, b"blue").0, 0);
    assert_eq!(guest.about(1, "colour", 0, &[0; 4]), (0, b"blue".to_vec()));
    assert_eq!(guest.about(1, "colour", 0, &[0; 9]).1[..4], *b"blue");
    // Too small, and the size it needs.
    let name: Vec<u8> = "colour\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
    let question = [&OURS[..], &[0; 8], &14u64.to_le_bytes(), &[0; 4], &name].concat();
    let (status, answer) = guest.call(1, &question);
    assert_eq!((status, &answer[16..24]), (TOO_SMALL.0, &4u64.to_le_bytes()[..]));
    assert_eq!(answer[32..36], KEPT.to_le_bytes());
    assert_eq!(guest.about(1, "shape", 0, &[0; 4]).0, NOT_FOUND.0);

    // The first name, with a buffer for a long one, and one too short for it.
    let ask = |size: u64| guest.call(2, &[&[0; 16][..], &size.to_le_bytes(), &[0; 64]].concat());
    let (status, answer) = ask(64);
    assert_eq!((status, &answer[..16], &answer[16..24]), (0, &OURS[..], &14u64.to_le_bytes()[..]));
    assert_eq!(answer[24..38], name);
    assert_eq!(ask(12).0, TOO_SMALL.0);

    let (status, room) = guest.call(4, &[&[0; 24][..], &KEPT.to_le_bytes(), &[0; 4]].concat());
    assert_eq!(status, 0);
    assert!(u64::from_le_bytes(room[..8].try_into().unwrap()) > 0x3_0000);
}

#[test]
fn the_firmware_s_limits_hold_until_the_next_start_whatever_the_guest_does() {
    let guest = Guest::new(file(&[]));
    guest.about(3, "Lock1A", KEPT, b"old");
    let policy = |lock: u8, name: &str| {
        let name: Vec<u8> = name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        let sizes = [44 + name.len() as u16, 44].map(u16::to_le_bytes).concat();
        let limits = [0, 8, 0, 0].map(u32::to_le_bytes).concat();
        let entry =
            [&0x1_0000u32.to_le_bytes()[..], &sizes, &OURS, &limits, &[lock, 0, 0, 0], &name].concat();
        let command = [&b"VCPC"[..], &1u32.to_le_bytes(), &3u32.to_le_bytes(), &[0; 8], &entry].concat();
        let (status, answer) = guest.send(POLICIES, &command);
        assert_eq!(status, 0);
        u64::from_le_bytes(answer[12..20].try_into().unwrap())
    };
    assert_eq!(policy(1, "Lock##"), 0);
    assert_eq!(policy(1, "Lock##"), ALREADY.0);
    assert_eq!(policy(2, "Once"), 0);
    assert_eq!(policy(7, "Kind"), INVALID.0);
    // They don't bind the firmware itself, until it says that others follow.
    assert_eq!(guest.about(3, "Lock1A", KEPT, b"still").0, 0);
    assert_eq!(guest.send(END_OF_DXE, &[0]).0, 0);
    assert_eq!(policy(0, "Late"), WRITE_PROTECTED.0);
    assert_eq!(guest.about(3, "Lock1A", KEPT, b"new").0, WRITE_PROTECTED.0);
    assert_eq!(guest.about(3, "Lock1A", 0, b"").0, WRITE_PROTECTED.0);
    assert_eq!(guest.about(3, "LockXY", KEPT, b"new").0, 0);
    assert_eq!(guest.about(3, "Once", KEPT, b"too large").0, INVALID.0);
    assert_eq!(guest.about(3, "Once", KEPT, b"1").0, 0);
    assert_eq!(guest.about(3, "Once", KEPT, b"2").0, WRITE_PROTECTED.0);

    // The guest can always reset the registers, and say what only the firmware should.
    assert_eq!(guest.send(EXIT_BOOT_SERVICES, &[0]).0, 0);
    guest.set_up();
    assert_eq!(policy(0, "Late"), WRITE_PROTECTED.0);
    assert_eq!(guest.about(3, "Lock1A", KEPT, b"new").0, WRITE_PROTECTED.0);
    assert_eq!(guest.about(3, "secret", NON_VOLATILE | BOOT_SERVICE, b"x").0, INVALID.0);

    MmioDevice::reset(&guest.vars);
    guest.set_up();
    assert_eq!(guest.about(3, "Lock1A", KEPT, b"new").0, 0);
    assert_eq!(guest.about(3, "secret", NON_VOLATILE | BOOT_SERVICE, b"x").0, 0);
}

#[test]
fn it_is_told_once_that_a_system_takes_over() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (guest, told) = (Guest::new(with_keys()), Arc::new(AtomicUsize::new(0)));
    let count = Arc::clone(&told);
    guest.vars.when_a_system_starts(move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    assert_eq!(guest.send(END_OF_DXE, &[0]).0, 0);
    assert_eq!(told.load(Ordering::SeqCst), 0);
    // The system can say it again itself.
    for _ in 0..2 {
        assert_eq!(guest.send(EXIT_BOOT_SERVICES, &[0]).0, 0);
        assert_eq!(told.load(Ordering::SeqCst), 1);
    }
    MmioDevice::reset(&guest.vars);
    guest.set_up();
    assert_eq!(guest.send(EXIT_BOOT_SERVICES, &[0]).0, 0);
    assert_eq!(told.load(Ordering::SeqCst), 2);
}

#[test]
fn a_message_that_is_nonsense_changes_nothing() {
    let file = with_keys();
    let guest = Guest::new(file.clone());
    let before = file.0.lock().unwrap().clone();
    let good = [
        &3u64.to_le_bytes()[..],
        &[0; 8],
        &OURS,
        &1u64.to_le_bytes(),
        &4u64.to_le_bytes(),
        &[7, 0, 0, 0],
        &[65, 0, 0, 0, 1],
    ];
    let good = good.concat();
    // Every size of theirs at every wrong value, and the message cut off everywhere.
    for end in 0..good.len() {
        guest.send(VARIABLES, &good[..end]);
        guest.send(POLICIES, &good[..end]);
        guest.send(OURS, &good[..end]);
    }
    for at in [32, 40] {
        for size in [0, 2, 3, 5, 6, 0x1_0000, u64::MAX - 40, u64::MAX, 1 << 63] {
            let mut message = good.clone();
            message[at..at + 8].copy_from_slice(&size.to_le_bytes());
            for function in 0..20u64 {
                message[..8].copy_from_slice(&function.to_le_bytes());
                if !(at == 32 && size == 0 || function == 3 && at == 40 && size == 4) {
                    guest.send(VARIABLES, &message);
                }
            }
        }
    }
    // A message outside of the memory, or longer than it says it may be.
    for (address, size) in
        [(0xf_fff0u64, 0x1_0000), (0xff_ffff_0000, 0x1_0000), (u64::MAX - 8, 0x1_0000), (BUFFER, 30)]
    {
        guest.vars.write(REG_SIZE, 4, size);
        guest.vars.write(REG_ADDRESS, 4, address & 0xffff_ffff);
        guest.vars.write(REG_ADDRESS_HIGH, 4, address >> 32);
        guest.vars.write(REG_COMMAND, 2, COMMAND_MESSAGE);
        assert_ne!(guest.vars.read(REG_COMMAND, 2), 0);
    }
    assert!(*file.0.lock().unwrap() == before);
    guest.set_up();
    assert_eq!(guest.send(VARIABLES, &good).0, 0);
    assert!(*file.0.lock().unwrap() != before, "the message they are made of is a good one");
}

/// A disk that is full until the test makes room.
struct Full(Bytes, Arc<AtomicBool>);

impl Medium for Full {
    fn read(&mut self) -> io::Result<Vec<u8>> {
        self.0.read()
    }

    fn write(&mut self, at: usize, bytes: &[u8]) -> io::Result<()> {
        if self.1.load(Ordering::Relaxed) {
            // It takes a part, as a disk may do.
            self.0.write(at, &bytes[..bytes.len() / 2])?;
            return Err(io::ErrorKind::StorageFull.into());
        }
        self.0.write(at, bytes)
    }

    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_file_that_can_t_be_written_is_said_and_written_once_it_can_be() {
    let (file, full) = (with_keys(), Arc::new(AtomicBool::new(false)));
    let store = Store::open(file.0.lock().unwrap().clone()).unwrap();
    let mut vars =
        Service::new(store, Full(file.clone(), full.clone()), check, SecureBoot::default()).unwrap();
    vars.set(OURS, "a", KEPT, b"before").unwrap();
    full.store(true, Ordering::Relaxed);
    assert_eq!(vars.set(OURS, "a", KEPT, b"refused"), Err(service::DEVICE_ERROR));
    assert_eq!(vars.set(OURS, "b", KEPT, b"refused"), Err(service::DEVICE_ERROR));
    assert_eq!(vars.set(OURS, "a", KEPT, b""), Err(service::DEVICE_ERROR));
    vars.set(OURS, "passing", BOOT_SERVICE, b"1").unwrap();
    // What the guest was told is what it sees, and what the next process finds.
    fn holds<M: Medium>(vars: &Service<M>, b: Result<&[u8], Refused>) {
        assert_eq!(value(vars, OURS, "a").unwrap(), b"before");
        assert_eq!(value(vars, OURS, "b"), b.map(<[u8]>::to_vec));
        assert_eq!(modes(vars), [[1], [0]]);
    }
    holds(&vars, Err(NOT_FOUND));
    holds(&service(&file), Err(NOT_FOUND));
    full.store(false, Ordering::Relaxed);
    vars.set(OURS, "b", KEPT, b"after").unwrap();
    holds(&vars, Ok(b"after"));
    holds(&service(&file), Ok(b"after"));
}
