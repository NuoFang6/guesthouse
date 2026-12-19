// SPDX-License-Identifier: GPL-2.0-or-later
//! PCIe bus, device trait, BAR sizing/relocation engine, multi-function header bit
//! management, and active MMIO BAR routing table.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Arc, RwLock};

use crate::layout::{
    HOST_PAGE_SIZE, PCIE_MMIO32_BASE, PCIE_MMIO32_SIZE, PCIE_MMIO64_BASE, PCIE_MMIO64_SIZE,
};
use crate::pci::ecam::{PciEcamDevice, PciMmioWindow};
use crate::traits::MmioDevice;

pub const PCI_COMMAND_MEMORY: u16 = 1 << 1;
pub const PCI_COMMAND_MASTER: u16 = 1 << 2;
pub const PCI_COMMAND_INTX_DISABLE: u16 = 1 << 10;

const PCI_COMMAND_WRITABLE_MASK: u16 = PCI_COMMAND_MEMORY | PCI_COMMAND_MASTER | PCI_COMMAND_INTX_DISABLE;

/// PCI Bus / Device / Function address (`bus:dev.func`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PciBdf {
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
}

impl PciBdf {
    pub const fn new(bus: u8, dev: u8, func: u8) -> Self {
        Self { bus, dev, func }
    }
}

/// Memory BAR addressing type.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BarKind {
    /// 32-bit non-prefetchable MMIO BAR (flags `0x0`).
    Mem32,
    /// 64-bit MMIO BAR occupying slots `index` and `index + 1` (flags `0x4` or `0xC`).
    Mem64 { prefetchable: bool },
}

impl BarKind {
    pub const fn is_64bit(self) -> bool {
        matches!(self, Self::Mem64 { .. })
    }

    pub const fn is_prefetchable(self) -> bool {
        matches!(self, Self::Mem64 { prefetchable: true })
    }

    pub const fn flags_low(self) -> u32 {
        match self {
            Self::Mem32 => 0x0,
            Self::Mem64 { prefetchable: false } => 0x4,
            Self::Mem64 { prefetchable: true } => 0xc,
        }
    }
}

/// Static declaration of one PCI Base Address Register owned by a [`PciDevice`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BarDef {
    pub index: u8,
    pub size: u64,
    pub kind: BarKind,
}

/// Thread-safe PCIe endpoint or bridge registered on a [`PciBus`].
pub trait PciDevice: Send + Sync {
    fn bdf(&self) -> PciBdf;

    /// Read `size` (`1`, `2`, or `4`) bytes from PCI configuration space at `offset` (`0..4096`).
    fn config_read(&self, offset: u16, size: usize) -> u64;

    /// Write `size` (`1`, `2`, or `4`) bytes to PCI configuration space at `offset` (`0..4096`).
    fn config_write(&self, offset: u16, size: usize, val: u64);

    /// Declare this device's BARs (sizes must be powers of 2 >= 4096).
    fn bar_defs(&self) -> &[BarDef];

    /// Read from BAR `bar` at byte offset `offset` relative to the BAR's current IPA.
    fn bar_read(&self, bar: u8, offset: u64, size: usize) -> u64;

    /// Write to BAR `bar` at byte offset `offset` relative to the BAR's current IPA.
    fn bar_write(&self, bar: u8, offset: u64, size: usize, val: u64);

    /// Invoked after BAR `bar` becomes actively mapped at guest physical address `ipa`
    /// (used by Stage-2 direct-SHM devices such as `KosmBusPci` BAR 4).
    fn on_bar_mapped(&self, _bar: u8, _ipa: u64) {}

    /// Invoked right before BAR `bar` is unmapped from `old_ipa` (relocation, disable, or reset).
    fn on_bar_unmapped(&self, _bar: u8, _old_ipa: u64) {}

    /// Invoked whenever the PCI Command register (`0x04`) changes.
    fn on_command_changed(&self, _command: u16) {}

    /// Expansion ROM size in bytes (`0` if absent; otherwise a power of 2 >= 4096).
    fn rom_size(&self) -> u32 {
        0
    }

    /// Read `size` (`1`, `2`, `4`, or `8`) bytes from the PCI Expansion ROM at `offset`.
    fn rom_read(&self, _offset: u64, _size: usize) -> u64 {
        0
    }

