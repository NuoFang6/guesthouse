// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Lightweight, deterministic in-memory hypervisor backend for entitlement-free VMM tests.

use std::collections::{BTreeMap, VecDeque};

use crate::{ACTLR_EL1_ENTSO, GicParams, HvError, IpaGranule, MemoryFlags, Result, VcpuExit, sys};

/// Default GICv3 redistributor stride per vCPU (two 64 KiB frames).
const REDISTRIBUTOR_STRIDE: u64 = 0x20000;
/// Default SPI range modeled by [`FakeHypervisor`] (`32..=1019`, matching Apple Silicon GICv3).
const DEFAULT_SPI_BASE: u32 = 32;
const DEFAULT_SPI_COUNT: u32 = 988;

/// One mapped guest physical memory region tracked by [`FakeHypervisor`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeMapping {
    pub ipa: u64,
    pub flags: MemoryFlags,
    pub data: Vec<u8>,
}

impl FakeMapping {
    /// Length of the mapping in bytes.
    pub fn size(&self) -> usize {
        self.data.len()
    }

    /// Exclusive end guest physical address.
    pub fn end_ipa(&self) -> u64 {
        self.ipa.saturating_add(self.data.len() as u64)
    }
}

/// Configuration for the fake in-kernel GICv3.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeGicConfig {
    pub distributor_base: Option<u64>,
    pub redistributor_base: Option<u64>,
    pub msi_region_base: Option<u64>,
    pub msi_intid_base: u32,
    pub msi_intid_count: u32,
}

/// Logged GIC interrupt or reset event recorded by [`FakeHypervisor`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FakeGicEvent {
    Spi { intid: u32, level: bool },
    Msi { address: u64, intid: u32 },
    Reset,
}

/// Deterministic in-memory vCPU state and synthetic exit queue.
#[derive(Clone, Debug)]
pub struct FakeVcpu {
    id: u64,
    regs: BTreeMap<sys::hv_reg_t, u64>,
    simd_regs: BTreeMap<sys::hv_simd_fp_reg_t, [u8; 16]>,
    sme_state: sys::hv_vcpu_sme_state_t,
    sys_regs: BTreeMap<sys::hv_sys_reg_t, u64>,
    vtimer_mask: bool,
    vtimer_offset: u64,
    exec_time: u64,
    wfi_time: u64,
    pending_irq: bool,
    pending_fiq: bool,
    serror: bool,
    trap_debug_exceptions: bool,
    trap_debug_reg_accesses: bool,
    tso_supported: bool,
    exits: VecDeque<VcpuExit>,
    tlbi_log: Vec<(sys::hv_tlbi_op_t, u64)>,
}

impl FakeVcpu {
    fn new(id: u64) -> Self {
        Self {
            id,
            regs: BTreeMap::new(),
            simd_regs: BTreeMap::new(),
            sme_state: sys::hv_vcpu_sme_state_t::default(),
            sys_regs: BTreeMap::new(),
            vtimer_mask: false,
            vtimer_offset: 0,
            exec_time: 0,
            wfi_time: 0,
            pending_irq: false,
            pending_fiq: false,
            serror: false,
            trap_debug_exceptions: false,
            trap_debug_reg_accesses: false,
            tso_supported: true,
            exits: VecDeque::new(),
            tlbi_log: Vec::new(),
        }
    }

    /// vCPU handle identifier.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Control whether `ACTLR_EL1.EnTSO` writes latch (default `true`).
    pub fn set_tso_supported(&mut self, supported: bool) {
        self.tso_supported = supported;
    }

    /// Read a general-purpose or control register (`X0`–`X30`, `PC`, `FPCR`, `FPSR`, `CPSR`).
    pub fn reg(&self, reg: sys::hv_reg_t) -> Result<u64> {
        if reg > sys::HV_REG_CPSR {
            return Err(HvError::BadArgument);
        }
        Ok(*self.regs.get(&reg).unwrap_or(&0))
    }

    /// Write a general-purpose or control register.
    pub fn set_reg(&mut self, reg: sys::hv_reg_t, value: u64) -> Result<()> {
        if reg > sys::HV_REG_CPSR {
            return Err(HvError::BadArgument);
        }
        self.regs.insert(reg, value);
        Ok(())
    }

