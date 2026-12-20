// SPDX-License-Identifier: GPL-2.0-or-later
//! PCIe AHCI 1.3.1 (`ich9-ahci`, `8086:2922`, class `01:06:01`) controller with 1–2 ATAPI
//! CD/DVD-ROM ports supporting EDK2 `ArmVirtQemu`, Linux (`ahci` + `sr_mod`), and Windows 11
//! ARM64 (`storahci.sys` + `cdrom.sys`).

mod atapi;
mod media;
mod port;
mod regs;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub use media::CdromMedia;
use port::{AhciPort, execute_command_slot};
use regs::*;

use crate::layout::INTID_PCIE_INTA;
use crate::mem::GuestMemory;
use crate::pci::bus::{BarDef, BarKind, PCI_COMMAND_INTX_DISABLE, PciBdf, PciDevice};
use crate::pci::msi::{MSI_CAP_SIZE, MsiState};
use crate::traits::IrqSink;

// ---------------------------------------------------------------------------
// Public Configuration
// ---------------------------------------------------------------------------

/// Configuration for creating an [`AhciPci`] controller (`ich9-ahci`).
#[derive(Clone, Debug)]
pub struct AhciConfig {
    /// PCI Bus/Device/Function address.
    pub bdf: PciBdf,
    /// Legacy INTx GIC SPI INTID (swizzled for `bdf`).
    pub intx_intid: u32,
    /// Configured ATAPI CD-ROM ports (typically 1 or 2; `None` = empty removable tray).
    pub ports: Vec<Option<PathBuf>>,
}

impl Default for AhciConfig {
    fn default() -> Self {
        let bdf = PciBdf::new(0, 3, 0);
        Self { bdf, intx_intid: INTID_PCIE_INTA + (u32::from(bdf.dev) % 4), ports: vec![None] }
    }
}

// ---------------------------------------------------------------------------
// Internal HBA State
// ---------------------------------------------------------------------------

struct HbaState {
    ghc: u32,
    is: u32,
    ports: Vec<AhciPort>,
    intx_asserted: bool,
}

impl HbaState {
    fn new(ports: Vec<AhciPort>) -> Self {
        Self { ghc: GHC_AE, is: 0, ports, intx_asserted: false }
    }

    fn cap_value(&self) -> u32 {
        let np = ((self.ports.len().saturating_sub(1)) as u32) & 0x1f;
        CAP_S64A | CAP_ISS_GEN3 | CAP_SAM | CAP_NCS_32 | np
    }

    fn pi_value(&self) -> u32 {
        (1u32 << self.ports.len()) - 1
    }

    fn active_port_irq_mask(&self) -> u32 {
        let mut mask = 0u32;
        for (idx, port) in self.ports.iter().enumerate() {
            if (port.is & port.ie) != 0 {
                mask |= 1u32 << idx;
            }
        }
        mask
    }
}

// ---------------------------------------------------------------------------
// AhciPci Public Controller
// ---------------------------------------------------------------------------

/// PCIe AHCI 1.3.1 (`ich9-ahci`) controller with 1–2 removable ATAPI CD-ROM ports.
pub struct AhciPci {
    bdf: PciBdf,
    intx_intid: u32,
    num_ports: usize,
    bars: [BarDef; 1],
    mem: Arc<GuestMemory>,
    irq_sink: Arc<dyn IrqSink>,
    msi: MsiState,
    intx_disabled: AtomicBool,
    pci_intx_pending: AtomicBool,
    pci_cfg: Mutex<PciConfigRegs>,
    port_rd_bytes: Vec<AtomicU64>,
    state: Mutex<HbaState>,
}