    /// Reset internal device state to power-on defaults.
    fn reset(&self);
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum ActiveRegionKind {
    Bar(u8),
    Rom,
}

#[derive(Clone)]
struct ActiveBarMapping {
    ipa: u64,
    size: u64,
    kind: ActiveRegionKind,
    dev: Arc<dyn PciDevice>,
}

struct BarSlotState {
    def: BarDef,
    mask_lo: u32,
    mask_hi: u32,
    mapped_ipa: Option<u64>,
}

struct DeviceSlot {
    dev: Arc<dyn PciDevice>,
    command: u16,
    /// Raw PCI BAR registers `0x10..0x28` (6 dwords).
    bar_regs: [u32; 6],
    /// Indexed BAR definitions & current live mapping state.
    bars: Vec<BarSlotState>,
    /// Expansion ROM BAR (`0x30..0x34`) state (size `0` when absent).
    rom_size: u32,
    rom_mask: u32,
    rom_bar_reg: u32,
    rom_mapped_ipa: Option<u64>,
    /// True when `bdf.func == 0` and at least one sibling function `1..7` exists in the same slot.
    is_multifunc_fn0: bool,
}

impl DeviceSlot {
    fn compute_desired_ipa(&self, bar: &BarSlotState) -> Option<u64> {
        if (self.command & PCI_COMMAND_MEMORY) == 0 {
            return None;
        }
        let idx = usize::from(bar.def.index);
        let lo = self.bar_regs[idx] & !0xf;
        let (addr, is_probe) = if bar.def.kind.is_64bit() {
            let hi = self.bar_regs[idx + 1];
            let full = (u64::from(hi) << 32) | u64::from(lo);
            let probe = lo == bar.mask_lo && hi == bar.mask_hi;
            (full, probe)
        } else {
            let probe = lo == bar.mask_lo;
            (u64::from(lo), probe)
        };
        if addr == 0 || is_probe {
            return None;
        }
        let end = addr.checked_add(bar.def.size)?;
        let in_mmio32 = addr >= PCIE_MMIO32_BASE && end <= PCIE_MMIO32_BASE + PCIE_MMIO32_SIZE;
        let in_mmio64 = addr >= PCIE_MMIO64_BASE && end <= PCIE_MMIO64_BASE + PCIE_MMIO64_SIZE;
        if in_mmio32 || in_mmio64 { Some(addr) } else { None }
    }

    fn compute_desired_rom_ipa(&self) -> Option<u64> {
        if self.rom_size == 0
            || (self.command & PCI_COMMAND_MEMORY) == 0
            || (self.rom_bar_reg & 1) == 0
        {
            return None;
        }
        let base = self.rom_bar_reg & self.rom_mask;
        if base == 0 || base == self.rom_mask {
            return None;
        }
        let addr = u64::from(base);
        let end = addr.checked_add(u64::from(self.rom_size))?;
        if addr >= PCIE_MMIO32_BASE && end <= PCIE_MMIO32_BASE + PCIE_MMIO32_SIZE {
            Some(addr)
        } else {
            None
        }
    }
}

struct BarSnapshot {
    entries: Box<[ActiveBarMapping]>,
}

struct PciBusInner {
    devices: BTreeMap<PciBdf, DeviceSlot>,
    active_bars: Vec<ActiveBarMapping>,
    retired_snapshots: Vec<usize>,
    next_mmio32: u64,
    next_mmio64: u64,
}

impl PciBusInner {
    fn rebuild_active_bars(&mut self, bar_snap: &AtomicPtr<BarSnapshot>) {
        self.active_bars.clear();
        for slot in self.devices.values() {
            for bar in &slot.bars {
                if let Some(ipa) = bar.mapped_ipa {
                    self.active_bars.push(ActiveBarMapping {
                        ipa,
                        size: bar.def.size,
                        kind: ActiveRegionKind::Bar(bar.def.index),
                        dev: Arc::clone(&slot.dev),
                    });
                }
            }
            if let Some(ipa) = slot.rom_mapped_ipa {
                self.active_bars.push(ActiveBarMapping {
                    ipa,
                    size: u64::from(slot.rom_size),
                    kind: ActiveRegionKind::Rom,
                    dev: Arc::clone(&slot.dev),
                });
            }
        }
        self.active_bars.sort_by_key(|m| m.ipa);
        self.publish_snapshot(bar_snap);
    }

    fn publish_snapshot(&mut self, bar_snap: &AtomicPtr<BarSnapshot>) {
        let next = Box::into_raw(Box::new(BarSnapshot {
            entries: self.active_bars.clone().into_boxed_slice(),
        }));
        let prev = bar_snap.swap(next, Ordering::AcqRel);
        if !prev.is_null() {
            self.retired_snapshots.push(prev as usize);
        }
    }

    fn update_multifunc_flags(&mut self) {
        let keys: Vec<PciBdf> = self.devices.keys().copied().collect();
        for bdf in &keys {
            if bdf.func == 0 {
                let has_higher = keys.iter().any(|o| o.bus == bdf.bus && o.dev == bdf.dev && o.func > 0);
                if let Some(slot) = self.devices.get_mut(bdf) {
                    slot.is_multifunc_fn0 = has_higher;
                }
            }
        }
    }
}

/// Root PCIe bus owning devices, ECAM dispatch, dynamic BAR assignment, and Stage-2 BAR callbacks.
pub struct PciBus {
    inner: RwLock<PciBusInner>,
    /// Immutable sorted BAR snapshot published on ECAM BAR mutations and read lock-free on MMIO.
    bar_snap: AtomicPtr<BarSnapshot>,
}

impl Default for PciBus {
    fn default() -> Self {
        Self::new()
    }
}

impl PciBus {
    pub fn new() -> Self {
        let initial = Box::into_raw(Box::new(BarSnapshot { entries: Box::new([]) }));
        Self {
            inner: RwLock::new(PciBusInner {
                devices: BTreeMap::new(),
                active_bars: Vec::new(),
                retired_snapshots: Vec::new(),
                next_mmio32: PCIE_MMIO32_BASE,
                next_mmio64: PCIE_MMIO64_BASE,
            }),
            bar_snap: AtomicPtr::new(initial),
        }
    }