    /// Read a 128-bit SIMD&FP register (`Q0`–`Q31`).
    pub fn simd_fp_reg(&self, reg: sys::hv_simd_fp_reg_t) -> Result<[u8; 16]> {
        if reg > sys::HV_SIMD_FP_REG_Q31 {
            return Err(HvError::BadArgument);
        }
        Ok(*self.simd_regs.get(&reg).unwrap_or(&[0u8; 16]))
    }

    /// Write a 128-bit SIMD&FP register (`Q0`–`Q31`).
    pub fn set_simd_fp_reg(&mut self, reg: sys::hv_simd_fp_reg_t, value: [u8; 16]) -> Result<()> {
        if reg > sys::HV_SIMD_FP_REG_Q31 {
            return Err(HvError::BadArgument);
        }
        self.simd_regs.insert(reg, value);
        Ok(())
    }

    /// Read the simulated SME PSTATE (`PSTATE.SM` and `PSTATE.ZA`).
    pub fn sme_state(&self) -> Result<sys::hv_vcpu_sme_state_t> {
        Ok(self.sme_state)
    }

    /// Set the simulated SME PSTATE (`PSTATE.SM` and `PSTATE.ZA`).
    pub fn set_sme_state(&mut self, state: &sys::hv_vcpu_sme_state_t) -> Result<()> {
        self.sme_state = *state;
        Ok(())
    }

    /// Read a system register.
    pub fn sys_reg(&self, reg: sys::hv_sys_reg_t) -> Result<u64> {
        Ok(*self.sys_regs.get(&reg).unwrap_or(&0))
    }

    /// Write a system register (`ACTLR_EL1` masks to `EnTSO` when supported).
    pub fn set_sys_reg(&mut self, reg: sys::hv_sys_reg_t, value: u64) -> Result<()> {
        let stored = if reg == sys::HV_SYS_REG_ACTLR_EL1 {
            if self.tso_supported { value & ACTLR_EL1_ENTSO } else { 0 }
        } else {
            value
        };
        self.sys_regs.insert(reg, stored);
        Ok(())
    }

    /// Enable `ACTLR_EL1.EnTSO` (bit 1) and read back to verify it latched.
    pub fn enable_tso(&mut self) -> Result<bool> {
        let cur = self.sys_reg(sys::HV_SYS_REG_ACTLR_EL1)?;
        self.set_sys_reg(sys::HV_SYS_REG_ACTLR_EL1, cur | ACTLR_EL1_ENTSO)?;
        let readback = self.sys_reg(sys::HV_SYS_REG_ACTLR_EL1)?;
        Ok((readback & ACTLR_EL1_ENTSO) != 0)
    }

    pub fn vtimer_mask(&self) -> bool {
        self.vtimer_mask
    }

    pub fn set_vtimer_mask(&mut self, masked: bool) {
        self.vtimer_mask = masked;
    }

    pub fn vtimer_offset(&self) -> u64 {
        self.vtimer_offset
    }

    pub fn set_vtimer_offset(&mut self, offset: u64) {
        self.vtimer_offset = offset;
    }

    pub fn exec_time(&self) -> u64 {
        self.exec_time
    }

    pub fn set_exec_time(&mut self, ticks: u64) {
        self.exec_time = ticks;
    }

    pub fn wait_for_interrupt_time(&self) -> u64 {
        self.wfi_time
    }

    pub fn set_wait_for_interrupt_time(&mut self, ticks: u64) {
        self.wfi_time = ticks;
    }

    pub fn pending_interrupt(&self, int_type: sys::hv_interrupt_type_t) -> Result<bool> {
        match int_type {
            sys::HV_INTERRUPT_TYPE_IRQ => Ok(self.pending_irq),
            sys::HV_INTERRUPT_TYPE_FIQ => Ok(self.pending_fiq),
            _ => Err(HvError::BadArgument),
        }
    }

    pub fn set_pending_interrupt(&mut self, int_type: sys::hv_interrupt_type_t, pending: bool) -> Result<()> {
        match int_type {
            sys::HV_INTERRUPT_TYPE_IRQ => {
                self.pending_irq = pending;
                Ok(())
            }
            sys::HV_INTERRUPT_TYPE_FIQ => {
                self.pending_fiq = pending;
                Ok(())
            }
            _ => Err(HvError::BadArgument),
        }
    }

    pub fn serror(&self) -> bool {
        self.serror
    }

    pub fn set_serror(&mut self, pending: bool) {
        self.serror = pending;
    }

    pub fn trap_debug_exceptions(&self) -> bool {
        self.trap_debug_exceptions
    }

    pub fn set_trap_debug_exceptions(&mut self, value: bool) {
        self.trap_debug_exceptions = value;
    }

