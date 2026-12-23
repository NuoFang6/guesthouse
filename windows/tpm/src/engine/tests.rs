// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! TCG's own commands, given to the TPM as the VMM gives it a guest's.

mod state;

use guesthouse_tpm::guest::*;
use guesthouse_tpm::state::disk::Disk;
use guesthouse_tpm::state::{Kind, StateFile};

use super::*;

/// Everything it sends comes while it has locality 0.
impl Guest for Engine {
    fn send(&mut self, command: &[u8]) -> Vec<u8> {
        self.run(0, command)
    }
}

/// The state of a TPM that was never started.
fn nothing() -> Disk {
    Disk::new(Kind::Full, b"")
}

/// The TPM's process starts, for the first time or again.
fn start(disk: &Disk) -> Engine {
    let (file, found) = StateFile::over(Box::new(disk.clone()), Kind::Full).unwrap();
    Engine::start(file, found).unwrap()
}

/// The same, and the guest's firmware begins.
fn started(disk: &Disk) -> Engine {
    let mut tpm = start(disk);
    tpm.startup(CLEAR).unwrap();
    tpm
}

#[test]
fn it_starts_and_passes_its_own_tests() {
    let mut tpm = start(&nothing());
    assert_eq!(tpm.ask(0x17b, &[], &[], bytes().u16(8)), Err(INITIALIZE));
    tpm.startup(CLEAR).unwrap();
    tpm.ask(0x143, &[], &[], bytes().u8(1)).unwrap();
    // TPM2_GetTestResult, whose code is after what the vendor has to say.
    let result = tpm.ask(0x17c, &[], &[], bytes()).unwrap();
    let mut result = Answer(&result);
    result.sized();
    assert_eq!(result.u32(), 0);
    assert_eq!(tpm.startup(CLEAR), Err(INITIALIZE));
    assert!(tpm.saved());
}

/// Nobody can know another machine's keys, whoever made this program.
#[test]
fn every_new_tpm_has_an_identity_of_its_own() {
    let mut keys = Vec::new();
    for _ in 0..3 {
        let disk = nothing();
        let identity = |tpm: &mut Engine| {
            [
                (ENDORSEMENT, endorsement_template()),
                (OWNER, storage_template()),
                (PLATFORM, storage_template()),
            ]
            .map(|(hierarchy, template)| {
                let (handle, public) = tpm.primary(hierarchy, &template).unwrap();
                tpm.flush(handle);
                public
            })
        };
        let first = identity(&mut started(&disk));
        // It keeps it, and doesn't make it up again.
        assert!(identity(&mut started(&disk)) == first);
        keys.extend(first);
    }
    let all = keys.len();
    keys.sort();
    keys.dedup();
    assert_eq!((keys.len(), all), (9, 9), "two TPMs, or two hierarchies, have the same key");
}

/// The generator's state is in the file. Without new randomness at each start, two copies of a machine would make
/// the same keys and nonces.
#[test]
fn two_starts_from_one_state_make_different_random_numbers() {
    let disk = nothing();
    drop(started(&disk));
    let copy = disk.cached();
    let random = |disk: &Disk| started(disk).ask(0x17b, &[], &[], bytes().u16(32)).unwrap();
    let numbers = [random(&Disk::of(copy.clone())), random(&Disk::of(copy)), random(&disk)];
    assert!(numbers[0] != numbers[1] && numbers[1] != numbers[2] && numbers[0] != numbers[2]);
}

