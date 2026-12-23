// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What may be done with a variable, and by whom: the rules of chapters 8.2 and 32 of the UEFI specification.
//!
//! The firmware runs in the guest, and so does everything that could attack it. So nothing here believes that a
//! request comes from the firmware. What only the firmware may do ends when it starts the first program that
//! isn't its own, and begins again only when the machine restarts.

use std::io;

use guesthouse_firmware_store::change::{Medium, size};
use guesthouse_firmware_store::keys::{Signed, append, are_good, certificates};
use guesthouse_firmware_store::{
    BOOT_SERVICE, GLOBAL, Guid, NON_VOLATILE, RUNTIME, SECURITY_DATABASE, Store, TIME_BASED_AUTHENTICATED,
    Time, Variable, guid,
};

use super::names;
use super::policy::Policies;
use crate::machine::SecureBoot;

/// An `EFI_STATUS` that is an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Refused(pub u64);

const fn error(code: u64) -> Refused {
    Refused(1 << 63 | code)
}

pub(super) const INVALID: Refused = error(2);
pub(super) const UNSUPPORTED: Refused = error(3);
pub(super) const TOO_SMALL: Refused = error(5);
pub(super) const DEVICE_ERROR: Refused = error(7);
pub(super) const WRITE_PROTECTED: Refused = error(8);
pub(super) const NO_ROOM: Refused = error(9);
pub(super) const NOT_FOUND: Refused = error(14);
pub(super) const DENIED: Refused = error(15);
pub(super) const ALREADY: Refused = error(20);
pub(super) const VIOLATION: Refused = error(26);

/// `EFI_VARIABLE_APPEND_WRITE`. Part of a request, never of a variable.
const APPEND: u32 = 1 << 6;
/// The largest variable with its name. Microsoft's list of revoked programs is the largest there is, and has
/// 17 KiB as this is written.
pub(super) const MOST_BYTES: usize = 0xc000;
/// What an operating system must leave free, so that the firmware can still write what it needs to start.
const FIRMWARE_SHARE: usize = 0x4000;
/// What there is for variables that go when the machine restarts.
const PASSING_ROOM: usize = 0x4_0000;

/// EDK2's `gEfiSecureBootEnableDisableGuid`: whether Secure Boot is wanted, beside the keys. The host says that.
const ENABLE_VENDOR: Guid =
    guid(0xf0a3_0bc7, 0xaf08, 0x4556, [0x99, 0xc4, 0x00, 0x10, 0x09, 0xc9, 0x3a, 0x44]);
const ENABLE: &str = "SecureBootEnable";
/// EDK2's `gEfiCustomModeEnableGuid`: set by the firmware's own setup screen while its user changes keys.
const CUSTOM_VENDOR: Guid =
    guid(0xc076_ec0c, 0x7028, 0x4399, [0xa0, 0x72, 0x71, 0xee, 0x5c, 0x44, 0x8b, 0x9f]);
const CUSTOM: &str = "CustomMode";
/// `EFI_CERT_SHA256_GUID`, `EFI_CERT_RSA2048_GUID`, `EFI_CERT_X509_GUID` and `EFI_CERT_X509_SHA256_GUID`.
const SIGNATURE_KINDS: [Guid; 4] = [
    guid(0xc1c4_1626, 0x504c, 0x4092, [0xac, 0xa9, 0x41, 0xf9, 0x36, 0x93, 0x43, 0x28]),
    guid(0x3c57_66e8, 0x269c, 0x4e34, [0xaa, 0x14, 0xed, 0x77, 0x6e, 0x85, 0xb3, 0xb6]),
    guid(0xa5c0_59a1, 0x94e4, 0x4aa7, [0x87, 0xb5, 0xab, 0x15, 0x5c, 0x2b, 0xf0, 0x72]),
    guid(0x3bd2_a492, 0x96c0, 0x4079, [0xb4, 0x20, 0xfc, 0xf9, 0x8e, 0xf1, 0x03, 0xed]),
];

