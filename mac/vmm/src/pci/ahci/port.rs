// SPDX-License-Identifier: GPL-2.0-or-later
//! Per-port AHCI 1.3.1 register state (`AhciPort`), COMRESET/SRST handling, and
//! Command List / Command Header / H2D FIS / PRDT execution engine.

use std::sync::atomic::AtomicU64;

use super::atapi::{AtapiOutcome, AtapiState};
use super::media::{CdromMedia, PrdtError, PrdtWriter};
use super::regs::*;
use crate::mem::GuestMemory;

/// Register, FIS, and ATAPI logical unit state for one implemented AHCI port.
pub(super) struct AhciPort {
    pub(super) clb: u32,
    pub(super) clbu: u32,
    pub(super) fb: u32,
    pub(super) fbu: u32,
    pub(super) is: u32,
    pub(super) ie: u32,
    pub(super) cmd: u32,
    pub(super) tfd: u32,
    pub(super) sig: u32,
    pub(super) ssts: u32,
    pub(super) sctl: u32,
    pub(super) serr: u32,
    pub(super) sact: u32,
    pub(super) ci: u32,
    pub(super) srst: bool,
    pub(super) init_fis_pending: bool,
    pub(super) atapi: AtapiState,
    pub(super) io_buf: Box<[u8; STREAM_CHUNK_BYTES]>,
}

impl AhciPort {
    pub(super) fn new(port_idx: usize, media: Option<CdromMedia>) -> Self {
        Self {
            clb: 0,
            clbu: 0,
            fb: 0,
            fbu: 0,
            is: 0,
            ie: 0,
            cmd: PXCMD_POD | PXCMD_SUD,
            tfd: PXTFD_READY,
            sig: PXSIG_ATAPI,
            ssts: PXSSTS_PRESENT_GEN3_ACTIVE,
            sctl: 0,
            serr: 0,
            sact: 0,
            ci: 0,
            srst: false,
            init_fis_pending: true,
            atapi: AtapiState::new(port_idx, media),
            io_buf: Box::new([0u8; STREAM_CHUNK_BYTES]),
        }
    }

    #[inline]
    pub(super) fn clb_gpa(&self) -> u64 {
        (u64::from(self.clbu) << 32) | u64::from(self.clb)
    }

    #[inline]
    pub(super) fn fb_gpa(&self) -> u64 {
        (u64::from(self.fbu) << 32) | u64::from(self.fb)
    }

    #[inline]
    pub(super) const fn fre_enabled(&self) -> bool {
        (self.cmd & PXCMD_FRE) != 0
    }

    #[inline]
    pub(super) const fn st_enabled(&self) -> bool {
        (self.cmd & PXCMD_ST) != 0
    }

    pub(super) fn write_rx_fis(&self, mem: &GuestMemory, offset: u64, fis: &[u8; 20]) {
        let fb = self.fb_gpa();
        if self.fre_enabled()
            && fb != 0
            && let Some(gpa) = fb.checked_add(offset)
        {
            let _ = mem.write_bytes(gpa, fis);
        }
    }

    pub(super) fn write_signature_fis(&mut self, mem: &GuestMemory, interrupt: bool) {
        let fis = build_d2h_fis(interrupt, ATA_STAT_DRDY | ATA_STAT_DSC, 0x01, 0x01, 0x14, 0xeb, 0x00, 0x01);
        self.write_rx_fis(mem, RX_FIS_D2H_REG_OFF, &fis);
        self.init_fis_pending = false;
    }

    pub(super) fn reset_hba(&mut self) {
        self.clb = 0;
        self.clbu = 0;
        self.fb = 0;
        self.fbu = 0;
        self.is = 0;
        self.ie = 0;
        self.cmd = PXCMD_POD | PXCMD_SUD;
        self.tfd = PXTFD_READY;
        self.sig = PXSIG_ATAPI;
        self.ssts = PXSSTS_PRESENT_GEN3_ACTIVE;
        self.sctl = 0;
        self.serr = 0;
        self.sact = 0;
        self.ci = 0;
        self.srst = false;
        self.init_fis_pending = true;
        self.atapi.reset_transport();
    }

    pub(super) fn finish_comreset(&mut self, mem: &GuestMemory) {
        self.tfd = PXTFD_READY;
        self.sig = PXSIG_ATAPI;
        self.ssts = PXSSTS_PRESENT_GEN3_ACTIVE;
        self.serr = 0;
        self.sact = 0;
        self.ci = 0;
        self.srst = false;
        self.atapi.reset_transport();
        if self.fre_enabled() && self.fb_gpa() != 0 {
            self.write_signature_fis(mem, false);
        } else {
            self.init_fis_pending = true;
        }
    }