/// What Windows 11 and the firmware look at. The numbers are TCG's, from its profile for PCs as far as I know it.
#[test]
fn it_is_what_a_pc_expects() {
    let mut tpm = started(&nothing());
    let property = |tpm: &mut Engine, which| tpm.property(which).unwrap_or_else(|| panic!("{which:x}"));
    // "2.0" at level 0, version 1.84.
    assert_eq!(property(&mut tpm, 0x100), u32::from_be_bytes(*b"2.0\0"));
    assert_eq!([0x101, 0x102].map(|which| property(&mut tpm, which)), [0, 184]);
    // A maker that isn't in TCG's list, and no claim to be one that is.
    assert_eq!(property(&mut tpm, 0x105), u32::from_be_bytes(*b"GHST"));
    // For PCs.
    assert_eq!(property(&mut tpm, 0x123), 1);
    // At least 3 keys and 3 sessions at once, 64 sessions, 24 PCRs, indexes of 2 KiB, and commands of 4 KiB but
    // for the registers.
    for (which, least) in [(0x10e, 3), (0x110, 3), (0x111, 64), (0x112, 24), (0x117, 2048), (0x11e, 3968)] {
        assert!(property(&mut tpm, which) >= least, "{which:x}");
    }
    // Room for that many keys that stay, and none of the maker's own commands.
    assert!(property(&mut tpm, 0x209) >= 24);
    assert_eq!(property(&mut tpm, 0x12b), 0);

    let algorithms = tpm.capability(0, 0, 200);
    let mut answer = Answer(&algorithms);
    let algorithms: Vec<_> = (0..answer.u32()).map(|_| (answer.u16(), answer.u32()).0).collect();
    // RSA, SHA-1, HMAC, AES, SHA-256, SHA-384, RSASSA, RSAES, RSAPSS, OAEP, ECDSA, ECDH, ECC and CFB.
    for needed in [1, 4, 5, 6, 0x0b, 0x0c, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x23, 0x43] {
        assert!(algorithms.contains(&needed), "{needed:x} in {algorithms:x?}");
    }
    // P-256 and P-384.
    assert_eq!(tpm.capability(8, 0, 200), bytes().u32(2).u16(3).u16(4).0);
    // The PCRs of SHA-256 are there. Those of SHA-1 and SHA-384 could be, and aren't.
    let banks =
        bytes().u32(3).u16(4).u8(3).raw(&[0; 3]).u16(0x0b).u8(3).raw(&[0xff; 3]).u16(0x0c).u8(3).raw(&[0; 3]);
    assert_eq!(tpm.capability(5, 0, 200), banks.0);

    let commands = tpm.capability(2, 0, 254);
    let mut answer = Answer(&commands);
    let commands: Vec<_> = (0..answer.u32()).map(|_| answer.u32()).collect();
    // None of a vendor's, which is where the simulator has its own.
    assert!(commands.iter().all(|attributes| attributes >> 29 & 1 == 0));
    assert!(commands.len() > 100);
}

/// 17 to 22 belong to a start of the system that is measured while it runs. Locality 4 would begin one by other
/// means than a command, and the VMM has none.
#[test]
fn pcrs_do_what_their_locality_lets_them() {
    let mut tpm = started(&nothing());
    for pcr in 0..24 {
        let first = if (17..=22).contains(&pcr) { [0xff; 32] } else { [0; 32] };
        assert_eq!(tpm.pcr(pcr), first, "{pcr}");
        let from_the_system = !(17..=22).contains(&pcr);
        assert_eq!(tpm.extend(pcr, &[1; 32]).is_ok(), from_the_system, "{pcr}");
        assert_eq!(tpm.pcr(pcr) != first, from_the_system, "{pcr}");
        let reset = command(0x13d, &[pcr], &[ANYBODY], &[]);
        let may = |tpm: &mut Engine, locality| answered(&tpm.run(locality, &reset)).0 == 0;
        assert_eq!(may(&mut tpm, 0), [16, 23].contains(&pcr), "{pcr}");
        assert!(!may(&mut tpm, 4), "{pcr}");
        let by_what_starts = [16, 20, 21, 22, 23].contains(&pcr);
        assert_eq!(may(&mut tpm, 2), by_what_starts, "{pcr}");
        assert_eq!(tpm.pcr(pcr) == [0; 32], by_what_starts, "{pcr}");
    }
    // Whoever starts the TPM from locality 3 can be told from who does from 0.
    tpm.reset();
    assert_eq!(answered(&tpm.run(3, &command(0x144, &[], &[], &[0, 0]))).0, 0);
    assert_eq!(tpm.pcr(0)[31], 3);
}