    /// Attach a [`PciDevice`] at its declared BDF, pre-assigning non-overlapping initial BARs
    /// in `PCIE_MMIO32` / `PCIE_MMIO64` and setting Header Type bit 7 on function 0 when
    /// multiple functions share a slot.
    pub fn add_device(&self, dev: Arc<dyn PciDevice>) -> Result<(), String> {
        let bdf = dev.bdf();
        let defs = dev.bar_defs();
        let mut guard = self.inner.write().unwrap();
        if guard.devices.contains_key(&bdf) {
            return Err(format!("duplicate PCI device at {:02x}:{:02x}.{}", bdf.bus, bdf.dev, bdf.func));
        }

        let mut bar_regs = [0u32; 6];
        let mut bars = Vec::with_capacity(defs.len());

        for &def in defs {
            if !def.size.is_power_of_two() || def.size < 4096 {
                return Err(format!(
                    "PCI BAR {} size 0x{:x} must be a power of 2 >= 4096",
                    def.index, def.size
                ));
            }
            let idx = usize::from(def.index);
            if idx >= 6 || (def.kind.is_64bit() && idx >= 5) {
                return Err(format!("PCI BAR {} index out of range", def.index));
            }

            let align = def.size.max(HOST_PAGE_SIZE as u64);
            let initial_ipa = if def.kind.is_prefetchable() {
                let addr = align_up(guard.next_mmio64, align);
                let end = addr
                    .checked_add(def.size)
                    .ok_or_else(|| "PCIE_MMIO64 overflow".to_string())?;
                if end > PCIE_MMIO64_BASE + PCIE_MMIO64_SIZE {
                    return Err("PCIE_MMIO64 window exhausted".to_string());
                }
                guard.next_mmio64 = end;
                addr
            } else {
                let addr = align_up(guard.next_mmio32, align);
                let end = addr
                    .checked_add(def.size)
                    .ok_or_else(|| "PCIE_MMIO32 overflow".to_string())?;
                if end > PCIE_MMIO32_BASE + PCIE_MMIO32_SIZE {
                    return Err("PCIE_MMIO32 window exhausted".to_string());
                }
                guard.next_mmio32 = end;
                addr
            };

            let full_mask = !(def.size - 1);
            let mask_lo = (full_mask as u32) & !0xf;
            let mask_hi = (full_mask >> 32) as u32;

            bar_regs[idx] = ((initial_ipa as u32) & !0xf) | def.kind.flags_low();
            if def.kind.is_64bit() {
                bar_regs[idx + 1] = (initial_ipa >> 32) as u32;
            }
            bars.push(BarSlotState { def, mask_lo, mask_hi, mapped_ipa: None });
        }

        let rom_size = dev.rom_size();
        let (rom_mask, rom_bar_reg) = if rom_size > 0 {
            if !rom_size.is_power_of_two() || rom_size < 4096 {
                return Err(format!(
                    "PCI Expansion ROM size 0x{rom_size:x} must be a power of 2 >= 4096"
                ));
            }
            let size_u64 = u64::from(rom_size);
            let align = size_u64.max(HOST_PAGE_SIZE as u64);
            let addr = align_up(guard.next_mmio32, align);
            let end = addr
                .checked_add(size_u64)
                .ok_or_else(|| "PCIE_MMIO32 overflow for Expansion ROM".to_string())?;
            if end > PCIE_MMIO32_BASE + PCIE_MMIO32_SIZE {
                return Err("PCIE_MMIO32 window exhausted for Expansion ROM".to_string());
            }
            guard.next_mmio32 = end;
            let mask = !(rom_size - 1);
            // Expansion ROM starts disabled (enable bit 0 = 0).
            (mask, (addr as u32) & mask)
        } else {
            (0, 0)
        };

        guard.devices.insert(
            bdf,
            DeviceSlot {
                dev,
                command: 0,
                bar_regs,
                bars,
                rom_size,
                rom_mask,
                rom_bar_reg,
                rom_mapped_ipa: None,
                is_multifunc_fn0: false,
            },
        );
        guard.update_multifunc_flags();
        Ok(())
    }

    /// Return the ECAM [`MmioDevice`] adapter covering [`crate::layout::PCIE_ECAM_BASE`].
    pub fn ecam_device(self: &Arc<Self>) -> Arc<dyn MmioDevice> {
        Arc::new(PciEcamDevice::new(Arc::clone(self)))
    }

    /// Return the 32-bit PCIe MMIO window [`MmioDevice`] adapter.
    pub fn mmio32_device(self: &Arc<Self>) -> Arc<dyn MmioDevice> {
        Arc::new(PciMmioWindow::new(Arc::clone(self), PCIE_MMIO32_BASE, "pcie-mmio32"))
    }

    /// Return the 64-bit PCIe MMIO window [`MmioDevice`] adapter.
    pub fn mmio64_device(self: &Arc<Self>) -> Arc<dyn MmioDevice> {
        Arc::new(PciMmioWindow::new(Arc::clone(self), PCIE_MMIO64_BASE, "pcie-mmio64"))
    }

