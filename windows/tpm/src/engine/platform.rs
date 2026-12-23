// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What TCG's code asks of the platform it runs on, but for its memory. The names and what they mean are from its
//! `tpm_to_platform_interface.h` and the prototypes beside it.

use std::ffi::{CStr, c_char, c_int};
use std::ptr::null_mut;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

const TPM_RC_SUCCESS: u32 = 0;
const TPM_RC_FAILURE: u32 = 0x101;
/// There is nothing under this handle.
const TPM_RC_NO_RESULT: u32 = 0x154;

static LOCALITY: AtomicU8 = AtomicU8::new(0);
static CANCEL: AtomicBool = AtomicBool::new(false);
/// Each is asked for once after the power came on.
static POWER_LOST: AtomicBool = AtomicBool::new(false);
static TIMER_RESET: AtomicBool = AtomicBool::new(false);
static STARTED: Mutex<Option<Instant>> = Mutex::new(None);

pub(super) fn cancel() -> &'static AtomicBool {
    &CANCEL
}

pub(super) fn set_locality(locality: u8) {
    LOCALITY.store(locality, Ordering::Relaxed);
}

/// Each reset of the machine counts as one that took the power too: the TPM then reads its memory again, and
/// nothing of the time before is left in it.
pub(super) fn power_on() {
    LOCALITY.store(0, Ordering::Relaxed);
    POWER_LOST.store(true, Ordering::Relaxed);
    TIMER_RESET.store(true, Ordering::Relaxed);
    *STARTED.lock().unwrap() = Some(Instant::now());
}

#[unsafe(no_mangle)]
extern "C" fn _plat__IsCanceled() -> c_int {
    CANCEL.load(Ordering::Acquire).into()
}

#[unsafe(no_mangle)]
extern "C" fn _plat__LocalityGet() -> u8 {
    LOCALITY.load(Ordering::Relaxed)
}

#[unsafe(no_mangle)]
extern "C" fn _plat__WasPowerLost() -> c_int {
    POWER_LOST.swap(false, Ordering::Relaxed).into()
}

/// Milliseconds since the power came on.
#[unsafe(no_mangle)]
extern "C" fn _plat__TimerRead() -> u64 {
    STARTED.lock().unwrap().map_or(0, |started| started.elapsed().as_millis() as u64)
}

#[unsafe(no_mangle)]
extern "C" fn _plat__TimerWasReset() -> c_int {
    TIMER_RESET.swap(false, Ordering::Relaxed).into()
}

/// It goes on while the machine is paused.
#[unsafe(no_mangle)]
extern "C" fn _plat__TimerWasStopped() -> c_int {
    0
}

/// For a TPM whose oscillator is off. The host's clock is as good as it gets.
#[unsafe(no_mangle)]
extern "C" fn _plat__ClockRateAdjust(_step: c_int) {}

/// Windows' own generator, which every process already has: Rust's library uses it too. It can't fail.
pub(super) fn random(into: &mut [u8]) {
    #[link(name = "bcryptprimitives", kind = "raw-dylib")]
    unsafe extern "system" {
        fn ProcessPrng(data: *mut u8, size: usize) -> i32;
    }
    // SAFETY: the slice is there and as long as it is said to be.
    let filled = unsafe { ProcessPrng(into.as_mut_ptr(), into.len()) };
    assert_eq!(filled, 1, "Windows has no random numbers");
}

/// Returns how much it gave, which is all that was asked for. TCG's code asks for nothing once, to have a weaker
/// source than this get ready.
#[unsafe(no_mangle)]
extern "C" fn _plat__GetEntropy(entropy: *mut u8, amount: u32) -> i32 {
    if amount == 0 {
        return 0;
    }
    if entropy.is_null() {
        return -1;
    }
    // SAFETY: it isn't null, and the caller has `amount` bytes there.
    random(unsafe { std::slice::from_raw_parts_mut(entropy, amount as usize) });
    amount as i32
}

/// Nobody can press a button on this machine for its TPM. The firmware asks in its own way and proves that with
/// the platform's password.
#[unsafe(no_mangle)]
extern "C" fn _plat__PhysicalPresenceAsserted() -> c_int {
    0
}

/// Four letters as the TPM's properties have them.
const fn letters(text: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*text)
}

/// The same as our built-in TPM's. It isn't in TCG's list of vendors, and must not be taken for one that is.
#[unsafe(no_mangle)]
extern "C" fn _plat__GetManufacturerCapabilityCode() -> u32 {
    letters(b"GHST")
}

#[unsafe(no_mangle)]
extern "C" fn _plat__GetVendorCapabilityCode(index: c_int) -> u32 {
    match index {
        1 => letters(b"Gues"),
        2 => letters(b"thou"),
        3 => letters(b"se T"),
        4 => letters(b"PM\0\0"),
        _ => 0,
    }
}