    pub fn trap_debug_reg_accesses(&self) -> bool {
        self.trap_debug_reg_accesses
    }

    pub fn set_trap_debug_reg_accesses(&mut self, value: bool) {
        self.trap_debug_reg_accesses = value;
    }

    /// Enqueue one synthetic exit to be returned by the next [`FakeVcpu::run`].
    pub fn push_exit(&mut self, exit: VcpuExit) {
        self.exits.push_back(exit);
    }

    /// Enqueue multiple synthetic exits in FIFO order.
    pub fn push_exits(&mut self, exits: impl IntoIterator<Item = VcpuExit>) {
        self.exits.extend(exits);
    }

    /// Pop the next queued synthetic exit, returning [`VcpuExit::Canceled`] when empty.
    pub fn run(&mut self) -> Result<VcpuExit> {
        let exit = self.exits.pop_front().unwrap_or(VcpuExit::Canceled);
        if matches!(exit, VcpuExit::VtimerActivated) {
            self.vtimer_mask = true;
        }
        // Pending direct IRQ/FIQ are cleared on exit just like hv_vcpu_run().
        self.pending_irq = false;
        self.pending_fiq = false;
        Ok(exit)
    }

    /// Record a TLB invalidation operation.
    pub fn invalidate_tlb(&mut self, op: sys::hv_tlbi_op_t, param: u64) -> Result<()> {
        self.tlbi_log.push((op, param));
        Ok(())
    }

    /// Recorded TLB invalidation operations.
    pub fn tlbi_log(&self) -> &[(sys::hv_tlbi_op_t, u64)] {
        &self.tlbi_log
    }
}

/// Deterministic in-memory hypervisor model for VMM unit and integration tests.
#[derive(Clone, Debug)]
pub struct FakeHypervisor {
    ipa_size: u32,
    ipa_granule: IpaGranule,
    el2_enabled: bool,
    gic: Option<FakeGicConfig>,
    gic_events: Vec<FakeGicEvent>,
    gic_distributor_regs: BTreeMap<sys::hv_gic_distributor_reg_t, u64>,
    gic_msi_regs: BTreeMap<sys::hv_gic_msi_reg_t, u64>,
    gic_state_blob: Vec<u8>,
    mappings: Vec<FakeMapping>,
    vcpus: BTreeMap<u64, FakeVcpu>,
    next_vcpu_id: u64,
}

impl Default for FakeHypervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeHypervisor {
    /// Create a fake VM using 16 KiB IPA granule and 40-bit IPA space.
    pub fn new() -> Self {
        Self {
            ipa_size: 40,
            ipa_granule: IpaGranule::Kb16,
            el2_enabled: false,
            gic: None,
            gic_events: Vec::new(),
            gic_distributor_regs: BTreeMap::new(),
            gic_msi_regs: BTreeMap::new(),
            gic_state_blob: Vec::new(),
            mappings: Vec::new(),
            vcpus: BTreeMap::new(),
            next_vcpu_id: 0,
        }
    }

    pub fn with_ipa_size(mut self, bits: u32) -> Self {
        self.ipa_size = bits;
        self
    }

    pub fn with_granule(mut self, granule: IpaGranule) -> Self {
        self.ipa_granule = granule;
        self
    }

    pub fn with_el2_enabled(mut self, enabled: bool) -> Self {
        self.el2_enabled = enabled;
        self
    }

    pub fn ipa_size(&self) -> u32 {
        self.ipa_size
    }

    pub fn ipa_granule(&self) -> IpaGranule {
        self.ipa_granule
    }

    pub fn el2_enabled(&self) -> bool {
        self.el2_enabled
    }

    /// Return synthetic GIC parameters matching Apple Silicon's layout.
    pub fn gic_params(&self) -> GicParams {
        GicParams {
            distributor_size: 0x10000,
            distributor_base_alignment: 0x10000,
            redistributor_region_size: (REDISTRIBUTOR_STRIDE as usize) * 64,
            redistributor_size: REDISTRIBUTOR_STRIDE as usize,
            redistributor_base_alignment: 0x10000,
            msi_region_size: 0x10000,
            msi_region_base_alignment: 0x10000,
            spi_intid_base: DEFAULT_SPI_BASE,
            spi_intid_count: DEFAULT_SPI_COUNT,
            intid_pmu: u32::from(sys::HV_GIC_INT_PERFORMANCE_MONITOR),
            intid_el1_virtual_timer: u32::from(sys::HV_GIC_INT_EL1_VIRTUAL_TIMER),
            intid_el1_physical_timer: u32::from(sys::HV_GIC_INT_EL1_PHYSICAL_TIMER),
            intid_maintenance: self.el2_enabled.then_some(u32::from(sys::HV_GIC_INT_MAINTENANCE)),
            intid_el2_physical_timer: self
                .el2_enabled
                .then_some(u32::from(sys::HV_GIC_INT_EL2_PHYSICAL_TIMER)),
        }
    }