impl AhciPci {
    /// Construct a new AHCI 1.3.1 controller with the configured ATAPI CD-ROM ports.
    pub fn new(cfg: AhciConfig, mem: Arc<GuestMemory>, irq_sink: Arc<dyn IrqSink>) -> io::Result<Self> {
        let num_ports = cfg.ports.len();
        if num_ports == 0 || num_ports > MAX_AHCI_PORTS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("ahci: port count {num_ports} must be in 1..={MAX_AHCI_PORTS}"),
            ));
        }

        let mut ports = Vec::with_capacity(num_ports);
        let mut port_rd_bytes = Vec::with_capacity(num_ports);
        for (idx, path_opt) in cfg.ports.iter().enumerate() {
            let media = match path_opt {
                Some(path) => Some(CdromMedia::open(path)?),
                None => None,
            };
            ports.push(AhciPort::new(idx, media));
            port_rd_bytes.push(AtomicU64::new(0));
        }

        let bars = [BarDef { index: AHCI_ABAR_INDEX, size: AHCI_ABAR_SIZE, kind: BarKind::Mem32 }];
        Ok(Self {
            bdf: cfg.bdf,
            intx_intid: cfg.intx_intid,
            num_ports,
            bars,
            mem,
            irq_sink,
            msi: MsiState::new(1),
            intx_disabled: AtomicBool::new(false),
            pci_intx_pending: AtomicBool::new(false),
            pci_cfg: Mutex::new(PciConfigRegs::new(num_ports)),
            port_rd_bytes,
            state: Mutex::new(HbaState::new(ports)),
        })
    }

    /// Short device identifier matching QEMU's `ich9-ahci`.
    pub const fn name(&self) -> &'static str {
        "ich9-ahci"
    }

    /// Live-swap or eject the disc mounted on `port`.
    ///
    /// Returns `Err("tray is locked")` if the guest locked the tray via `PREVENT ALLOW MEDIUM
    /// REMOVAL` and `force` is `false`.
    pub fn change_disc(&self, port: usize, path: Option<&Path>, force: bool) -> Result<(), String> {
        if port >= self.num_ports {
            return Err(format!("ahci: port {port} out of range (ports={})", self.num_ports));
        }

        // Fast-path lock check before touching host filesystem.
        if !force {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.ports[port].atapi.is_tray_locked() {
                return Err("tray is locked".to_string());
            }
        }

        // Open and validate replacement media outside the controller lock.
        let new_media = match path {
            Some(p) => Some(CdromMedia::open(p).map_err(|e| format!("ahci: open '{}': {e}", p.display()))?),
            None => None,
        };

        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !force && st.ports[port].atapi.is_tray_locked() {
            return Err("tray is locked".to_string());
        }

        let p = &mut st.ports[port];
        p.atapi.swap_media(new_media, force);
        let fis = build_d2h_fis(true, ATA_STAT_DRDY | ATA_STAT_DSC, 0x00, 0, 0, 0, 0, 0);
        p.write_rx_fis(&self.mem, RX_FIS_D2H_REG_OFF, &fis);
        p.is |= PXIS_PRCS | PXIS_DHRS;
        self.reconcile_irq_locked(&mut st, false);
        Ok(())
    }

    /// Eject the disc mounted on `port` (respecting `tray_locked` unless `force` is `true`).
    pub fn eject_disc(&self, port: usize, force: bool) -> Result<(), String> {
        self.change_disc(port, None, force)
    }

    /// Cumulative 2048-byte sector read bytes on Port 0 (used for installer boot detection).
    pub fn cd_rd_bytes(&self) -> u64 {
        self.port_rd_bytes[0].load(Ordering::Relaxed)
    }

    /// Cumulative 2048-byte sector read bytes summed across all configured ports.
    pub fn total_cd_rd_bytes(&self) -> u64 {
        self.port_rd_bytes.iter().fold(0u64, |acc, c| acc.saturating_add(c.load(Ordering::Relaxed)))
    }

    /// Reconcile `IS`, PCI Interrupt Status, Single-MSI delivery, and legacy INTx SPI level.
    fn reconcile_irq_locked(&self, st: &mut HbaState, retrigger_msi_if_nonzero: bool) {
        let prev_is = st.is;
        st.is |= st.active_port_irq_mask();
        let ghc_ie = (st.ghc & GHC_IE) != 0;
        let msi_enabled = self.msi.is_enabled();

        let raw_intx_pending = !msi_enabled && ghc_ie && st.is != 0;
        self.pci_intx_pending.store(raw_intx_pending, Ordering::Release);

        if msi_enabled {
            if st.intx_asserted {
                st.intx_asserted = false;
                let _ = self.irq_sink.set_spi(self.intx_intid, false);
            }
            if ghc_ie && st.is != 0 && (prev_is == 0 || retrigger_msi_if_nonzero) {
                self.msi.raise(0, self.irq_sink.as_ref());
            }
        } else {
            let want_intx = raw_intx_pending && !self.intx_disabled.load(Ordering::Acquire);
            if want_intx != st.intx_asserted {
                st.intx_asserted = want_intx;
                let _ = self.irq_sink.set_spi(self.intx_intid, want_intx);
            }
        }
    }

    fn reset_hba_locked(&self, st: &mut HbaState) {
        st.ghc = GHC_AE;
        st.is = 0;
        for port in &mut st.ports {
            port.reset_hba();
        }
        self.reconcile_irq_locked(st, false);
    }

    // -----------------------------------------------------------------------
    // PCI Configuration Space (Type 0 + PM 0x40 + MSI 0x50 + ICH9 MAP/PCS)
    // -----------------------------------------------------------------------

    fn build_config_page(&self) -> [u8; 256] {
        let mut cfg = [0u8; 256];
        let p = self.pci_cfg.lock().unwrap_or_else(|e| e.into_inner());

        cfg[0x00..0x02].copy_from_slice(&PCI_VENDOR_INTEL.to_le_bytes());
        cfg[0x02..0x04].copy_from_slice(&PCI_DEVICE_ICH9_AHCI.to_le_bytes());
        let mut status = PCI_STATUS_CAP_LIST;
        if self.pci_intx_pending.load(Ordering::Acquire) {
            status |= PCI_STATUS_INTERRUPT;
        }
        cfg[0x06..0x08].copy_from_slice(&status.to_le_bytes());
        cfg[0x08] = PCI_REVISION_ICH9;
        cfg[0x09] = PCI_PROGIF_AHCI;
        cfg[0x0a] = PCI_SUBCLASS_SATA;
        cfg[0x0b] = PCI_CLASS_MASS_STORAGE;
        cfg[0x0e] = 0x00;
        cfg[0x2c..0x2e].copy_from_slice(&PCI_SUBSYS_VENDOR_QEMU.to_le_bytes());
        cfg[0x2e..0x30].copy_from_slice(&PCI_SUBSYS_DEVICE_QEMU.to_le_bytes());
        cfg[0x34] = CAP_PM_OFF as u8;
        cfg[0x3c] = p.interrupt_line;
        cfg[0x3d] = 0x01; // INTA#

        // Power Management Capability at 0x40 (8 bytes, next = 0x50).
        let pm = usize::from(CAP_PM_OFF);
        cfg[pm] = PCI_CAP_ID_PM;
        cfg[pm + 1] = CAP_MSI_OFF as u8;
        cfg[pm + 2..pm + 4].copy_from_slice(&PCI_PM_CAP_VER_1_2.to_le_bytes());
        cfg[pm + 4..pm + 6].copy_from_slice(&p.pm_csr.to_le_bytes());

        // MSI Capability at 0x50 (24 bytes, 64-bit + PVM, 1 vector, next = 0x00).
        let msi_base = usize::from(CAP_MSI_OFF);
        for dw in 0..(MSI_CAP_SIZE / 4) {
            let v = self.msi.cap_read(dw * 4, 4, 0) as u32;
            let pos = msi_base + usize::from(dw * 4);
            cfg[pos..pos + 4].copy_from_slice(&v.to_le_bytes());
        }

        // Intel ICH9 SATA config registers (MAP at 0x90, PCS at 0x92).
        cfg[ICH9_MAP_OFF] = ICH9_MAP_AHCI;
        let present_mask = ((1u16 << self.num_ports) - 1) << 8;
        let pcs = present_mask | u16::from(p.ich9_pcs_enable);
        cfg[ICH9_PCS_OFF..ICH9_PCS_OFF + 2].copy_from_slice(&pcs.to_le_bytes());

        cfg
    }

    // -----------------------------------------------------------------------
    // BAR 5 (ABAR) 32-bit Register Dispatch
    // -----------------------------------------------------------------------

    fn read_dword(&self, aligned_off: u64) -> u32 {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.read_dword_locked(&st, aligned_off)
    }

    fn read_dword_locked(&self, st: &HbaState, aligned_off: u64) -> u32 {
        if aligned_off < PORT_REGS_BASE {
            match aligned_off {
                REG_CAP => st.cap_value(),
                REG_GHC => st.ghc | GHC_AE,
                REG_IS => st.is,
                REG_PI => st.pi_value(),
                REG_VS => AHCI_VERSION_1_3_1,
                REG_CAP2 | REG_BOHC => 0,
                _ => 0,
            }
        } else {
            let rel = aligned_off - PORT_REGS_BASE;
            let port_idx = (rel / PORT_REGS_STRIDE) as usize;
            let reg_off = rel % PORT_REGS_STRIDE;
            st.ports.get(port_idx).map_or(0, |p| p.read_reg(reg_off))
        }
    }

    fn is_rw1c_reg(aligned_off: u64) -> bool {
        if aligned_off == REG_IS {
            return true;
        }
        if aligned_off >= PORT_REGS_BASE {
            let reg_off = (aligned_off - PORT_REGS_BASE) % PORT_REGS_STRIDE;
            return matches!(reg_off, PORT_IS | PORT_SERR);
        }
        false
    }

    fn write_dword(&self, aligned_off: u64, val: u32) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.write_dword_locked(&mut st, aligned_off, val);
    }

    fn write_dword_locked(&self, st: &mut HbaState, aligned_off: u64, val: u32) {
        if aligned_off < PORT_REGS_BASE {
            match aligned_off {
                REG_GHC => {
                    if (val & GHC_HR) != 0 {
                        self.reset_hba_locked(st);
                        return;
                    }
                    let old_ie = (st.ghc & GHC_IE) != 0;
                    let new_ie = (val & GHC_IE) != 0;
                    st.ghc = GHC_AE | (val & GHC_IE);
                    self.reconcile_irq_locked(st, !old_ie && new_ie);
                }
                REG_IS => {
                    let port_mask = st.pi_value();
                    st.is &= !(val & port_mask);
                    self.reconcile_irq_locked(st, true);
                }
                _ => {}
            }
            return;
        }

        let rel = aligned_off - PORT_REGS_BASE;
        let port_idx = (rel / PORT_REGS_STRIDE) as usize;
        let reg_off = rel % PORT_REGS_STRIDE;
        if port_idx >= st.ports.len() {
            return;
        }

        match reg_off {
            PORT_CLB => st.ports[port_idx].clb = val & !0x3ff,
            PORT_CLBU => st.ports[port_idx].clbu = val,
            PORT_FB => st.ports[port_idx].fb = val & !0xff,
            PORT_FBU => st.ports[port_idx].fbu = val,
            PORT_IS => {
                st.ports[port_idx].is &= !val;
                self.reconcile_irq_locked(st, false);
            }
            PORT_IE => {
                st.ports[port_idx].ie = val;
                self.reconcile_irq_locked(st, false);
            }
            PORT_CMD => st.ports[port_idx].write_cmd(val, &self.mem),
            PORT_SCTL => st.ports[port_idx].write_sctl(val, &self.mem),
            PORT_SERR => st.ports[port_idx].serr &= !val,
            PORT_SACT => st.ports[port_idx].sact |= val,
            PORT_CI => self.write_port_ci_locked(st, port_idx, val),
            _ => {}
        }
    }

    fn write_port_ci_locked(&self, st: &mut HbaState, port_idx: usize, val: u32) {
        if !st.ports[port_idx].st_enabled() {
            return;
        }
        st.ports[port_idx].ci |= val;
        if st.ports[port_idx].ci == 0 {
            return;
        }

        for slot in 0u32..32 {
            let bit = 1u32 << slot;
            if (st.ports[port_idx].ci & bit) == 0 {
                continue;
            }
            let port = &mut st.ports[port_idx];
            port.cmd = (port.cmd & !PXCMD_CCS_MASK) | ((slot << PXCMD_CCS_SHIFT) & PXCMD_CCS_MASK);
            execute_command_slot(port_idx, slot, port, &self.mem, &self.port_rd_bytes[port_idx]);
            port.ci &= !bit;
        }

        self.reconcile_irq_locked(st, false);
    }
}