#[unsafe(no_mangle)]
extern "C" fn _plat__GetVendorTpmType() -> u32 {
    1
}

/// The version of TCG's code that this is made from, as its own platform has it. A guest may take another version
/// for a TPM whose firmware was replaced, so this changes only with that code.
#[unsafe(no_mangle)]
extern "C" fn _plat__GetTpmFirmwareVersionHigh() -> u32 {
    0x2025_0320
}

#[unsafe(no_mangle)]
extern "C" fn _plat__GetTpmFirmwareVersionLow() -> u32 {
    0
}

#[unsafe(no_mangle)]
extern "C" fn _plat__GetTpmFirmwareSvn() -> u16 {
    0
}

#[unsafe(no_mangle)]
extern "C" fn _plat__GetTpmFirmwareMaxSvn() -> u16 {
    0
}

/// `SPEC_CAPABILITY_VALUE`
#[repr(C)]
struct Specifications {
    level: u32,
    version: u32,
    year: u32,
    day: u32,
    platform_family: u32,
    platform_level: u32,
    platform_revision: u32,
    platform_year: u32,
    platform_day: u32,
}

/// Version 1.84 of the TPM 2.0 library, of 20 March 2025, and version 1.05 of TCG's profile for PCs.
#[unsafe(no_mangle)]
extern "C" fn _plat_GetSpecCapabilityValue(into: *mut Specifications) {
    let specifications = Specifications {
        level: 0,
        version: 184,
        year: 2025,
        day: 79,
        platform_family: 1,
        platform_level: 0,
        platform_revision: 0x105,
        platform_year: 0,
        platform_day: 0,
    };
    // SAFETY: the caller has room for one there.
    unsafe { into.write(specifications) }
}

/// Which algorithms are tested before they are first used. All that TCG's code has a test for.
#[unsafe(no_mangle)]
extern "C" fn _plat_GetEnabledSelfTest(_all: u8, _to_test: *mut u8, _size: usize) {}

/// What a maker writes into a TPM for itself. There is nothing.
#[unsafe(no_mangle)]
extern "C" fn _plat__GetPlatformManufactureData(into: *mut u8, size: u32) {
    if size != 0 {
        // SAFETY: the caller has `size` bytes there.
        unsafe { into.write_bytes(0xff, size as usize) }
    }
}

#[unsafe(no_mangle)]
extern "C" fn _plat__TearDown() {}

// Why the TPM failed. It answers TPM_RC_FAILURE to nearly everything from then on, until the next reset.
static FAILED: AtomicBool = AtomicBool::new(false);
static FUNCTION: AtomicPtr<c_char> = AtomicPtr::new(null_mut());
static LINE: AtomicU32 = AtomicU32::new(0);
static LOCATION: AtomicU64 = AtomicU64::new(0);
static CODE: AtomicU32 = AtomicU32::new(0);

pub(super) fn failed() -> bool {
    FAILED.load(Ordering::Relaxed)
}

#[unsafe(no_mangle)]
extern "C" fn _plat__StartTpmInit() {
    FAILED.store(false, Ordering::Relaxed);
    FUNCTION.store(null_mut(), Ordering::Relaxed);
    LINE.store(0, Ordering::Relaxed);
    LOCATION.store(0, Ordering::Relaxed);
    CODE.store(0, Ordering::Relaxed);
}

#[unsafe(no_mangle)]
extern "C" fn _plat__EndOkTpmInit() {}

/// The first time counts. What fails after that fails because of it.
#[unsafe(no_mangle)]
extern "C" fn _plat__Fail(function: *const c_char, line: c_int, location: u64, code: c_int) {
    if FAILED.swap(true, Ordering::Relaxed) {
        return;
    }
    FUNCTION.store(function.cast_mut(), Ordering::Relaxed);
    LINE.store(line as u32, Ordering::Relaxed);
    LOCATION.store(location, Ordering::Relaxed);
    CODE.store(code as u32, Ordering::Relaxed);
    let name = if function.is_null() {
        "?".into()
    } else {
        // SAFETY: it is the name that the compiler gave the function that failed, which stays where it is.
        unsafe { CStr::from_ptr(function) }.to_string_lossy()
    };
    eprintln!(
        "guesthouse-tpm: the TPM stops until the machine is reset: error {code} in {name}, line {line}"
    );
}

#[unsafe(no_mangle)]
extern "C" fn _plat__InFailureMode() -> c_int {
    failed().into()
}

#[unsafe(no_mangle)]
extern "C" fn _plat__GetFailureCode() -> u32 {
    CODE.load(Ordering::Relaxed)
}

#[unsafe(no_mangle)]
extern "C" fn _plat__GetFailureLocation() -> u64 {
    LOCATION.load(Ordering::Relaxed)
}