    /// Attach a GICv3 device (must be called once, before creating any vCPU).
    pub fn create_gic(&mut self, config: FakeGicConfig) -> Result<()> {
        if self.gic.is_some() {
            return Err(HvError::Exists);
        }
        if !self.vcpus.is_empty() {
            return Err(HvError::Busy);
        }
        if config.distributor_base.is_none() || config.redistributor_base.is_none() {
            return Err(HvError::BadArgument);
        }
        if config.msi_intid_count > 0 {
            if config.msi_region_base.is_none() {
                return Err(HvError::BadArgument);
            }
            let spi_end = DEFAULT_SPI_BASE + DEFAULT_SPI_COUNT;
            let msi_end =
                config.msi_intid_base.checked_add(config.msi_intid_count).ok_or(HvError::BadArgument)?;
            if config.msi_intid_base < DEFAULT_SPI_BASE || msi_end > spi_end {
                return Err(HvError::BadArgument);
            }
        }
        self.gic = Some(config);
        Ok(())
    }

    /// Reset the fake GIC and record a [`FakeGicEvent::Reset`].
    pub fn reset_gic(&mut self) -> Result<()> {
        if self.gic.is_none() {
            return Err(HvError::NoDevice);
        }
        self.gic_distributor_regs.clear();
        self.gic_msi_regs.clear();
        self.gic_events.push(FakeGicEvent::Reset);
        Ok(())
    }

    /// Assert or deassert an SPI (rejects IDs outside the SPI range or inside the MSI range).
    pub fn set_spi(&mut self, intid: u32, level: bool) -> Result<()> {
        let gic = self.gic.ok_or(HvError::NoDevice)?;
        let spi_end = DEFAULT_SPI_BASE + DEFAULT_SPI_COUNT;
        if !(DEFAULT_SPI_BASE..spi_end).contains(&intid) {
            return Err(HvError::BadArgument);
        }
        if gic.msi_intid_count > 0 {
            let msi_end = gic.msi_intid_base.saturating_add(gic.msi_intid_count);
            if (gic.msi_intid_base..msi_end).contains(&intid) {
                return Err(HvError::BadArgument);
            }
        }
        self.gic_events.push(FakeGicEvent::Spi { intid, level });
        Ok(())
    }

    /// Deliver an MSI to `GICM_SET_SPI_NSR` and log a [`FakeGicEvent::Msi`].
    pub fn send_msi(&mut self, address: u64, intid: u32) -> Result<()> {
        let gic = self.gic.ok_or(HvError::NoDevice)?;
        let msi_base = gic.msi_region_base.ok_or(HvError::BadArgument)?;
        let expected_addr = msi_base + u64::from(sys::HV_GIC_REG_GICM_SET_SPI_NSR);
        if address != expected_addr {
            return Err(HvError::BadArgument);
        }
        let msi_end = gic.msi_intid_base.saturating_add(gic.msi_intid_count);
        if !(gic.msi_intid_base..msi_end).contains(&intid) {
            return Err(HvError::BadArgument);
        }
        self.gic_events.push(FakeGicEvent::Msi { address, intid });
        Ok(())
    }

    /// Return the fake redistributor IPA for `vcpu_id`.
    pub fn redistributor_base(&self, vcpu_id: u64) -> Result<u64> {
        let gic = self.gic.ok_or(HvError::NoDevice)?;
        let base = gic.redistributor_base.ok_or(HvError::NoDevice)?;
        if !self.vcpus.contains_key(&vcpu_id) {
            return Err(HvError::BadArgument);
        }
        Ok(base + vcpu_id * REDISTRIBUTOR_STRIDE)
    }

    pub fn distributor_reg(&self, reg: sys::hv_gic_distributor_reg_t) -> Result<u64> {
        if self.gic.is_none() {
            return Err(HvError::NoDevice);
        }
        Ok(*self.gic_distributor_regs.get(&reg).unwrap_or(&0))
    }