// ---------------------------------------------------------------------------
// PciDevice Trait Implementation
// ---------------------------------------------------------------------------

impl PciDevice for AhciPci {
    fn bdf(&self) -> PciBdf {
        self.bdf
    }

    fn config_read(&self, offset: u16, size: usize) -> u64 {
        if offset >= 256 {
            return 0;
        }
        let cfg = self.build_config_page();
        crate::pci::read_le_bytes(&cfg, usize::from(offset), size)
    }

    fn config_write(&self, offset: u16, size: usize, val: u64) {
        if (CAP_MSI_OFF..CAP_MSI_OFF + MSI_CAP_SIZE).contains(&offset) {
            self.msi.cap_write(offset - CAP_MSI_OFF, size, val, self.irq_sink.as_ref());
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            self.reconcile_irq_locked(&mut st, false);
            return;
        }

        let bytes = val.to_le_bytes();
        let n = size.min(4);
        let mut p = self.pci_cfg.lock().unwrap_or_else(|e| e.into_inner());
        for (i, &b) in bytes.iter().take(n).enumerate() {
            let pos = offset.saturating_add(i as u16);
            match pos {
                0x3c => p.interrupt_line = b,
                0x44 => {
                    let cur = (p.pm_csr & !PCI_PM_CTRL_STATE_MASK) | (u16::from(b) & PCI_PM_CTRL_STATE_MASK);
                    p.pm_csr = cur | PCI_PM_CTRL_NO_SOFT_RESET;
                }
                0x92 => p.ich9_pcs_enable = b & 0x3f,
                _ => {}
            }
        }
    }