    pub(super) fn read_reg(&self, reg_off: u64) -> u32 {
        match reg_off {
            PORT_CLB => self.clb,
            PORT_CLBU => self.clbu,
            PORT_FB => self.fb,
            PORT_FBU => self.fbu,
            PORT_IS => self.is,
            PORT_IE => self.ie,
            PORT_CMD => self.cmd,
            PORT_TFD => self.tfd,
            PORT_SIG => self.sig,
            PORT_SSTS => self.ssts,
            PORT_SCTL => self.sctl,
            PORT_SERR => self.serr,
            PORT_SACT => self.sact,
            PORT_CI => self.ci,
            _ => 0,
        }
    }

    pub(super) fn write_cmd(&mut self, val: u32, mem: &GuestMemory) {
        let old_cmd = self.cmd;
        let old_st = (old_cmd & PXCMD_ST) != 0;
        let old_fre = (old_cmd & PXCMD_FRE) != 0;

        let new_st = (val & PXCMD_ST) != 0;
        let new_fre = (val & PXCMD_FRE) != 0;
        let ccs = old_cmd & PXCMD_CCS_MASK;

        let mut next = (val & PXCMD_WRITABLE_MASK) | ccs;
        if new_fre {
            next |= PXCMD_FR;
        }
        if new_st {
            next |= PXCMD_CR;
        }
        self.cmd = next;

        // CLO (Command List Override, self-clearing): clears BSY and DRQ in PxTFD.
        if (val & PXCMD_CLO) != 0 {
            self.tfd &= !u32::from(ATA_STAT_BSY | ATA_STAT_DRQ);
        }

        // Stopping command engine clears PxCI and PxSACT per AHCI 1.3.1 Section 10.1.2.
        if old_st && !new_st {
            self.ci = 0;
            self.sact = 0;
        }

        // Enabling FIS Receive delivers pending initial D2H signature FIS if PxFB is programmed.
        if !old_fre && new_fre && self.init_fis_pending && self.fb_gpa() != 0 {
            self.write_signature_fis(mem, false);
        }
    }