/// How far the machine's start is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Phase {
    /// Only the firmware's own code has run.
    Firmware,
    /// It has started a program, or is about to. Its own setup screen is one too, and nothing here can tell that from
    /// somebody else's.
    Programs,
    /// The operating system has ended the firmware's boot services.
    System,
}

/// Whose key a change has to be signed with.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Signer {
    /// The platform key itself.
    Platform,
    /// A key exchange key, or a certificate it signed. The platform key too.
    Exchange,
}

/// Whether `signature` is one of `content` by the holder of `certificate`, or, if `issued` allows that, of a
/// certificate that one signed. All are in DER.
pub(super) type Check = fn(signature: &[u8], content: &[u8], certificate: &[u8], issued: bool) -> bool;

pub(super) struct Service<M> {
    store: Store,
    medium: M,
    /// Those that stay, as they are in the store.
    kept: Vec<Variable>,
    /// Those that go when the machine restarts.
    passing: Vec<Variable>,
    pub(super) policies: Policies,
    phase: Phase,
    check: Check,
    host: SecureBoot,
    /// The file couldn't be written. Nobody knows what is in it then, but `kept` is what counts.
    broken: bool,
}

fn signer_of(vendor: &Guid, name: &str) -> Option<Signer> {
    match (vendor, name) {
        (&GLOBAL, "PK" | "KEK") => Some(Signer::Platform),
        (&SECURITY_DATABASE, "db" | "dbx" | "dbt" | "dbr") => Some(Signer::Exchange),
        _ => None,
    }
}

/// Whether it is one of the setup screen's two.
fn is_switch(vendor: &Guid, name: &str) -> bool {
    matches!((vendor, name), (&ENABLE_VENDOR, ENABLE) | (&CUSTOM_VENDOR, CUSTOM))
}

fn same(variable: &Variable, vendor: &Guid, name: &str) -> bool {
    variable.vendor == *vendor && variable.name == name
}

impl<M: Medium> Service<M> {
    pub(super) fn new(
        mut store: Store,
        mut medium: M,
        check: Check,
        host: SecureBoot,
    ) -> Result<Self, String> {
        store.recover(&mut medium).map_err(|e| format!("repair the variables: {e}"))?;
        // A file that another hypervisor has used can hold some of these, and what is kept would count more than
        // what the host says.
        for Variable { vendor, name, .. } in store.variables()? {
            if is_switch(&vendor, &name) || names::is_only_read(&vendor, &name) {
                store.delete(vendor, &name, &mut medium).map_err(|e| format!("delete {name}: {e}"))?;
            }
        }
        let kept = store.variables()?;
        let mut service = Self {
            store,
            medium,
            kept,
            passing: Vec::new(),
            policies: Policies::default(),
            phase: Phase::Firmware,
            check,
            host,
            broken: false,
        };
        service.restart();
        Ok(service)
    }

    /// The machine starts, for the first time or again.
    pub(super) fn restart(&mut self) {
        self.phase = Phase::Firmware;
        self.policies = Policies::default();
        self.passing.clear();
        let kinds = SIGNATURE_KINDS.concat();
        self.report("SignatureSupport", kinds);
        // Whether all keys are those the machine came with. Nobody relies on it, and nothing here can tell.
        self.report("VendorKeys", vec![0]);
        self.pass(CUSTOM_VENDOR, CUSTOM, NON_VOLATILE | BOOT_SERVICE, vec![0]);
        self.report_mode();
    }

    /// Phases only go forward.
    pub(super) fn reach(&mut self, phase: Phase) {
        self.phase = self.phase.max(phase);
        if phase >= Phase::Programs {
            self.policies.lock();
        }
    }

    pub(super) fn phase(&self) -> Phase {
        self.phase
    }

    fn pass(&mut self, vendor: Guid, name: &str, attributes: u32, data: Vec<u8>) {
        self.passing.retain(|other| !same(other, &vendor, name));
        self.passing.push(Variable { vendor, name: name.into(), attributes, time: Time::default(), data });
    }

    fn report(&mut self, name: &str, data: Vec<u8>) {
        self.pass(GLOBAL, name, BOOT_SERVICE | RUNTIME, data);
    }