    fn bar_defs(&self) -> &[BarDef] {
        &self.bars
    }

    fn bar_read(&self, bar: u8, offset: u64, size: usize) -> u64 {
        if bar != AHCI_ABAR_INDEX || offset >= AHCI_ABAR_SIZE {
            return 0;
        }
        if size == 8 && offset.is_multiple_of(4) && offset + 4 < AHCI_ABAR_SIZE {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let lo = u64::from(self.read_dword_locked(&st, offset));
            let hi = u64::from(self.read_dword_locked(&st, offset + 4));
            return (hi << 32) | lo;
        }
        let aligned = offset & !3;
        let shift = ((offset & 3) * 8) as u32;
        let dw = self.read_dword(aligned);
        let mask = match size {
            1 => 0xffu64,
            2 => 0xffffu64,
            _ => 0xffff_ffffu64,
        };
        (u64::from(dw) >> shift) & mask
    }

    fn bar_write(&self, bar: u8, offset: u64, size: usize, val: u64) {
        if bar != AHCI_ABAR_INDEX || offset >= AHCI_ABAR_SIZE {
            return;
        }
        if size == 8 && offset.is_multiple_of(4) && offset + 4 < AHCI_ABAR_SIZE {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            self.write_dword_locked(&mut st, offset, (val & 0xffff_ffff) as u32);
            self.write_dword_locked(&mut st, offset + 4, (val >> 32) as u32);
            return;
        }
        let aligned = offset & !3;
        if size == 4 && offset == aligned {
            self.write_dword(aligned, val as u32);
            return;
        }
        let shift = ((offset & 3) * 8) as u32;
        let byte_mask: u32 = match size {
            1 => 0xffu32.checked_shl(shift).unwrap_or(0),
            2 => 0xffffu32.checked_shl(shift).unwrap_or(0),
            _ => u32::MAX,
        };
        let shifted = (val as u32).checked_shl(shift).unwrap_or(0) & byte_mask;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let merged = if Self::is_rw1c_reg(aligned) {
            // Never accidentally clear unwritten RW1C bits during sub-dword writes.
            shifted
        } else {
            let cur = self.read_dword_locked(&st, aligned);
            (cur & !byte_mask) | shifted
        };
        self.write_dword_locked(&mut st, aligned, merged);
    }

    fn on_command_changed(&self, command: u16) {
        self.intx_disabled.store((command & PCI_COMMAND_INTX_DISABLE) != 0, Ordering::Release);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.reconcile_irq_locked(&mut st, false);
    }

    fn reset(&self) {
        self.msi.reset();
        self.intx_disabled.store(false, Ordering::Release);
        *self.pci_cfg.lock().unwrap_or_else(|e| e.into_inner()) = PciConfigRegs::new(self.num_ports);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.reset_hba_locked(&mut st);
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_atapi;