    pub(super) fn write_sctl(&mut self, val: u32, mem: &GuestMemory) {
        let old_det = self.sctl & PXSCTL_DET_MASK;
        let new_det = val & PXSCTL_DET_MASK;
        self.sctl = val & 0x0fff;

        match new_det {
            PXSCTL_DET_COMRESET => self.ssts = 0,
            PXSCTL_DET_DISABLE => self.ssts = PXSSTS_OFFLINE,
            0 if old_det == PXSCTL_DET_COMRESET => self.finish_comreset(mem),
            0 if old_det == PXSCTL_DET_DISABLE => self.ssts = PXSSTS_PRESENT_GEN3_ACTIVE,
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Command Header / H2D FIS / ATA & ATAPI Execution Engine
// ---------------------------------------------------------------------------

fn write_prdbc(mem: &GuestMemory, hdr_gpa: u64, prdbc: u32) {
    if let Some(gpa) = hdr_gpa.checked_add(4) {
        let _ = mem.write_u32_le(gpa, prdbc);
    }
}

fn fail_host_bus(port: &mut AhciPort, mem: &GuestMemory, is_bits: u32) {
    let status = ATA_STAT_DRDY | ATA_STAT_ERR;
    port.tfd = (u32::from(ATA_ERR_ABRT) << 8) | u32::from(status);
    let d2h = build_d2h_fis(true, status, ATA_ERR_ABRT, 0, 0, 0, 0, 0);
    port.write_rx_fis(mem, RX_FIS_D2H_REG_OFF, &d2h);
    port.is |= is_bits | PXIS_TFES | PXIS_DHRS;
}

/// Execute one AHCI command header in `slot` on `port_idx`.
pub(super) fn execute_command_slot(
    port_idx: usize,
    slot: u32,
    port: &mut AhciPort,
    mem: &GuestMemory,
    rd_counter: &AtomicU64,
) {
    let clb = port.clb_gpa();
    let Some(hdr_gpa) = (clb != 0).then(|| clb.checked_add(u64::from(slot) * 32)).flatten() else {
        fail_host_bus(port, mem, PXIS_HBFS);
        return;
    };

    let mut hdr = [0u8; 16];
    if mem.read_bytes(hdr_gpa, &mut hdr).is_none() {
        fail_host_bus(port, mem, PXIS_HBFS);
        return;
    }

    let dw0 = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let cfl = (dw0 & 0x1f) as usize;
    let prdtl = (dw0 >> 16) as u16;
    let ctba_lo = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]) & !0x7f;
    let ctba_hi = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]);
    let ctba = (u64::from(ctba_hi) << 32) | u64::from(ctba_lo);

    if !(5..=16).contains(&cfl) || ctba == 0 {
        write_prdbc(mem, hdr_gpa, 0);
        fail_host_bus(port, mem, PXIS_HBFS);
        return;
    }

    let mut cfis = [0u8; 20];
    if mem.read_bytes(ctba, &mut cfis).is_none() {
        write_prdbc(mem, hdr_gpa, 0);
        fail_host_bus(port, mem, PXIS_HBFS);
        return;
    }

    if cfis[0] != FIS_TYPE_REG_H2D {
        write_prdbc(mem, hdr_gpa, 0);
        let status = ATA_STAT_DRDY | ATA_STAT_DSC | ATA_STAT_ERR;
        port.tfd = (u32::from(ATA_ERR_ABRT) << 8) | u32::from(status);
        let d2h = build_d2h_fis(true, status, ATA_ERR_ABRT, 0, 0, 0, 0, 0);
        port.write_rx_fis(mem, RX_FIS_D2H_REG_OFF, &d2h);
        port.is |= PXIS_DHRS | PXIS_TFES;
        return;
    }

    // Device Control update (`C == 0`): handle Software Reset (`SRST`) cleanly.
    if (cfis[1] & H2D_FLAG_CMD) == 0 {
        write_prdbc(mem, hdr_gpa, 0);
        if (cfis[15] & ATA_CTL_SRST) != 0 {
            port.srst = true;
            port.tfd = PXTFD_READY;
        } else if port.srst {
            port.srst = false;
            port.sig = PXSIG_ATAPI;
            port.tfd = PXTFD_READY;
            port.atapi.device_reset();
            port.write_signature_fis(mem, false);
        }
        return;
    }

    // Validate PRDT bounds and descriptors before executing any ATA/ATAPI command.
    let Some(mut prdt) = PrdtWriter::parse(mem, ctba, prdtl) else {
        write_prdbc(mem, hdr_gpa, 0);
        fail_host_bus(port, mem, PXIS_HBFS);
        return;
    };

    match cfis[2] {
        ATA_CMD_IDENTIFY_PACKET => {
            let id = build_identify_packet_data(port_idx);
            match prdt.write(&id) {
                Ok(written) => {
                    write_prdbc(mem, hdr_gpa, written as u32);
                    port.tfd = PXTFD_READY;
                    let pio = build_pio_setup_fis(
                        true,
                        ATA_STAT_DRDY | ATA_STAT_DSC | ATA_STAT_DRQ,
                        0,
                        ATA_STAT_DRDY | ATA_STAT_DSC,
                        written.min(usize::from(u16::MAX)) as u16,
                        0x02,
                    );
                    port.write_rx_fis(mem, RX_FIS_PIO_SETUP_OFF, &pio);
                    let d2h = build_d2h_fis(true, ATA_STAT_DRDY | ATA_STAT_DSC, 0, 0, 0, 0, 0, 0);
                    port.write_rx_fis(mem, RX_FIS_D2H_REG_OFF, &d2h);
                    port.is |= PXIS_PSS | PXIS_DHRS | if prdt.saw_interrupt() { PXIS_DPS } else { 0 };
                }
                Err(PrdtError::HostBusDataError) => {
                    write_prdbc(mem, hdr_gpa, prdt.bytes_written() as u32);
                    fail_host_bus(port, mem, PXIS_HBDS);
                }
            }
        }
        ATA_CMD_IDENTIFY => {
            // Abort ATA IDENTIFY DEVICE and re-advertise ATAPI signature (`0xEB140101`).
            write_prdbc(mem, hdr_gpa, 0);
            port.sig = PXSIG_ATAPI;
            let status = ATA_STAT_DRDY | ATA_STAT_DSC | ATA_STAT_ERR;
            port.tfd = (u32::from(ATA_ERR_ABRT) << 8) | u32::from(status);
            let d2h = build_d2h_fis(true, status, ATA_ERR_ABRT, 0x01, 0x14, 0xeb, 0x00, 0x01);
            port.write_rx_fis(mem, RX_FIS_D2H_REG_OFF, &d2h);
            port.is |= PXIS_DHRS | PXIS_TFES;
        }
        ATA_CMD_DEVICE_RESET => {
            write_prdbc(mem, hdr_gpa, 0);
            port.sig = PXSIG_ATAPI;
            port.tfd = PXTFD_READY;
            port.atapi.device_reset();
            let d2h = build_d2h_fis(true, ATA_STAT_DRDY | ATA_STAT_DSC, 0x01, 0x01, 0x14, 0xeb, 0x00, 0x01);
            port.write_rx_fis(mem, RX_FIS_D2H_REG_OFF, &d2h);
            port.is |= PXIS_DHRS;
        }
        ATA_CMD_SET_FEATURES
        | ATA_CMD_STANDBY_IMMEDIATE
        | ATA_CMD_IDLE_IMMEDIATE
        | ATA_CMD_FLUSH_CACHE
        | ATA_CMD_FLUSH_CACHE_EXT => {
            write_prdbc(mem, hdr_gpa, 0);
            port.tfd = PXTFD_READY;
            let d2h = build_d2h_fis(true, ATA_STAT_DRDY | ATA_STAT_DSC, 0, 0, 0, 0, cfis[7], 0);
            port.write_rx_fis(mem, RX_FIS_D2H_REG_OFF, &d2h);
            port.is |= PXIS_DHRS;
        }
        ATA_CMD_CHECK_POWER_MODE => {
            write_prdbc(mem, hdr_gpa, 0);
            port.tfd = PXTFD_READY;
            let d2h = build_d2h_fis(true, ATA_STAT_DRDY | ATA_STAT_DSC, 0, 0, 0, 0, cfis[7], 0xff);
            port.write_rx_fis(mem, RX_FIS_D2H_REG_OFF, &d2h);
            port.is |= PXIS_DHRS;
        }
        ATA_CMD_PACKET => {
            let Some(acmd_gpa) = ctba.checked_add(0x40) else {
                write_prdbc(mem, hdr_gpa, 0);
                fail_host_bus(port, mem, PXIS_HBFS);
                return;
            };
            let mut cdb = [0u8; 12];
            if mem.read_bytes(acmd_gpa, &mut cdb).is_none() {
                write_prdbc(mem, hdr_gpa, 0);
                fail_host_bus(port, mem, PXIS_HBFS);
                return;
            }
            let is_dma = (cfis[3] & 0x01) != 0;
            let outcome = port.atapi.execute(&cdb, &mut prdt, &mut port.io_buf, rd_counter);
            let written = prdt.bytes_written();
            write_prdbc(mem, hdr_gpa, written as u32);

            match outcome {
                AtapiOutcome::Good => {
                    port.tfd = PXTFD_READY;
                    let mut is_bits = PXIS_DHRS;
                    if !is_dma && written > 0 {
                        let pio = build_pio_setup_fis(
                            true,
                            ATA_STAT_DRDY | ATA_STAT_DSC | ATA_STAT_DRQ,
                            0,
                            ATA_STAT_DRDY | ATA_STAT_DSC,
                            written.min(usize::from(u16::MAX)) as u16,
                            0x02,
                        );
                        port.write_rx_fis(mem, RX_FIS_PIO_SETUP_OFF, &pio);
                        is_bits |= PXIS_PSS;
                    }
                    let d2h = build_d2h_fis(true, ATA_STAT_DRDY | ATA_STAT_DSC, 0, 0, 0, 0, 0, 0x03);
                    port.write_rx_fis(mem, RX_FIS_D2H_REG_OFF, &d2h);
                    if prdt.saw_interrupt() {
                        is_bits |= PXIS_DPS;
                    }
                    port.is |= is_bits;
                }
                AtapiOutcome::CheckCondition(sk) => {
                    let status = ATA_STAT_DRDY | ATA_STAT_DSC | ATA_STAT_ERR;
                    let error = if sk == 0 { ATA_ERR_ABRT } else { (sk & 0x0f) << 4 };
                    port.tfd = (u32::from(error) << 8) | u32::from(status);
                    let d2h = build_d2h_fis(true, status, error, 0, 0, 0, 0, 0x03);
                    port.write_rx_fis(mem, RX_FIS_D2H_REG_OFF, &d2h);
                    port.is |= PXIS_DHRS | PXIS_TFES;
                }
                AtapiOutcome::HostBusDataError => {
                    fail_host_bus(port, mem, PXIS_HBDS);
                }
            }
        }
        _ => {
            write_prdbc(mem, hdr_gpa, 0);
            let status = ATA_STAT_DRDY | ATA_STAT_DSC | ATA_STAT_ERR;
            port.tfd = (u32::from(ATA_ERR_ABRT) << 8) | u32::from(status);
            let d2h = build_d2h_fis(true, status, ATA_ERR_ABRT, 0, 0, 0, cfis[7], 0);
            port.write_rx_fis(mem, RX_FIS_D2H_REG_OFF, &d2h);
            port.is |= PXIS_DHRS | PXIS_TFES;
        }
    }
}