    /// Read from PCI configuration space for `bdf` at register `reg` (`0..4096`).
    pub fn config_read(&self, bdf: PciBdf, reg: u16, size: usize) -> u64 {
        let size = size.clamp(1, 4);
        let guard = self.inner.read().unwrap();
        let Some(slot) = guard.devices.get(&bdf) else {
            return match size {
                1 => 0xff,
                2 => 0xffff,
                4 => 0xffff_ffff,
                _ => u64::MAX,
            };
        };

        let mut bytes = slot.dev.config_read(reg, size).to_le_bytes();
        let cmd_bytes = slot.command.to_le_bytes();

        for (i, byte_slot) in bytes.iter_mut().take(size).enumerate() {
            let pos = reg.saturating_add(i as u16);
            match pos {
                0x04 => *byte_slot = cmd_bytes[0],
                0x05 => *byte_slot = cmd_bytes[1],
                0x0e if slot.is_multifunc_fn0 => *byte_slot |= 0x80,
                0x10..=0x27 => {
                    let bar_idx = usize::from((pos - 0x10) / 4);
                    let lane = usize::from((pos - 0x10) % 4);
                    *byte_slot = slot.bar_regs[bar_idx].to_le_bytes()[lane];
                }
                0x30..=0x33 if slot.rom_size > 0 => {
                    let lane = usize::from(pos - 0x30);
                    *byte_slot = slot.rom_bar_reg.to_le_bytes()[lane];
                }
                _ => {}
            }
        }
        u64::from_le_bytes(bytes)
    }

    /// Write to PCI configuration space for `bdf` at register `reg` (`0..4096`).
    pub fn config_write(&self, bdf: PciBdf, reg: u16, size: usize, value: u64) {
        let size = size.clamp(1, 4);
        let mut unmap_ops: Vec<(Arc<dyn PciDevice>, u8, u64)> = Vec::new();
        let mut map_ops: Vec<(Arc<dyn PciDevice>, u8, u64)> = Vec::new();
        let mut cmd_notify: Option<(Arc<dyn PciDevice>, u16)> = None;
        let mut forward_dev: Option<Arc<dyn PciDevice>> = None;

        {
            let mut guard = self.inner.write().unwrap();
            let Some(slot) = guard.devices.get_mut(&bdf) else {
                return;
            };

            let val_bytes = value.to_le_bytes();
            let mut cmd_bytes = slot.command.to_le_bytes();
            let mut cmd_changed = false;
            let mut bars_touched = false;
            let mut rom_touched = false;

            for (i, &b) in val_bytes.iter().take(size).enumerate() {
                let pos = reg.saturating_add(i as u16);
                match pos {
                    0x04 => {
                        cmd_bytes[0] = b;
                        cmd_changed = true;
                    }
                    0x05 => {
                        cmd_bytes[1] = b;
                        cmd_changed = true;
                    }
                    0x10..=0x27 => {
                        let bar_idx = usize::from((pos - 0x10) / 4);
                        let lane = usize::from((pos - 0x10) % 4);
                        let mut reg_bytes = slot.bar_regs[bar_idx].to_le_bytes();
                        reg_bytes[lane] = b;
                        slot.bar_regs[bar_idx] = u32::from_le_bytes(reg_bytes);
                        bars_touched = true;
                    }
                    0x30..=0x33 if slot.rom_size > 0 => {
                        let lane = usize::from(pos - 0x30);
                        let mut reg_bytes = slot.rom_bar_reg.to_le_bytes();
                        reg_bytes[lane] = b;
                        slot.rom_bar_reg = u32::from_le_bytes(reg_bytes);
                        rom_touched = true;
                    }
                    _ => {}
                }
            }

            if cmd_changed {
                let new_cmd = u16::from_le_bytes(cmd_bytes) & PCI_COMMAND_WRITABLE_MASK;
                if new_cmd != slot.command {
                    slot.command = new_cmd;
                    cmd_notify = Some((Arc::clone(&slot.dev), new_cmd));
                    bars_touched = true;
                    if slot.rom_size > 0 {
                        rom_touched = true;
                    }
                }
            }

            if bars_touched || rom_touched {
                if bars_touched {
                    // Re-apply BAR size masks and immutable type flags to every BAR register.
                    let mut defined_mask = [false; 6];
                    for bar in &slot.bars {
                        let idx = usize::from(bar.def.index);
                        defined_mask[idx] = true;
                        slot.bar_regs[idx] = (slot.bar_regs[idx] & bar.mask_lo) | bar.def.kind.flags_low();
                        if bar.def.kind.is_64bit() {
                            defined_mask[idx + 1] = true;
                            slot.bar_regs[idx + 1] &= bar.mask_hi;
                        }
                    }
                    for (i, &is_def) in defined_mask.iter().enumerate() {
                        if !is_def {
                            slot.bar_regs[i] = 0;
                        }
                    }
                }
                if rom_touched && slot.rom_size > 0 {
                    // Bits 31:log2(rom_size) hold base address, bit 0 is enable; bits 10:1 are reserved 0.
                    slot.rom_bar_reg &= slot.rom_mask | 1;
                }

                // Reconcile desired vs currently mapped BAR & Expansion ROM IPAs.
                let mut mapping_changed = false;
                let dev_arc = Arc::clone(&slot.dev);
                if bars_touched {
                    let desired: Vec<Option<u64>> =
                        slot.bars.iter().map(|b| slot.compute_desired_ipa(b)).collect();

                    for (bar, want_ipa) in slot.bars.iter_mut().zip(desired) {
                        if bar.mapped_ipa != want_ipa {
                            if let Some(old) = bar.mapped_ipa.take() {
                                unmap_ops.push((Arc::clone(&dev_arc), bar.def.index, old));
                            }
                            if let Some(new_ipa) = want_ipa {
                                bar.mapped_ipa = Some(new_ipa);
                                map_ops.push((Arc::clone(&dev_arc), bar.def.index, new_ipa));
                            }
                            mapping_changed = true;
                        }
                    }
                }
                if rom_touched && slot.rom_size > 0 {
                    let want_rom_ipa = slot.compute_desired_rom_ipa();
                    if slot.rom_mapped_ipa != want_rom_ipa {
                        slot.rom_mapped_ipa = want_rom_ipa;
                        mapping_changed = true;
                    }
                }
                let has_rom = slot.rom_size > 0;
                let touches_other = (0..size).any(|i| {
                    let pos = reg.saturating_add(i as u16);
                    !matches!(pos, 0x04..=0x05 | 0x10..=0x27)
                        && !(has_rom && matches!(pos, 0x30..=0x33))
                });
                if touches_other {
                    forward_dev = Some(Arc::clone(&slot.dev));
                }
                if mapping_changed {
                    guard.rebuild_active_bars(&self.bar_snap);
                }
            } else {
                // Forward non-BAR/non-command writes (capabilities, MSI/MSI-X control, etc.) to device.
                let has_rom = slot.rom_size > 0;
                let touches_other = (0..size).any(|i| {
                    let pos = reg.saturating_add(i as u16);
                    !matches!(pos, 0x04..=0x05 | 0x10..=0x27)
                        && !(has_rom && matches!(pos, 0x30..=0x33))
                });
                if touches_other {
                    forward_dev = Some(Arc::clone(&slot.dev));
                }
            }
        }

        // Invoke device callbacks outside the bus write lock to avoid lock-order inversions.
        for (dev, bar, old_ipa) in unmap_ops {
            dev.on_bar_unmapped(bar, old_ipa);
        }
        for (dev, bar, new_ipa) in map_ops {
            dev.on_bar_mapped(bar, new_ipa);
        }
        if let Some((dev, cmd)) = cmd_notify {
            dev.on_command_changed(cmd);
        }
        if let Some(dev) = forward_dev {
            dev.config_write(reg, size, value);
        }
    }