    pub fn set_distributor_reg(&mut self, reg: sys::hv_gic_distributor_reg_t, value: u64) -> Result<()> {
        if self.gic.is_none() {
            return Err(HvError::NoDevice);
        }
        self.gic_distributor_regs.insert(reg, value);
        Ok(())
    }

    pub fn msi_reg(&self, reg: sys::hv_gic_msi_reg_t) -> Result<u64> {
        let gic = self.gic.ok_or(HvError::NoDevice)?;
        if gic.msi_region_base.is_none() {
            return Err(HvError::NoDevice);
        }
        if reg == sys::HV_GIC_REG_GICM_TYPER && !self.gic_msi_regs.contains_key(&reg) {
            let typer = (u64::from(gic.msi_intid_base) << 16) | u64::from(gic.msi_intid_count);
            return Ok(typer);
        }
        Ok(*self.gic_msi_regs.get(&reg).unwrap_or(&0))
    }

    pub fn set_msi_reg(&mut self, reg: sys::hv_gic_msi_reg_t, value: u64) -> Result<()> {
        let gic = self.gic.ok_or(HvError::NoDevice)?;
        if gic.msi_region_base.is_none() {
            return Err(HvError::NoDevice);
        }
        self.gic_msi_regs.insert(reg, value);
        Ok(())
    }

    /// Snapshot an opaque deterministic GIC state payload.
    pub fn save_gic_state(&self) -> Result<Vec<u8>> {
        if self.gic.is_none() {
            return Err(HvError::NoDevice);
        }
        if !self.gic_state_blob.is_empty() {
            return Ok(self.gic_state_blob.clone());
        }
        // Minimal deterministic header encoding version + distributor register count.
        let mut out = Vec::with_capacity(8 + self.gic_distributor_regs.len() * 10);
        out.extend_from_slice(b"FGIC");
        out.extend_from_slice(&(self.gic_distributor_regs.len() as u32).to_le_bytes());
        for (&reg, &val) in &self.gic_distributor_regs {
            out.extend_from_slice(&reg.to_le_bytes());
            out.extend_from_slice(&val.to_le_bytes());
        }
        Ok(out)
    }