#[unsafe(no_mangle)]
extern "C" fn _plat__GetFailureFunctionName() -> *const c_char {
    FUNCTION.load(Ordering::Relaxed)
}

#[unsafe(no_mangle)]
extern "C" fn _plat__GetFailureLine() -> u32 {
    LINE.load(Ordering::Relaxed)
}

/// Which localities may do something, a bit for each.
type Localities = u32;
const NOBODY: Localities = 0;
const ALL: Localities = 0x1f;

/// What a PCR is like, as TCG's `PCR_Attributes` has it in one word.
const fn pcr(lives_through_sleep: bool, own_group: bool, resets: Localities, extends: Localities) -> u32 {
    let group = own_group as u32;
    // Those with a group also don't count in the counter of all changes, and can have a password or a policy.
    lives_through_sleep as u32 | group << 1 | group << 2 | group << 5 | resets << 8 | extends << 13
}

/// Of the 24 PCRs of a PC, as TCG's profile for PCs has them.
const fn attributes(number: u32) -> u32 {
    match number {
        // The firmware's and the system's: only a reset of the machine clears them.
        0..16 => pcr(true, false, NOBODY, ALL),
        // For trying things out, and for programs.
        16 | 23 => pcr(false, false, 0x0f, ALL),
        // For a start of the system that is measured while it runs. Nothing here can begin one, as that takes
        // locality 4.
        17 | 18 => pcr(false, false, 0x10, 0x1c),
        19 => pcr(false, false, 0x10, 0x0c),
        20 => pcr(false, true, 0x14, 0x0e),
        21 | 22 => pcr(false, true, 0x14, 0x04),
        _ => pcr(false, false, NOBODY, NOBODY),
    }
}

const PCRS: u32 = 24;

#[unsafe(no_mangle)]
extern "C" fn _platPcr__NumberOfPcrs() -> u32 {
    PCRS
}

#[unsafe(no_mangle)]
extern "C" fn _platPcr__GetPcrInitializationAttributes(number: u32) -> u32 {
    attributes(number)
}

/// Only SHA-256's PCRs are there in a new TPM. The guest's firmware can have the others with PCR_Allocate, but what
/// measures into SHA-1 alone proves nothing any more.
#[unsafe(no_mangle)]
extern "C" fn _platPcr_IsPcrBankDefaultActive(algorithm: u16) -> c_int {
    const SHA256: u16 = 0x000b;
    (algorithm == SHA256).into()
}

/// Zeros, or ones where only a measured start of the system makes it zero. PCR 0 says from where the TPM was
/// started.
#[unsafe(no_mangle)]
extern "C" fn _platPcr__GetInitialValueForPcr(
    number: u32,
    algorithm: u16,
    locality: u8,
    into: *mut u8,
    room: u16,
    length: *mut u16,
) -> u32 {
    let size = match algorithm {
        0x0004 => 20, // SHA-1
        0x000b => 32, // SHA-256
        0x000c => 48, // SHA-384
        _ => return TPM_RC_FAILURE,
    };
    if number >= PCRS || room < size || into.is_null() || length.is_null() {
        return TPM_RC_FAILURE;
    }
    let started_later = attributes(number) >> 8 & 0x10 != 0;
    // SAFETY: neither is null, and the caller has `room` bytes there, which is enough.
    unsafe {
        into.write_bytes(if started_later { 0xff } else { 0 }, size.into());
        if number == 0 {
            into.add(usize::from(size) - 1).write(locality);
        }
        length.write(size);
    }
    TPM_RC_SUCCESS
}

// NV indexes that are made up when they are read, such as certificates. There are none: a TPM like this one has no
// maker who could vouch for it.

#[unsafe(no_mangle)]
extern "C" fn _plat__IsNvVirtualIndex(_handle: u32) -> c_int {
    0
}

#[unsafe(no_mangle)]
extern "C" fn _plat__NvOperationAcceptsVirtualHandles(_command: u32) -> c_int {
    0
}

#[unsafe(no_mangle)]
extern "C" fn _plat__NvVirtual_CapGetIndex(_handle: u32, _count: u32, _list: *mut u8) -> u8 {
    0
}

#[unsafe(no_mangle)]
extern "C" fn _plat__NvVirtual_PopulateNvIndexInfo(_handle: u32, _public: *mut u8, _auth: *mut u8) -> u32 {
    TPM_RC_NO_RESULT
}

#[unsafe(no_mangle)]
extern "C" fn _plat__NvVirtual_Read(_given: *const u8, _answer: *mut u8) -> u32 {
    TPM_RC_NO_RESULT
}

#[unsafe(no_mangle)]
extern "C" fn _plat__NvVirtual_ReadPublic(_given: *const u8, _answer: *mut u8) -> u32 {
    TPM_RC_NO_RESULT
}