    /// `SetupMode` follows the platform key at once. `SecureBoot` says how this start is, so an operating system
    /// that changes the key doesn't change it.
    fn report_mode(&mut self) {
        let keys = self.has_platform_key();
        self.report("SetupMode", vec![u8::from(!keys)]);
        if self.phase < Phase::System {
            let on = u8::from(keys && self.host.on);
            self.report("SecureBoot", vec![on]);
            // For the setup screen, which shows it only while there are keys.
            self.passing.retain(|other| !same(other, &ENABLE_VENDOR, ENABLE));
            if keys {
                self.pass(ENABLE_VENDOR, ENABLE, NON_VOLATILE | BOOT_SERVICE, vec![on]);
            }
        }
    }

    pub(super) fn has_platform_key(&self) -> bool {
        self.find(&GLOBAL, "PK").is_some()
    }

    fn find(&self, vendor: &Guid, name: &str) -> Option<&Variable> {
        // What is kept counts more than what stands in for it.
        self.kept.iter().chain(&self.passing).find(|variable| same(variable, vendor, name))
    }

    fn is_visible(&self, variable: &Variable) -> bool {
        self.phase < Phase::System || variable.attributes & RUNTIME != 0
    }

    pub(super) fn get(&self, vendor: &Guid, name: &str) -> Result<&Variable, Refused> {
        self.find(vendor, name).filter(|variable| self.is_visible(variable)).ok_or(NOT_FOUND)
    }

    /// The one after this one, or the first if there is no name.
    pub(super) fn next(&self, vendor: &Guid, name: &str) -> Result<&Variable, Refused> {
        let mut all = self
            .kept
            .iter()
            .chain(
                self.passing.iter().filter(|p| !self.kept.iter().any(|kept| same(kept, &p.vendor, &p.name))),
            )
            .filter(|variable| self.is_visible(variable));
        if !name.is_empty() && !all.any(|variable| same(variable, vendor, name)) {
            return Err(INVALID);
        }
        all.next().ok_or(NOT_FOUND)
    }

    /// How much there is for variables with these attributes, how much is left, and how large one may be.
    pub(super) fn room(&self, attributes: u32) -> Result<[u64; 3], Refused> {
        let attributes = Self::valid(attributes & !APPEND)?;
        if attributes == 0 || (self.phase == Phase::System && attributes & RUNTIME == 0) {
            return Err(INVALID);
        }
        let (room, used) = self.rooms(attributes);
        Ok([room, room.saturating_sub(used), MOST_BYTES].map(|bytes| bytes as u64))
    }

    fn rooms(&self, attributes: u32) -> (usize, usize) {
        let (all, room) = if attributes & NON_VOLATILE == 0 {
            (&self.passing, PASSING_ROOM)
        } else {
            (&self.kept, self.store.room())
        };
        let share = if self.phase == Phase::Firmware { 0 } else { FIRMWARE_SHARE };
        (room - share, all.iter().map(|other| size(&other.name, other.data.len())).sum())
    }

    /// The attributes, if there may be a variable with them.
    fn valid(attributes: u32) -> Result<u32, Refused> {
        const KNOWN: u32 = NON_VOLATILE | BOOT_SERVICE | RUNTIME | TIME_BASED_AUTHENTICATED;
        // Records of hardware errors, and two kinds of signed changes nobody uses.
        const NOT_HERE: u32 = 1 << 3 | 1 << 4 | 1 << 7;
        if attributes & !(KNOWN | NOT_HERE) != 0 || attributes & (BOOT_SERVICE | RUNTIME) == RUNTIME {
            return Err(INVALID);
        }
        if attributes & NOT_HERE != 0 { Err(UNSUPPORTED) } else { Ok(attributes) }
    }