#[test]
fn a_key_that_takes_long_can_be_cancelled() {
    let mut tpm = started(&nothing());
    // Other keys than the endorsement key, as each has its own size of work: 16 of them take seconds.
    let long = || {
        (0..16u8).map(|n| {
            let mut template = endorsement_template();
            let at = template.len() - 1;
            template[at] = n;
            template
        })
    };
    let begin = std::time::Instant::now();
    for template in long() {
        let (key, _) = tpm.primary(NULL, &template).unwrap();
        tpm.flush(key);
    }
    let whole = begin.elapsed();
    let begin = std::time::Instant::now();
    super::cancel().store(true, std::sync::atomic::Ordering::Release);
    let results: Vec<_> = long().map(|template| tpm.primary(NULL, &template).map(drop)).collect();
    super::cancel().store(false, std::sync::atomic::Ordering::Release);
    assert!(results.iter().all(|result| *result == Err(CANCELED)), "{results:x?}");
    assert!(begin.elapsed() < whole / 4, "{:?} of {whole:?}", begin.elapsed());
    tpm.storage_key();
}

/// Whatever a guest writes, there is an answer, and the TPM still works after it.
#[test]
fn nonsense_is_answered() {
    let mut tpm = started(&nothing());
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 32) as u32
    };
    let handles =
        [OWNER, NULL, LOCKOUT, PLATFORM, 0, 0x8000_0000, 0x0300_0000, 0x0200_0000, 0x0100_0001, u32::MAX];
    for round in 0..60_000 {
        let code = 0x11f + random() % 0x90;
        let mut body = bytes();
        for _ in 0..random() % 4 {
            body = body.u32(handles[random() as usize % handles.len()]);
        }
        let by: &[By<'_>] = [&[][..], &[ANYBODY], &[ANYBODY, ANYBODY]][random() as usize % 3];
        let mut rest: Vec<u8> = (0..random() % 80).map(|_| random() as u8 >> (random() % 8)).collect();
        if round % 50 == 0 {
            rest.resize(3000, round as u8);
        }
        let handles: Vec<u32> = body.0.chunks(4).map(|handle| Answer(handle).u32()).collect();
        let mut request = command(code, &handles, by, &rest);
        if random() % 8 == 0 {
            let at = random() as usize % request.len();
            request[at] = random() as u8;
        }
        if random() % 16 == 0 {
            request.truncate(random() as usize % request.len());
        }
        answered(&tpm.run((random() % 5) as u8, &request));
        assert!(!platform::failed(), "{request:02x?}");
    }
    tpm.reset();
    tpm.startup(CLEAR).unwrap();
    tpm.storage_key();
}

/// TCG's advisory for CVE-2025-2884, as far as we know it, is about a key for HMACs that is told to sign as another
/// kind of key would.
#[test]
fn a_key_for_hmacs_signs_no_other_way() {
    const HMAC: u16 = 5;
    let mut tpm = started(&nothing());
    // For both uses, as only then a key needn't say how it signs.
    let key = bytes().u16(8).u16(0x0b).u32(0x0006_0072).sized(b"").u16(0x10).sized(b"").0;
    let (key, _) = tpm.primary(NULL, &key).unwrap();
    let mut sign = |scheme: &[u8]| {
        // No ticket, as the key isn't restricted.
        let ticket = bytes().u16(0x8024).u32(NULL).sized(b"").0;
        tpm.ask(0x15d, &[key], &[ANYBODY], bytes().sized(&[7; 32]).raw(scheme).raw(&ticket))
    };
    assert!(sign(&bytes().u16(HMAC).u16(0x0b).0).is_ok());
    let others = [0x14, 0x16, 0x18, 0x1a, 0x1b, 0x1c]
        .into_iter()
        .flat_map(|scheme| [4u16, 0x0b, 0x0c, 0x10].map(|hash| bytes().u16(scheme).u16(hash)));
    // The third kind has a count too.
    for scheme in others.flat_map(|scheme| [scheme.clone(), scheme.u16(1)]) {
        let code = sign(&scheme.0).unwrap_err();
        assert!(code != FAILURE, "{:x?}", scheme.0);
    }
    assert!(sign(&bytes().u16(HMAC).u16(0x0b).0).is_ok());
}