    /// Restore a previously saved fake GIC state payload.
    pub fn restore_gic_state(&mut self, data: &[u8]) -> Result<()> {
        if self.gic.is_none() {
            return Err(HvError::NoDevice);
        }
        if data.len() < 8 || &data[0..4] != b"FGIC" {
            return Err(HvError::BadArgument);
        }
        let count = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
        let expected_len = 8 + count * 10;
        if data.len() != expected_len {
            return Err(HvError::BadArgument);
        }
        let (chunks, remainder) = data[8..].as_chunks::<10>();
        if !remainder.is_empty() {
            return Err(HvError::BadArgument);
        }
        let mut restored = BTreeMap::new();
        for chunk in chunks {
            let reg = u16::from_le_bytes([chunk[0], chunk[1]]);
            let val = u64::from_le_bytes([
                chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7], chunk[8], chunk[9],
            ]);
            restored.insert(reg, val);
        }
        self.gic_distributor_regs = restored;
        self.gic_state_blob = data.to_vec();
        Ok(())
    }

    /// Inspect all recorded GIC events.
    pub fn gic_events(&self) -> &[FakeGicEvent] {
        &self.gic_events
    }

    /// Drain and return all recorded GIC events.
    pub fn take_gic_events(&mut self) -> Vec<FakeGicEvent> {
        std::mem::take(&mut self.gic_events)
    }

    // --- Memory map tracker ---

    fn validate_range(&self, ipa: u64, size: usize) -> Result<u64> {
        let page = self.ipa_granule.bytes() as u64;
        if size == 0 || !ipa.is_multiple_of(page) || !(size as u64).is_multiple_of(page) {
            return Err(HvError::BadArgument);
        }
        let end = ipa.checked_add(size as u64).ok_or(HvError::BadArgument)?;
        if self.ipa_size < 64 && end > (1u64 << self.ipa_size) {
            return Err(HvError::BadArgument);
        }
        Ok(end)
    }

    /// Map zero-initialized guest RAM at `ipa`.
    pub fn map_ram(&mut self, ipa: u64, size: usize, flags: MemoryFlags) -> Result<()> {
        self.map_bytes(ipa, vec![0u8; size], flags)
    }

    /// Map explicit bytes into guest physical address space at `ipa`.
    pub fn map_bytes(&mut self, ipa: u64, data: Vec<u8>, flags: MemoryFlags) -> Result<()> {
        let end = self.validate_range(ipa, data.len())?;
        for existing in &self.mappings {
            if ipa < existing.end_ipa() && end > existing.ipa {
                return Err(HvError::Exists);
            }
        }
        self.mappings.push(FakeMapping { ipa, flags, data });
        self.mappings.sort_by_key(|m| m.ipa);
        Ok(())
    }

    /// Unmap an exact mapped region `(ipa, size)`.
    pub fn unmap(&mut self, ipa: u64, size: usize) -> Result<()> {
        self.validate_range(ipa, size)?;
        let pos = self
            .mappings
            .iter()
            .position(|m| m.ipa == ipa && m.size() == size)
            .ok_or(HvError::BadArgument)?;
        self.mappings.remove(pos);
        Ok(())
    }

    /// Update permission flags on an exact mapped region `(ipa, size)`.
    pub fn protect(&mut self, ipa: u64, size: usize, flags: MemoryFlags) -> Result<()> {
        self.validate_range(ipa, size)?;
        let mapping = self
            .mappings
            .iter_mut()
            .find(|m| m.ipa == ipa && m.size() == size)
            .ok_or(HvError::BadArgument)?;
        mapping.flags = flags;
        Ok(())
    }

    /// Read guest bytes starting at `ipa` into `buf` (checks `MemoryFlags::READ`).
    pub fn read_guest(&self, ipa: u64, buf: &mut [u8]) -> Result<()> {
        let end = ipa.checked_add(buf.len() as u64).ok_or(HvError::BadArgument)?;
        let mapping =
            self.mappings.iter().find(|m| ipa >= m.ipa && end <= m.end_ipa()).ok_or(HvError::BadArgument)?;
        if !mapping.flags.contains(MemoryFlags::READ) {
            return Err(HvError::Denied);
        }
        let offset = (ipa - mapping.ipa) as usize;
        buf.copy_from_slice(&mapping.data[offset..offset + buf.len()]);
        Ok(())
    }

    /// Write guest bytes starting at `ipa` from `src` (checks `MemoryFlags::WRITE`).
    pub fn write_guest(&mut self, ipa: u64, src: &[u8]) -> Result<()> {
        let end = ipa.checked_add(src.len() as u64).ok_or(HvError::BadArgument)?;
        let mapping = self
            .mappings
            .iter_mut()
            .find(|m| ipa >= m.ipa && end <= m.end_ipa())
            .ok_or(HvError::BadArgument)?;
        if !mapping.flags.contains(MemoryFlags::WRITE) {
            return Err(HvError::Denied);
        }
        let offset = (ipa - mapping.ipa) as usize;
        mapping.data[offset..offset + src.len()].copy_from_slice(src);
        Ok(())
    }

    /// Inspect all currently mapped guest physical regions.
    pub fn mappings(&self) -> &[FakeMapping] {
        &self.mappings
    }

    // --- vCPU management ---

    /// Spawn a new fake vCPU and return its ID.
    pub fn create_vcpu(&mut self) -> Result<u64> {
        let id = self.next_vcpu_id;
        self.next_vcpu_id += 1;
        self.vcpus.insert(id, FakeVcpu::new(id));
        Ok(id)
    }

    /// Borrow a fake vCPU by ID.
    pub fn vcpu(&self, id: u64) -> Result<&FakeVcpu> {
        self.vcpus.get(&id).ok_or(HvError::BadArgument)
    }

    /// Mutably borrow a fake vCPU by ID.
    pub fn vcpu_mut(&mut self, id: u64) -> Result<&mut FakeVcpu> {
        self.vcpus.get_mut(&id).ok_or(HvError::BadArgument)
    }

    /// Destroy a fake vCPU by ID.
    pub fn destroy_vcpu(&mut self, id: u64) -> Result<()> {
        self.vcpus.remove(&id).map(|_| ()).ok_or(HvError::BadArgument)
    }

    /// Cancel one or more vCPUs by prepending [`VcpuExit::Canceled`] to their exit queues.
    pub fn exit_vcpus(&mut self, ids: &[u64]) -> Result<()> {
        for &id in ids {
            if !self.vcpus.contains_key(&id) {
                return Err(HvError::BadArgument);
            }
        }
        for &id in ids {
            if let Some(vcpu) = self.vcpus.get_mut(&id) {
                vcpu.exits.push_front(VcpuExit::Canceled);
            }
        }
        Ok(())
    }
}