    /// Dispatch a BAR or Expansion ROM MMIO read at full guest physical address `ipa` (lock-free).
    #[inline]
    pub fn mmio_read(&self, ipa: u64, size: usize) -> u64 {
        let snap_ptr = self.bar_snap.load(Ordering::Acquire);
        // SAFETY: `snap_ptr` points to an immutable `BarSnapshot` that remains valid for the
        // entire lifetime of `&self`; retired snapshots are only freed in `Drop for PciBus`.
        let entries = unsafe { &(*snap_ptr).entries };
        let idx = entries.partition_point(|m| m.ipa <= ipa);
        if idx == 0 {
            return 0;
        }
        let m = &entries[idx - 1];
        let offset = ipa - m.ipa;
        if offset.checked_add(size as u64).is_some_and(|end| end <= m.size) {
            match m.kind {
                ActiveRegionKind::Bar(bar) => m.dev.bar_read(bar, offset, size),
                ActiveRegionKind::Rom => m.dev.rom_read(offset, size),
            }
        } else {
            0
        }
    }

    /// Dispatch a BAR MMIO write at full guest physical address `ipa` (lock-free; ROM writes ignored).
    #[inline]
    pub fn mmio_write(&self, ipa: u64, size: usize, value: u64) {
        let snap_ptr = self.bar_snap.load(Ordering::Acquire);
        // SAFETY: `snap_ptr` points to an immutable `BarSnapshot` that remains valid for the
        // entire lifetime of `&self`; retired snapshots are only freed in `Drop for PciBus`.
        let entries = unsafe { &(*snap_ptr).entries };
        let idx = entries.partition_point(|m| m.ipa <= ipa);
        if idx == 0 {
            return;
        }
        let m = &entries[idx - 1];
        let offset = ipa - m.ipa;
        if offset.checked_add(size as u64).is_some_and(|end| end <= m.size)
            && let ActiveRegionKind::Bar(bar) = m.kind
        {
            m.dev.bar_write(bar, offset, size, value);
        }
    }

    /// Unmap all active BARs and reset every registered PCI device (called on VM shutdown/reset).
    pub fn reset_all(&self) {
        let mut unmap_ops: Vec<(Arc<dyn PciDevice>, u8, u64)> = Vec::new();
        let mut devs: Vec<Arc<dyn PciDevice>> = Vec::new();
        {
            let mut guard = self.inner.write().unwrap();
            for slot in guard.devices.values_mut() {
                slot.command = 0;
                slot.rom_bar_reg &= !1;
                slot.rom_mapped_ipa = None;
                for bar in &mut slot.bars {
                    if let Some(old) = bar.mapped_ipa.take() {
                        unmap_ops.push((Arc::clone(&slot.dev), bar.def.index, old));
                    }
                }
                devs.push(Arc::clone(&slot.dev));
            }
            guard.active_bars.clear();
            guard.publish_snapshot(&self.bar_snap);
        }
        for (dev, bar, old_ipa) in unmap_ops {
            dev.on_bar_unmapped(bar, old_ipa);
        }
        for dev in devs {
            dev.reset();
        }
    }