    /// `SetVariable`.
    pub(super) fn set(&mut self, vendor: Guid, name: &str, asked: u32, data: &[u8]) -> Result<(), Refused> {
        if self.broken {
            self.save_again();
        }
        if name.is_empty() {
            return Err(INVALID);
        }
        let (attributes, appends) = (Self::valid(asked & !APPEND)?, asked & APPEND != 0);
        if names::is_only_read(&vendor, name) {
            return Err(WRITE_PROTECTED);
        }
        // Who can write these can turn Secure Boot off. EDK2 lets every program do it that runs before the system.
        // Here not even the firmware can, as nobody knows for sure that it is the firmware who asks.
        if is_switch(&vendor, name) {
            return self.set_switch(vendor, name, asked, data);
        }
        // So can a program that the firmware starts on its own before the system. No system needs one.
        let early = vendor == GLOBAL && (name.starts_with("Driver") || name.starts_with("SysPrep"));
        let deletes = attributes & (BOOT_SERVICE | RUNTIME) == 0 || (data.is_empty() && !appends);
        if self.phase != Phase::Firmware {
            if early || (vendor, name) == (GLOBAL, "OsIndicationsSupported") {
                return Err(WRITE_PROTECTED);
            }
            if !deletes {
                names::allow(&vendor, name, attributes, data)?;
            }
        }
        self.policies.allow(&vendor, name, asked, data.len(), |vendor, name| {
            self.find(vendor, name).map(|variable| variable.data.as_slice())
        })?;
        let there = self.find(&vendor, name);
        if self.phase == Phase::System
            && there.is_some_and(|old| old.attributes & (RUNTIME | NON_VOLATILE) != RUNTIME | NON_VOLATILE)
        {
            return Err(WRITE_PROTECTED);
        }
        if let Some(signer) = signer_of(&vendor, name) {
            return self.set_keys(vendor, name, attributes, appends, data, signer);
        }
        let signed = TIME_BASED_AUTHENTICATED;
        if (attributes | there.map_or(0, |old| old.attributes)) & signed != 0 {
            // A variable that belongs to whoever signed it first. No system has been seen to need one.
            return Err(UNSUPPORTED);
        }
        if deletes {
            return if there.is_some() { self.remove(&vendor, name) } else { Err(NOT_FOUND) };
        }
        if there.is_some_and(|old| old.attributes != attributes) {
            return Err(INVALID);
        }
        if self.phase == Phase::System && attributes & (RUNTIME | NON_VOLATILE) != RUNTIME | NON_VOLATILE {
            return Err(INVALID);
        }
        let mut value = there.filter(|_| appends).map_or_else(Vec::new, |old| old.data.clone());
        value.extend(data);
        if value.is_empty() {
            return Ok(());
        }
        self.write(Variable { vendor, name: name.into(), attributes, time: Time::default(), data: value })
    }

    /// The setup screen's two. It may write again what is there, and turn `CustomMode` on where the host allows that or
    /// it opens nothing, as there is no platform key. That never outlives this start of the machine.
    fn set_switch(&mut self, vendor: Guid, name: &str, asked: u32, data: &[u8]) -> Result<(), Refused> {
        let there = self.find(&vendor, name).is_some_and(|old| (old.attributes, &*old.data) == (asked, data));
        let custom = name == CUSTOM
            && asked == NON_VOLATILE | BOOT_SERVICE
            && (data == [0] || (data == [1] && (self.host.keys_unlocked || !self.has_platform_key())));
        if self.phase == Phase::System || !(there || custom) {
            return Err(WRITE_PROTECTED);
        }
        self.pass(vendor, name, asked, data.into());
        Ok(())
    }

