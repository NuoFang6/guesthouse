// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use guesthouse_firmware_store::keys::{Signed, append, are_good};
use guesthouse_firmware_store::{Guid, SECURITY_DATABASE};

use super::*;
use crate::random::{Random, setting};
use crate::skipped::skipped;

const CONTENT: &[u8] = b"what is signed";

/// Made by `vectors.ps1` beside it.
fn vector(name: &str) -> Vec<u8> {
    let mut lines = include_str!("vectors.txt").lines().filter_map(|line| line.split_once(' '));
    let (_, hex) = lines.find(|(other, _)| *other == name).unwrap();
    hex.as_bytes()
        .chunks(2)
        .map(|two| u8::from_str_radix(std::str::from_utf8(two).unwrap(), 16).unwrap())
        .collect()
}

fn by_key(name: &str, issued: bool) -> bool {
    is_signed_by(&vector(name), CONTENT, &vector("key"), issued)
}

#[test]
fn a_signature_by_the_key_or_one_it_signed_counts() {
    for name in ["by_key", "by_key_sha384"] {
        assert!(by_key(name, false), "{name}");
        assert!(by_key(name, true), "{name}");
    }
    for name in ["by_between", "by_last"] {
        assert!(by_key(name, true), "{name}");
        assert!(!by_key(name, false), "{name}");
    }
}

#[test]
fn no_other_signature_counts() {
    for name in ["by_key_sha1", "by_two", "by_last_alone", "by_beyond", "by_false_key", "by_false_last"] {
        assert!(!by_key(name, false), "{name}");
        assert!(!by_key(name, true), "{name}");
    }
}

/// Windows would hash that first, and then what the change really is.
#[test]
fn a_signature_with_content_of_its_own_does_not_count() {
    let whole = vector("by_key");
    let (_, inner, _) = element(&whole).unwrap();
    let bare = match inner.strip_prefix(&SIGNED_DATA) {
        Some(rest) => element(rest).unwrap().1.to_vec(),
        None => whole,
    };
    let wrapped = |bare: &[u8]| der(0x30, &[&SIGNED_DATA[..], &der(0xa0, bare)].concat());
    let key = vector("key");
    for good in [bare.clone(), wrapped(&bare)] {
        assert!(is_signed_by(&good, CONTENT, &key, false));
    }
    let (_, sequence, _) = element(&bare).unwrap();
    let at = sequence.windows(DETACHED.len()).position(|part| part == DETACHED).unwrap();
    for split in [0, 1, 8, CONTENT.len()] {
        let (inside, given) = CONTENT.split_at(split);
        let content = der(0x30, &[&DETACHED[2..], &der(0xa0, &der(0x04, inside))].concat());
        let moved = der(0x30, &[&sequence[..at], &content, &sequence[at + DETACHED.len()..]].concat());
        for signature in [wrapped(&moved), moved] {
            assert!(!is_signed_by(&signature, given, &key, false), "{split}");
            assert!(!is_signed_by(&signature, given, &key, true), "{split}");
        }
    }
}

#[test]
fn a_changed_signature_or_content_does_not_count() {
    let (key, good) = (vector("key"), vector("by_last"));
    assert!(!is_signed_by(&good, b"what is signeD", &key, true));
    assert!(!is_signed_by(&good, b"", &key, true));
    assert!(!is_signed_by(&good, CONTENT, &[], true));
    assert!(!is_signed_by(&[], CONTENT, &key, true));
    // The signature itself is at the end.
    for from_end in [1, 100, 256] {
        let mut bad = good.clone();
        let at = bad.len() - from_end;
        bad[at] ^= 1;
        assert!(!is_signed_by(&bad, CONTENT, &key, true), "{from_end}");
    }
    for end in (0..good.len()).step_by(37) {
        assert!(!is_signed_by(&good[..end], CONTENT, &key, true), "{end}");
    }
}

/// Changed at random places, a signature never counts for anything but what it was made for, and nothing ends this
/// process. Windows takes the certificates and the message apart, so they are what is changed most.
#[test]
fn a_random_change_makes_no_signature_good() {
    let (mut random, key) = (Random(setting("FUZZ_SEED", 1)), vector("key"));
    let mut still_good = 0;
    for _ in 0..100 * setting("FUZZ_ROUNDS", 40) {
        let name =
            ["by_key", "by_key_sha384", "by_between", "by_last", "by_beyond", "by_two"][random.below(6)];
        let (mut signature, mut key) = (vector(name), key.clone());
        random.spoil(&mut signature);
        if random.below(8) == 0 {
            random.spoil(&mut key);
        }
        for issued in [false, true] {
            assert!(!is_signed_by(&signature, b"something else", &key, issued), "{name}");
            let good = is_signed_by(&signature, CONTENT, &key, issued);
            assert!(
                !good || name.starts_with("by_key") || (issued && ["by_between", "by_last"].contains(&name))
            );
            still_good += usize::from(good);
        }
        let noise: Vec<u8> = (0..random.below(600)).map(|_| random.next() as u8).collect();
        assert!(!is_signed_by(&noise, CONTENT, &key, true));
    }
    assert!(still_good > 100, "{still_good}");
}

/// The certificates in a signature that may sign others.
fn issuers(signature: &[u8]) -> Vec<Vec<u8>> {
    let element = |at: usize| match signature[at..] {
        // Windows also takes the part inside of it that is signed, which begins with a version.
        [0x30, 0x82, high, low, 0x30, ..] => {
            signature.get(at..at + 4 + usize::from(u16::from_be_bytes([high, low])))
        }
        _ => None,
    };
    let mut found = Vec::new();
    for der in (0..signature.len()).filter_map(element) {
        if Certificate::read(der).is_some_and(|certificate| certificate.may_sign_others()) {
            found.push(der.to_vec());
        }
    }
    found
}

/// Windows has the changes it sends to the firmware on every PC, signed by Microsoft.
#[test]
fn the_changes_windows_sends_are_signed_by_microsoft_s_key() {
    let folder = std::path::Path::new(r"C:\Windows\System32\SecureBootUpdates");
    let mut seen = 0;
    for (file, name) in [
        ("dbxupdate.bin", "dbx"),
        ("DBUpdateOROM2023.bin", "db"),
        ("DBXUpdateSVN.bin", "dbx"),
        ("DBUpdate1P2023.bin", "db"),
        ("DBUpdate3P2023.bin", "db"),
    ] {
        let Ok(bytes) = std::fs::read(folder.join(file)) else { continue };
        let change = Signed::read(&bytes).unwrap();
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        // To be added, and with the four attributes such variables have.
        let attributes = 0x67u32.to_le_bytes();
        let vendor: Guid = SECURITY_DATABASE;
        let content = [&name, &vendor[..], &attributes, &change.time.0, change.value].concat();
        let keys = issuers(change.signature);
        assert_eq!(keys.len(), 1, "{file}");
        assert!(is_signed_by(change.signature, &content, &keys[0], true), "{file}");
        assert!(!is_signed_by(change.signature, &content, &keys[0], false), "{file}");
        assert!(!is_signed_by(change.signature, &content, &vector("key"), true), "{file}");
        assert!(!is_signed_by(change.signature, &content[1..], &keys[0], true), "{file}");
        assert!(are_good(change.value, false), "{file}");
        assert_eq!(append(change.value, change.value).unwrap(), change.value, "{file}");
        seen += 1;
    }
    if seen == 0 {
        skipped(&format!("{} has none of the files", folder.display()));
    }
}