    /// Query the currently mapped IPA of `(bdf, bar)` (primarily for diagnostics and tests).
    pub fn mapped_bar_ipa(&self, bdf: PciBdf, bar_index: u8) -> Option<u64> {
        let guard = self.inner.read().unwrap();
        let slot = guard.devices.get(&bdf)?;
        slot.bars.iter().find(|b| b.def.index == bar_index).and_then(|b| b.mapped_ipa)
    }

    /// Query the currently mapped Expansion ROM IPA of `bdf` (primarily for diagnostics and tests).
    pub fn mapped_rom_ipa(&self, bdf: PciBdf) -> Option<u64> {
        let guard = self.inner.read().unwrap();
        guard.devices.get(&bdf)?.rom_mapped_ipa
    }
}

impl Drop for PciBus {
    fn drop(&mut self) {
        let cur = self.bar_snap.swap(core::ptr::null_mut(), Ordering::AcqRel);
        if !cur.is_null() {
            // SAFETY: `&mut self` guarantees no concurrent MMIO readers remain.
            unsafe { drop(Box::from_raw(cur)) };
        }
        if let Ok(mut guard) = self.inner.write() {
            for addr in guard.retired_snapshots.drain(..) {
                // SAFETY: every address in `retired_snapshots` came from `Box::into_raw`.
                unsafe { drop(Box::from_raw(addr as *mut BarSnapshot)) };
            }
        }
    }
}

#[inline]
const fn align_up(val: u64, align: u64) -> u64 {
    let rem = val % align;
    if rem == 0 { val } else { val + (align - rem) }
}

// ---------------------------------------------------------------------------
// Standard PCIe Host Bridge (00:00.0) and Multi-Function Stub (00:10.0)
// ---------------------------------------------------------------------------

/// Minimal PCIe Host Bridge at `00:00.0` (`1b36:0008`, class `06:00:00`, matching QEMU `gpex-root`).
pub struct PciHostBridge {
    bdf: PciBdf,
    header: [u8; 64],
}

impl Default for PciHostBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl PciHostBridge {
    pub fn new() -> Self {
        let mut h = [0u8; 64];
        h[0x00..0x02].copy_from_slice(&0x1b36u16.to_le_bytes()); // Red Hat / QEMU
        h[0x02..0x04].copy_from_slice(&0x0008u16.to_le_bytes()); // PCIe Host Bridge
        h[0x08] = 0x00; // rev
        h[0x09] = 0x00; // prog-if
        h[0x0a] = 0x00; // subclass (Host Bridge)
        h[0x0b] = 0x06; // class (Bridge)
        h[0x0e] = 0x00; // header type 0
        h[0x2c..0x2e].copy_from_slice(&0x1af4u16.to_le_bytes());
        h[0x2e..0x30].copy_from_slice(&0x1100u16.to_le_bytes());
        Self { bdf: PciBdf::new(0, 0, 0), header: h }
    }
}

impl PciDevice for PciHostBridge {
    fn bdf(&self) -> PciBdf {
        self.bdf
    }

    fn config_read(&self, offset: u16, size: usize) -> u64 {
        crate::pci::read_le_bytes(&self.header, usize::from(offset), size)
    }

    fn config_write(&self, _offset: u16, _size: usize, _val: u64) {}

    fn bar_defs(&self) -> &[BarDef] {
        &[]
    }

    fn bar_read(&self, _bar: u8, _offset: u64, _size: usize) -> u64 {
        0
    }

    fn bar_write(&self, _bar: u8, _offset: u64, _size: usize, _val: u64) {}

    fn reset(&self) {}
}

/// Minimal benign Function 0 bridge placeholder when `00:10.1` (`kosm-bus-pci`) is attached
/// without a companion GPU at `00:10.0`, ensuring EDK2 and Linux scan function 1.
pub struct PciDummyFunc0 {
    bdf: PciBdf,
    header: [u8; 64],
}

impl PciDummyFunc0 {
    pub fn new(bus: u8, dev: u8) -> Self {
        let mut h = [0u8; 64];
        h[0x00..0x02].copy_from_slice(&0x1af4u16.to_le_bytes());
        h[0x02..0x04].copy_from_slice(&0x10f0u16.to_le_bytes());
        h[0x0a] = 0x80; // Other bridge
        h[0x0b] = 0x06; // Bridge class
        h[0x0e] = 0x80; // Multi-function bit set
        Self { bdf: PciBdf::new(bus, dev, 0), header: h }
    }
}

impl PciDevice for PciDummyFunc0 {
    fn bdf(&self) -> PciBdf {
        self.bdf
    }

    fn config_read(&self, offset: u16, size: usize) -> u64 {
        crate::pci::read_le_bytes(&self.header, usize::from(offset), size)
    }

    fn config_write(&self, _offset: u16, _size: usize, _val: u64) {}

    fn bar_defs(&self) -> &[BarDef] {
        &[]
    }

    fn bar_read(&self, _bar: u8, _offset: u64, _size: usize) -> u64 {
        0
    }

    fn bar_write(&self, _bar: u8, _offset: u64, _size: usize, _val: u64) {}