    /// Change what decides over what may start.
    fn set_keys(
        &mut self,
        vendor: Guid,
        name: &str,
        attributes: u32,
        appends: bool,
        data: &[u8],
        signer: Signer,
    ) -> Result<(), Refused> {
        if attributes != NON_VOLATILE | BOOT_SERVICE | RUNTIME | TIME_BASED_AUTHENTICATED {
            return Err(INVALID);
        }
        let change = Signed::read(data).ok_or(VIOLATION)?;
        let time = change.time.seconds().ok_or(VIOLATION)?;
        let there = self.find(&vendor, name);
        let setup = !self.has_platform_key();
        let custom = self.host.keys_unlocked
            && self.phase < Phase::System
            && self.find(&CUSTOM_VENDOR, CUSTOM).is_some_and(|custom| custom.data == [1]);
        // An old change can't be played again. One that only adds may come late.
        if !custom && !appends && there.is_some_and(|old| old.time.seconds() >= Some(time)) {
            return Err(VIOLATION);
        }
        if !setup && !custom {
            let asked = attributes | if appends { APPEND } else { 0 };
            let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let content = [&name, &vendor[..], &asked.to_le_bytes(), &change.time.0, change.value].concat();
            let by = |keys: &str, issued| {
                let keys = self.find(&GLOBAL, keys).map_or_else(Vec::new, |keys| certificates(&keys.data));
                keys.iter().any(|key| (self.check)(change.signature, &content, key, issued))
            };
            if !(by("PK", false) || (signer == Signer::Exchange && by("KEK", true))) {
                return Err(VIOLATION);
            }
        }
        if change.value.is_empty() && !appends {
            return if there.is_some() { self.remove(&vendor, name) } else { Err(NOT_FOUND) };
        }
        let platform = name == "PK";
        if !change.value.is_empty() && !are_good(change.value, platform) {
            return Err(INVALID);
        }
        let old = there.filter(|_| appends);
        let value = match old {
            Some(old) => append(&old.data, change.value).map_err(|_| INVALID)?,
            None => change.value.into(),
        };
        if value.is_empty() || (platform && !are_good(&value, true)) {
            return if value.is_empty() { Ok(()) } else { Err(INVALID) };
        }
        let time = match old {
            Some(old) if old.time.seconds() > Some(time) => old.time,
            _ => change.time,
        };
        self.write(Variable { vendor, name: name.into(), attributes, time, data: value })?;
        if platform {
            self.report_mode();
        }
        Ok(())
    }

    fn write(&mut self, variable: Variable) -> Result<(), Refused> {
        let bytes = size(&variable.name, variable.data.len());
        if bytes > MOST_BYTES {
            return Err(INVALID);
        }
        let (room, used) = self.rooms(variable.attributes);
        let freed = self
            .find(&variable.vendor, &variable.name)
            .filter(|old| old.attributes & NON_VOLATILE == variable.attributes & NON_VOLATILE)
            .map_or(0, |old| size(&old.name, old.data.len()));
        if (used + bytes).saturating_sub(freed) > room {
            return Err(NO_ROOM);
        }
        if variable.attributes & NON_VOLATILE == 0 {
            self.passing.retain(|other| !same(other, &variable.vendor, &variable.name));
            self.passing.push(variable);
            return Ok(());
        }
        let there = self.kept.iter().position(|other| same(other, &variable.vendor, &variable.name));
        if there.is_some_and(|index| self.kept[index] == variable) {
            return Ok(());
        }
        let written = self.on_disk(|store, medium| store.put(&variable, medium))?;
        if !written {
            return Err(NO_ROOM);
        }
        match there {
            // In its place, so that a system that goes through all names meets each once.
            Some(index) => self.kept[index] = variable,
            None => self.kept.push(variable),
        }
        Ok(())
    }

    fn remove(&mut self, vendor: &Guid, name: &str) -> Result<(), Refused> {
        if self.kept.iter().any(|other| same(other, vendor, name)) {
            self.on_disk(|store, medium| store.delete(*vendor, name, medium))?;
        }
        self.kept.retain(|other| !same(other, vendor, name));
        self.passing.retain(|other| !same(other, vendor, name));
        if (vendor, name) == (&GLOBAL, "PK") {
            self.report_mode();
        }
        Ok(())
    }

    fn on_disk<T>(&mut self, change: impl FnOnce(&mut Store, &mut M) -> io::Result<T>) -> Result<T, Refused> {
        if self.broken {
            return Err(DEVICE_ERROR);
        }
        change(&mut self.store, &mut self.medium).map_err(|e| {
            self.broken = true;
            eprintln!("guesthouse-vmm: the firmware's variables can't be saved, and stay as they are: {e}");
            DEVICE_ERROR
        })
    }

    /// The disk may have room again, or be back. Until all is written anew, no change is taken.
    fn save_again(&mut self) {
        if self.store.write_again(&self.kept, &mut self.medium).is_ok() {
            self.broken = false;
            eprintln!("guesthouse-vmm: the firmware's variables can be saved again");
        }
    }
}
