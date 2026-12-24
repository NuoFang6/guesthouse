// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The firmware's variables, kept outside of the guest.
//!
//! Secure Boot is worth as much as the variables with its keys. In a flash chip they need System Management Mode
//! to keep the guest's own kernel from writing them, and the Windows Hypervisor Platform has none. So the guest
//! gets no flash with them here. It asks this device, and [`service`] decides, by the rules of the UEFI
//! specification, whatever runs in the guest.
//!
//! OVMF has the driver for it when it is built with `QEMU_PV_VARS`. The registers are those of
//! `OvmfPkg/Include/IndustryStandard/QemuUefiVars.h` in EDK2.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use guesthouse_firmware_store::Store;
use guesthouse_firmware_store::change::Medium;

use crate::machine::SecureBoot;
use crate::mem::GuestMemory;
use crate::os::{FileExt, sync_file_barrier};
use crate::storage::open_claimed;
use crate::traits::MmioDevice;

mod messages;
mod names;
mod policy;
mod service;
#[cfg(test)]
mod tests;

use service::{Check, Phase, Service};

pub const UEFI_VARS_SIZE: u64 = 0x1000;
/// The `fw_cfg` file OVMF finds the device in, as `HardwareInfoLib.h` in EDK2 describes it.
pub const HARDWARE_INFO_FILE: &str = "etc/hardware-info";

const REG_MAGIC: u64 = 0x00;
const REG_COMMAND: u64 = 0x02;
const REG_SIZE: u64 = 0x04;
const REG_ADDRESS: u64 = 0x08;
const REG_ADDRESS_HIGH: u64 = 0x0c;
const MAGIC: u64 = 0xef1;
const COMMAND_RESET: u64 = 1;
/// Answer the message in the guest's memory.
const COMMAND_MESSAGE: u64 = 2;
const DONE: u16 = 0;
const FAILED: u16 = 0x10;
const NOT_SUPPORTED: u16 = 0x11;
const BAD_SIZE: u16 = 0x12;
/// What OVMF allocates.
const MOST_MESSAGE: usize = 0x1_0000;
const MOST_FILE: u64 = 16 << 20;

/// What the firmware is told, so that it finds the device: a kind, the size of what follows, and the address.
pub fn hardware_info(address: u64) -> Vec<u8> {
    const UEFI_VARS: u64 = 2;
    [UEFI_VARS, 8, address].iter().flat_map(|value| value.to_le_bytes()).collect()
}

/// The file with the variables.
pub struct VarsFile(File);

impl Medium for VarsFile {
    fn read(&mut self) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.0.seek(SeekFrom::Start(0))?;
        self.0.read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    fn write(&mut self, at: usize, bytes: &[u8]) -> io::Result<()> {
        self.0.write_all_at(bytes, at as u64)
    }

    fn sync(&mut self) -> io::Result<()> {
        sync_file_barrier(&self.0)
    }
}

struct State<M> {
    service: Service<M>,
    status: u16,
    size: u32,
    address: u64,
}

pub struct UefiVars<M = VarsFile> {
    mem: Arc<GuestMemory>,
    state: Mutex<State<M>>,
    /// Called when a system takes over from the firmware.
    at_system: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl UefiVars {
    /// `path` is a file as EDK2's build makes it, `OVMF_VARS.fd`.
    pub fn open(path: &Path, mem: Arc<GuestMemory>, host: SecureBoot) -> Result<Self, String> {
        let fail = |e: io::Error| format!("{}: {e}", path.display());
        // A second machine that writes it too would damage it.
        let file = open_claimed(OpenOptions::new().read(true).write(true), path).map_err(fail)?;
        let meta = file.metadata().map_err(fail)?;
        if !meta.is_file() || meta.len() > MOST_FILE {
            return Err(format!("{} is not a file of up to {MOST_FILE} bytes", path.display()));
        }
        let mut file = VarsFile(file);
        let named = |e| format!("{}: {e}", path.display());
        let store = Store::open(file.read().map_err(fail)?).map_err(named)?;
        let vars = Self::new(store, file, mem, crate::os::is_signed_by, host).map_err(named)?;
        if host.on && !vars.state().service.has_platform_key() {
            eprintln!(
                "guesthouse-vmm: Secure Boot is off, as there is no platform key in {}",
                path.display()
            );
        }
        Ok(vars)
    }
}

impl<M: Medium> UefiVars<M> {
    fn new(
        store: Store,
        medium: M,
        mem: Arc<GuestMemory>,
        check: Check,
        host: SecureBoot,
    ) -> Result<Self, String> {
        let service = Service::new(store, medium, check, host)?;
        Ok(Self {
            mem,
            state: Mutex::new(State { service, status: DONE, size: 0, address: 0 }),
            at_system: OnceLock::new(),
        })
    }

    /// `call` is for the moment when a system takes over from the firmware. Only the first one given counts.
    pub fn when_a_system_starts(&self, call: impl Fn() + Send + Sync + 'static) {
        let _ = self.at_system.set(Box::new(call));
    }

    fn state(&self) -> MutexGuard<'_, State<M>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Answer the message that is in the guest's memory. It is copied first, as the guest could change it while
    /// it is looked at.
    fn message(&self, state: &mut State<M>) -> u16 {
        let mut header = [0; messages::HEADER];
        if self.mem.read_bytes(state.address, &mut header).is_none() {
            return FAILED;
        }
        let size = messages::length(&header).and_then(|length| length.checked_add(messages::HEADER));
        let most = MOST_MESSAGE.min(state.size as usize);
        let Some(size) = size.filter(|&size| size <= most) else { return BAD_SIZE };
        let mut message = vec![0; size];
        if self.mem.read_bytes(state.address, &mut message).is_none() {
            return FAILED;
        }
        message[..messages::HEADER].copy_from_slice(&header);
        let before = state.service.phase();
        if !messages::answer(&mut state.service, &mut message) {
            return NOT_SUPPORTED;
        }
        if before != Phase::System
            && state.service.phase() == Phase::System
            && let Some(call) = self.at_system.get()
        {
            call();
        }
        self.mem.write_bytes(state.address, &message).map_or(FAILED, |()| DONE)
    }
}

impl<M: Medium + Send> MmioDevice for UefiVars<M> {
    fn read(&self, offset: u64, _size: usize) -> u64 {
        match offset {
            REG_MAGIC => MAGIC,
            REG_COMMAND => u64::from(self.state().status),
            REG_SIZE => u64::from(self.state().size),
            // The flags too: messages are in the guest's memory, and don't go through a register.
            _ => 0,
        }
    }

    fn write(&self, offset: u64, _size: usize, value: u64) {
        let mut state = self.state();
        match offset {
            // Anything in the guest can ask for this, so it gives back nothing of what the firmware has ended.
            REG_COMMAND if value == COMMAND_RESET => {
                (state.status, state.size, state.address) = (DONE, 0, 0);
            }
            REG_COMMAND if value == COMMAND_MESSAGE => state.status = self.message(&mut state),
            REG_COMMAND => state.status = NOT_SUPPORTED,
            REG_SIZE => state.size = value as u32,
            REG_ADDRESS => state.address = state.address >> 32 << 32 | value & 0xffff_ffff,
            REG_ADDRESS_HIGH => state.address = state.address & 0xffff_ffff | value << 32,
            _ => {}
        }
    }

    fn reset(&self) {
        let mut state = self.state();
        (state.status, state.size, state.address) = (DONE, 0, 0);
        state.service.restart();
    }

    fn name(&self) -> &'static str {
        "uefi-vars"
    }
}