    fn reset(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pci::ecam::PciEcamDevice;

    struct OptionRomTestDevice {
        bdf: PciBdf,
        header: [u8; 64],
        rom: Vec<u8>,
        rom_size: u32,
    }

    impl OptionRomTestDevice {
        fn new(bdf: PciBdf, rom_size: u32) -> Self {
            let mut header = [0u8; 64];
            header[0x00..0x02].copy_from_slice(&0x1af4u16.to_le_bytes());
            header[0x02..0x04].copy_from_slice(&0x10f1u16.to_le_bytes());
            header[0x0a] = 0x80;
            header[0x0b] = 0x03;

            let mut rom = vec![0u8; 512];
            // Standard PCI Option ROM signature 0x55 0xAA + PCIR header.
            rom[0] = 0x55;
            rom[1] = 0xaa;
            rom[24..26].copy_from_slice(&0x001cu16.to_le_bytes());
            rom[0x1c..0x20].copy_from_slice(b"PCIR");
            rom[0x100..0x108].copy_from_slice(&0xdead_beef_cafe_babeu64.to_le_bytes());

            Self { bdf, header, rom, rom_size }
        }
    }

    impl PciDevice for OptionRomTestDevice {
        fn bdf(&self) -> PciBdf {
            self.bdf
        }

        fn config_read(&self, offset: u16, size: usize) -> u64 {
            crate::pci::read_le_bytes(&self.header, usize::from(offset), size)
        }

        fn config_write(&self, _offset: u16, _size: usize, _val: u64) {}

        fn bar_defs(&self) -> &[BarDef] {
            &[]
        }

        fn bar_read(&self, _bar: u8, _offset: u64, _size: usize) -> u64 {
            0
        }

        fn bar_write(&self, _bar: u8, _offset: u64, _size: usize, _val: u64) {}

        fn rom_size(&self) -> u32 {
            self.rom_size
        }

        fn rom_read(&self, offset: u64, size: usize) -> u64 {
            crate::pci::read_le_bytes(&self.rom, offset as usize, size)
        }

        fn reset(&self) {}
    }

    #[test]
    fn expansion_rom_bar_sizing_enable_relocation_and_read_dispatch() {
        let bus = Arc::new(PciBus::new());
        let bdf = PciBdf::new(0, 0x10, 0);
        let rom_size = 0x1_0000u32; // 64 KiB
        let dev = Arc::new(OptionRomTestDevice::new(bdf, rom_size));
        bus.add_device(dev).unwrap();

        let ecam = bus.ecam_device();
        let mmio32 = bus.mmio32_device();
        let rom_reg_off = PciEcamDevice::encode_offset(bdf, 0x30);
        let cmd_off = PciEcamDevice::encode_offset(bdf, 0x04);

        // Pre-allocated base is inside PCIE_MMIO32, 64 KiB aligned, and initially disabled (bit 0 = 0).
        let initial_reg = ecam.read(rom_reg_off, 4) as u32;
        assert_eq!(initial_reg & 1, 0);
        assert!(u64::from(initial_reg) >= PCIE_MMIO32_BASE);
        assert_eq!(initial_reg % rom_size, 0);
        assert_eq!(bus.mapped_rom_ipa(bdf), None);

        // Standard PCI Expansion ROM size probe (0xFFFF_F800): returns ~(rom_size - 1) | 0.
        ecam.write(rom_reg_off, 4, 0xffff_f800);
        assert_eq!(ecam.read(rom_reg_off, 4) as u32, !(rom_size - 1));
        assert_eq!(bus.mapped_rom_ipa(bdf), None);

        // Size probe with bit 0 set (0xFFFF_FFFF): returns ~(rom_size - 1) | 1, never mapped.
        ecam.write(cmd_off, 2, u64::from(PCI_COMMAND_MEMORY));
        ecam.write(rom_reg_off, 4, 0xffff_ffff);
        assert_eq!(ecam.read(rom_reg_off, 4) as u32, (!(rom_size - 1)) | 1);
        assert_eq!(bus.mapped_rom_ipa(bdf), None);

        // Program base without enable bit -> still inactive.
        let addr1 = PCIE_MMIO32_BASE + 0x0010_0000;
        ecam.write(rom_reg_off, 4, addr1);
        assert_eq!(bus.mapped_rom_ipa(bdf), None);
        assert_eq!(mmio32.read(addr1 - PCIE_MMIO32_BASE, 2), 0);

        // Set enable bit (bit 0 = 1) with PCI_COMMAND_MEMORY disabled -> still inactive.
        ecam.write(cmd_off, 2, 0);
        ecam.write(rom_reg_off, 4, addr1 | 1);
        assert_eq!(bus.mapped_rom_ipa(bdf), None);
        assert_eq!(mmio32.read(addr1 - PCIE_MMIO32_BASE, 2), 0);

        // Enable PCI_COMMAND_MEMORY -> ROM becomes active and readable at addr1!
        ecam.write(cmd_off, 2, u64::from(PCI_COMMAND_MEMORY));
        assert_eq!(bus.mapped_rom_ipa(bdf), Some(addr1));
        let rel1 = addr1 - PCIE_MMIO32_BASE;
        assert_eq!(mmio32.read(rel1, 1), 0x55);
        assert_eq!(mmio32.read(rel1 + 1, 1), 0xaa);
        assert_eq!(mmio32.read(rel1, 2), 0xaa55);
        assert_eq!(mmio32.read(rel1 + 0x1c, 4), u64::from(u32::from_le_bytes(*b"PCIR")));
        assert_eq!(mmio32.read(rel1 + 0x100, 8), 0xdead_beef_cafe_babe);

        // Writes to ROM aperture are ignored (ROM is read-only).
        mmio32.write(rel1, 4, 0x1234_5678);
        assert_eq!(mmio32.read(rel1, 2), 0xaa55);

        // Dynamic relocation while enabled.
        let addr2 = PCIE_MMIO32_BASE + 0x0020_0000;
        ecam.write(rom_reg_off, 4, addr2 | 1);
        assert_eq!(bus.mapped_rom_ipa(bdf), Some(addr2));
        assert_eq!(mmio32.read(rel1, 2), 0);
        assert_eq!(mmio32.read(addr2 - PCIE_MMIO32_BASE, 2), 0xaa55);

        // Disable via bit 0 = 0 (as EDK2 PciBusDxe does after copying the ROM).
        ecam.write(rom_reg_off, 4, addr2);
        assert_eq!(bus.mapped_rom_ipa(bdf), None);
        assert_eq!(mmio32.read(addr2 - PCIE_MMIO32_BASE, 2), 0);

        // Re-enable and verify reset_all() disables ROM cleanly.
        ecam.write(rom_reg_off, 4, addr2 | 1);
        assert_eq!(bus.mapped_rom_ipa(bdf), Some(addr2));
        bus.reset_all();
        assert_eq!(bus.mapped_rom_ipa(bdf), None);
        assert_eq!(ecam.read(rom_reg_off, 4) & 1, 0);
    }

    #[test]
    fn expansion_rom_rejects_invalid_sizes() {
        let bus = PciBus::new();
        assert!(bus.add_device(Arc::new(OptionRomTestDevice::new(PciBdf::new(0, 1, 0), 2048))).is_err());
        assert!(bus.add_device(Arc::new(OptionRomTestDevice::new(PciBdf::new(0, 2, 0), 6000))).is_err());
    }

    #[test]
    fn lock_free_mmio_bar_dispatch_handles_concurrent_relocations_safely() {
        use std::sync::atomic::{AtomicBool, AtomicU64};

        struct AtomicBarTestDevice {
            bdf: PciBdf,
            bars: [BarDef; 1],
            reg: AtomicU64,
        }

        impl PciDevice for AtomicBarTestDevice {
            fn bdf(&self) -> PciBdf {
                self.bdf
            }
            fn config_read(&self, _offset: u16, _size: usize) -> u64 {
                0
            }
            fn config_write(&self, _offset: u16, _size: usize, _val: u64) {}
            fn bar_defs(&self) -> &[BarDef] {
                &self.bars
            }
            fn bar_read(&self, bar: u8, offset: u64, _size: usize) -> u64 {
                if bar == 0 && offset == 0x10 { self.reg.load(Ordering::Acquire) } else { 0 }
            }
            fn bar_write(&self, bar: u8, offset: u64, _size: usize, val: u64) {
                if bar == 0 && offset == 0x10 {
                    self.reg.store(val, Ordering::Release);
                }
            }
            fn reset(&self) {
                self.reg.store(0, Ordering::Release);
            }
        }

        let bus = Arc::new(PciBus::new());
        let bdf = PciBdf::new(0, 3, 0);
        let dev = Arc::new(AtomicBarTestDevice {
            bdf,
            bars: [BarDef { index: 0, size: 0x10000, kind: BarKind::Mem32 }],
            reg: AtomicU64::new(0),
        });
        bus.add_device(dev).unwrap();

        let ecam = bus.ecam_device();
        let addr_a = PCIE_MMIO32_BASE + 0x0010_0000;
        let addr_b = PCIE_MMIO32_BASE + 0x0020_0000;
        ecam.write(PciEcamDevice::encode_offset(bdf, 0x10), 4, addr_a);
        ecam.write(PciEcamDevice::encode_offset(bdf, 0x04), 2, u64::from(PCI_COMMAND_MEMORY));

        let done = Arc::new(AtomicBool::new(false));
        let start = Arc::new(std::sync::Barrier::new(5));
        let mut readers = Vec::new();
        for t in 0..4u64 {
            let b = Arc::clone(&bus);
            let d = Arc::clone(&done);
            let s = Arc::clone(&start);
            readers.push(std::thread::spawn(move || {
                s.wait();
                let mut ops = 0u64;
                while !d.load(Ordering::Relaxed) || ops < 64 {
                    let target = if (ops + t).is_multiple_of(2) { addr_a } else { addr_b };
                    b.mmio_write(target + 0x10, 4, 0x55aa_0000 | (ops & 0xffff));
                    let _ = b.mmio_read(target + 0x10, 4);
                    ops += 1;
                }
                assert!(ops >= 64);
            }));
        }

        // Start relocations only once all 4 reader threads are running concurrently.
        start.wait();
        for i in 0..64u32 {
            let next = if i % 2 == 0 { addr_b } else { addr_a };
            ecam.write(PciEcamDevice::encode_offset(bdf, 0x10), 4, next);
            assert_eq!(bus.mapped_bar_ipa(bdf, 0), Some(next));
            std::thread::yield_now();
        }

        done.store(true, Ordering::Relaxed);
        for h in readers {
            h.join().unwrap();
        }
        assert_eq!(bus.mmio_read(addr_a + 0x10, 4) & 0xffff_0000, 0x55aa_0000);
    }
}
