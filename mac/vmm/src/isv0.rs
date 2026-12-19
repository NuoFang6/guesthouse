// SPDX-License-Identifier: GPL-2.0-or-later
//! Audited AArch64 `ISV=0` DataAbort instruction decoder, Stage-1 VA->IPA page-table walker,
//! and faulting-access emulator.
//!
//! Covers single load/store (unscaled, pre/post-indexed, unprivileged, unsigned-offset,
//! register-offset) for GPR and SIMD/FP registers, pair load/store (`LDP`/`STP`/`LDNP`/
//! `STNP`/`LDPSW`/`STGP`), `PRFM`, and `DC` cache maintenance on MMIO.
//! Enforces single-page and direction matching against the hardware-reported fault address.

use guesthouse_hvf_sys::HvError;

use crate::layout::ARCH_MIN_PAGE_SIZE;
use crate::mem::GuestPhysReader;
use crate::mmio::MmioRouter;

// ---------------------------------------------------------------------------
// Stage-1 ARMv8-A Page-Table Walker (4 KiB, 16 KiB, and 64 KiB granules)
// ---------------------------------------------------------------------------

/// Minimal EL1 Stage-1 MMU configuration needed to translate a guest VA (such as faulting `PC`)
/// into a guest physical address (IPA).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Stage1MmuState {
    pub sctlr_el1: u64,
    pub tcr_el1: u64,
    pub ttbr0_el1: u64,
    pub ttbr1_el1: u64,
}

/// Output address bits `[47:12]` in ARMv8-A 64-bit translation descriptors (covers 40-bit IPA).
const DESC_OA_MASK_48: u64 = 0x0000_FFFF_FFFF_F000;
/// `TTBRx_EL1` base address bits `[47:1]` (strips ASID `[63:48]` and CnP bit 0).
const TTBR_BADDR_MASK: u64 = 0x0000_FFFF_FFFF_FFFE;

/// Translate an EL1/EL0 guest virtual address `va` to a guest physical address (IPA) using
/// the guest's Stage-1 page tables stored in `phys`.
///
/// - When `SCTLR_EL1.M == 0` (MMU disabled, e.g. early UEFI), returns `Some(va)` directly.
/// - Supports 4 KiB, 16 KiB, and 64 KiB translation granules with 2/3/4-level tables and
///   block or page descriptors under both `TTBR0_EL1` (lower half) and `TTBR1_EL1` (upper half).
pub fn translate_va_to_ipa(
    mmu: &Stage1MmuState,
    va: u64,
    phys: &dyn GuestPhysReader,
) -> Option<u64> {
    // SCTLR_EL1.M (bit 0) == 0: MMU disabled, flat VA == IPA.
    if (mmu.sctlr_el1 & 1) == 0 {
        return Some(va);
    }

    let is_upper = ((va >> 55) & 1) != 0;
    let (tsz, tg_shift, epd, ttbr) = if !is_upper {
        let t0sz = (mmu.tcr_el1 & 0x3f) as u32;
        let tg0 = (mmu.tcr_el1 >> 14) & 0x3;
        let shift = match tg0 {
            0b00 => 12u32, // 4 KiB
            0b10 => 14u32, // 16 KiB
            0b01 => 16u32, // 64 KiB
            _ => return None,
        };
        let epd0 = ((mmu.tcr_el1 >> 7) & 1) != 0;
        (t0sz, shift, epd0, mmu.ttbr0_el1)
    } else {
        let t1sz = ((mmu.tcr_el1 >> 16) & 0x3f) as u32;
        let tg1 = (mmu.tcr_el1 >> 30) & 0x3;
        let shift = match tg1 {
            0b10 => 12u32, // 4 KiB
            0b01 => 14u32, // 16 KiB
            0b11 => 16u32, // 64 KiB
            _ => return None,
        };
        let epd1 = ((mmu.tcr_el1 >> 23) & 1) != 0;
        (t1sz, shift, epd1, mmu.ttbr1_el1)
    };

    if epd {
        return None;
    }

    // Valid T*SZ range for 48-bit / 39-bit / 36-bit / etc. VAs.
    if !(16..=48).contains(&tsz) {
        return None;
    }
    let ia_bits = 64 - tsz;
    if ia_bits <= tg_shift {
        return None;
    }

    // Verify canonical address bits `[55:ia_bits]` match the selected TTBR half.
    if ia_bits < 56 {
        let upper_mask = ((1u64 << (56 - ia_bits)) - 1) << ia_bits;
        let upper_bits = va & upper_mask;
        if !is_upper && upper_bits != 0 {
            return None;
        }
        if is_upper && upper_bits != upper_mask {
            return None;
        }
    }

    let stride = tg_shift - 3; // 9 for 4 KiB, 11 for 16 KiB, 13 for 64 KiB
    let resolved_bits = ia_bits - tg_shift;
    let levels = resolved_bits.div_ceil(stride);
    if levels == 0 || levels > 4 {
        return None;
    }
    let start_level = 4 - levels;
    let page_mask = (1u64 << tg_shift) - 1;

    let mut table_base = ttbr & TTBR_BADDR_MASK;
    for level in start_level..=3 {
        let shift = tg_shift + (3 - level) * stride;
        let idx_bits = if level == start_level { ia_bits - shift } else { stride };
        let index = (va >> shift) & ((1u64 << idx_bits) - 1);
        let desc_ipa = table_base.checked_add(index * 8)?;

        let mut raw = [0u8; 8];
        if !phys.read_phys(desc_ipa, &mut raw) {
            return None;
        }
        let desc = u64::from_le_bytes(raw);

        // Bit 0: valid descriptor.
        if (desc & 1) == 0 {
            return None;
        }
        let is_table_or_page = (desc & 2) != 0;

        if level == 3 {
            // Level 3 must be a page descriptor (bits [1:0] == 0b11).
            if !is_table_or_page {
                return None;
            }
            let oa = desc & DESC_OA_MASK_48 & !page_mask;
            return Some(oa | (va & page_mask));
        }

        if !is_table_or_page {
            // Block descriptor (valid at levels 1 and 2 for 4 KiB, level 2 for 16 KiB / 64 KiB).
            let block_allowed = (tg_shift == 12 && (level == 1 || level == 2))
                || (tg_shift != 12 && level == 2);
            if !block_allowed {
                return None;
            }
            let block_mask = (1u64 << shift) - 1;
            let oa = desc & DESC_OA_MASK_48 & !block_mask;
            return Some(oa | (va & block_mask));
        }

        // Next-level table descriptor.
        table_base = desc & DESC_OA_MASK_48 & !page_mask;
    }

    None
}

// ---------------------------------------------------------------------------
// AArch64 Load/Store Instruction Decoder
// ---------------------------------------------------------------------------

/// Addressing mode for single-register loads and stores.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AddrMode {
    /// `base + offset` (unscaled immediate, unsigned offset, or unprivileged), no writeback.
    Offset(i64),
    /// `base + offset`, write back `base + offset` into `Rn`.
    PreIndex(i64),
    /// Access at `base`, write back `base + offset` into `Rn`.
    PostIndex(i64),
    /// `base + extend_reg(Rm, option, shift)`.
    RegOffset { rm: u8, option: u8, shift: u8 },
}

/// Decoded AArch64 instruction supported by `ISV=0` emulation.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DecodedInsn {
    /// Single GPR load/store (`LDR`/`STR`/`LDUR`/`STUR`/`LDTR`/`STTR` + signed variants).
    GprSingle {
        is_write: bool,
        rt: u8,
        rn: u8,
        size: usize,
        sign_extend: bool,
        /// When `true`, target is a 32-bit `W` register (upper 32 bits zeroed).
        width_32: bool,
        addr: AddrMode,
    },
    /// Single SIMD/FP load/store (`B`/`H`/`S`/`D`/`Q`, 1/2/4/8/16 bytes).
    SimdSingle {
        is_write: bool,
        rt: u8,
        rn: u8,
        size: usize,
        addr: AddrMode,
    },
    /// Pair GPR load/store (`LDP`/`STP`/`LDNP`/`STNP`/`LDPSW`/`STGP`).
    GprPair {
        is_write: bool,
        rt: u8,
        rt2: u8,
        rn: u8,
        elem_size: usize,
        sign_extend: bool,
        addr: AddrMode,
    },
    /// Pair SIMD/FP load/store (`LDP`/`STP`/`LDNP`/`STNP` for `S`/`D`/`Q`).
    SimdPair {
        is_write: bool,
        rt: u8,
        rt2: u8,
        rn: u8,
        elem_size: usize,
        addr: AddrMode,
    },
    /// Prefetch (`PRFM`) or data-cache maintenance (`DC *`) on MMIO: harmless no-op.
    Nop,
}

#[inline]
const fn sign_extend_bits(val: u64, from_bits: u32) -> u64 {
    let shift = 64 - from_bits;
    (((val << shift) as i64) >> shift) as u64
}

/// Decode a 32-bit little-endian AArch64 instruction word for `ISV=0` MMIO emulation.
pub fn decode_insn(insn: u32) -> Option<DecodedInsn> {
    // SYS CRn=C7 (DC CIVAC, DC CVAC, DC ZVA, etc.) -> NOP on MMIO.
    if (insn & 0xFFF8_F000) == 0xD508_7000 {
        return Some(DecodedInsn::Nop);
    }

    let op_group = (insn >> 27) & 0b111;
    match op_group {
        0b111 => decode_single_ldst(insn),
        0b101 => decode_pair_ldst(insn),
        _ => None,
    }
}

fn decode_single_ldst(insn: u32) -> Option<DecodedInsn> {
    let size_field = ((insn >> 30) & 0x3) as u8;
    let is_simd = ((insn >> 26) & 1) != 0;
    let mode = (insn >> 24) & 0x3;
    let opc = ((insn >> 22) & 0x3) as u8;
    let rn = ((insn >> 5) & 0x1f) as u8;
    let rt = (insn & 0x1f) as u8;

    // Determine element scale (`0..=4`), direction, and extension semantics.
    let (is_write, scale, sign_extend, width_32, is_prfm) = if !is_simd {
        match opc {
            0b00 => (true, size_field, false, false, false),
            0b01 => (false, size_field, false, size_field < 3, false),
            0b10 => {
                if size_field == 3 {
                    (false, 3, false, false, true)
                } else {
                    (false, size_field, true, false, false)
                }
            }
            0b11 => {
                if size_field < 2 {
                    (false, size_field, true, true, false)
                } else {
                    return None;
                }
            }
            _ => unreachable!(),
        }
    } else {
        match opc {
            0b00 => (true, size_field, false, false, false),
            0b01 => (false, size_field, false, false, false),
            0b10 if size_field == 0 => (true, 4, false, false, false),
            0b11 if size_field == 0 => (false, 4, false, false, false),
            _ => return None,
        }
    };

    let elem_size = 1usize << scale;

    let addr = match mode {
        // Unsigned scaled 12-bit offset.
        0b01 => {
            if is_prfm {
                return Some(DecodedInsn::Nop);
            }
            let imm12 = ((insn >> 10) & 0xfff) as i64;
            AddrMode::Offset(imm12 << scale)
        }
        // Unscaled / post-index / unprivileged / pre-index / register-offset.
        0b00 => {
            let bit21 = (insn >> 21) & 1;
            let idx_bits = (insn >> 10) & 0x3;
            if bit21 == 0 {
                let imm9 = sign_extend_bits(((insn >> 12) & 0x1ff) as u64, 9) as i64;
                match idx_bits {
                    0b00 => {
                        if is_prfm {
                            return Some(DecodedInsn::Nop);
                        }
                        AddrMode::Offset(imm9)
                    }
                    0b01 => {
                        if is_prfm {
                            return None;
                        }
                        AddrMode::PostIndex(imm9)
                    }
                    0b10 => {
                        // Unprivileged load/store exists for GPR only (not SIMD or PRFM).
                        if is_simd || is_prfm {
                            return None;
                        }
                        AddrMode::Offset(imm9)
                    }
                    0b11 => {
                        if is_prfm {
                            return None;
                        }
                        AddrMode::PreIndex(imm9)
                    }
                    _ => unreachable!(),
                }
            } else {
                // Register offset requires bits [11:10] == 0b10.
                if idx_bits != 0b10 {
                    return None;
                }
                let rm = ((insn >> 16) & 0x1f) as u8;
                let option = ((insn >> 13) & 0x7) as u8;
                let s = ((insn >> 12) & 1) != 0;
                if is_prfm {
                    return if (option & 0b010) != 0 { Some(DecodedInsn::Nop) } else { None };
                }
                let shift = if s { scale } else { 0 };
                AddrMode::RegOffset { rm, option, shift }
            }
        }
        _ => return None,
    };

    if is_simd {
        Some(DecodedInsn::SimdSingle { is_write, rt, rn, size: elem_size, addr })
    } else {
        Some(DecodedInsn::GprSingle {
            is_write,
            rt,
            rn,
            size: elem_size,
            sign_extend,
            width_32,
            addr,
        })
    }
}

fn decode_pair_ldst(insn: u32) -> Option<DecodedInsn> {
    let opc = ((insn >> 30) & 0x3) as u8;
    let is_simd = ((insn >> 26) & 1) != 0;
    let mode = (insn >> 23) & 0x7;
    let is_load = ((insn >> 22) & 1) != 0;
    let imm7 = sign_extend_bits(((insn >> 15) & 0x7f) as u64, 7) as i64;
    let rt2 = ((insn >> 10) & 0x1f) as u8;
    let rn = ((insn >> 5) & 0x1f) as u8;
    let rt = (insn & 0x1f) as u8;

    let (scale, imm_scale, sign_extend) = if !is_simd {
        match opc {
            0b00 => (2u8, 2u8, false),
            0b01 => {
                if mode == 0b000 {
                    // LDNP/STNP do not have opc=01 encodings.
                    return None;
                }
                if is_load {
                    (2u8, 2u8, true) // LDPSW
                } else {
                    (3u8, 4u8, false) // STGP: 16-byte granule offset, tag op is NOP on MMIO
                }
            }
            0b10 => (3u8, 3u8, false),
            _ => return None,
        }
    } else {
        match opc {
            0b00 => (2u8, 2u8, false), // S (4 bytes)
            0b01 => (3u8, 3u8, false), // D (8 bytes)
            0b10 => (4u8, 4u8, false), // Q (16 bytes)
            _ => return None,
        }
    };

    let offset = imm7 << imm_scale;
    let addr = match mode {
        0b000 | 0b010 => AddrMode::Offset(offset),
        0b001 => AddrMode::PostIndex(offset),
        0b011 => AddrMode::PreIndex(offset),
        _ => return None,
    };

    let elem_size = 1usize << scale;
    let is_write = !is_load;

    if is_simd {
        Some(DecodedInsn::SimdPair { is_write, rt, rt2, rn, elem_size, addr })
    } else {
        Some(DecodedInsn::GprPair {
            is_write,
            rt,
            rt2,
            rn,
            elem_size,
            sign_extend,
            addr,
        })
    }
}

// ---------------------------------------------------------------------------
// Register File Abstraction & Instruction Emulator
// ---------------------------------------------------------------------------

/// Abstract vCPU register access used by [`emulate_isv0`].
pub trait VcpuRegAccess {
    /// Read GPR `X0..=X30`; `reg == 31` returns `0` (`XZR`).
    fn read_gpr(&self, reg: u8) -> Result<u64, HvError>;
    /// Write GPR `X0..=X30`; `reg == 31` is discarded (`XZR`).
    fn write_gpr(&mut self, reg: u8, val: u64) -> Result<(), HvError>;
    /// Read base register `X0..=X30` or active `SP` when `rn == 31`.
    fn read_base(&self, rn: u8) -> Result<u64, HvError>;
    /// Write base register `X0..=X30` or active `SP` when `rn == 31`.
    fn write_base(&mut self, rn: u8, val: u64) -> Result<(), HvError>;
    /// Read 128-bit SIMD/FP register `Q0..=Q31`.
    fn read_simd(&self, reg: u8) -> Result<[u8; 16], HvError>;
    /// Write 128-bit SIMD/FP register `Q0..=Q31` (upper unused bytes already zeroed by caller).
    fn write_simd(&mut self, reg: u8, val: [u8; 16]) -> Result<(), HvError>;
}

/// Fault context reported by HVF on an `ISV=0` Data Abort exit.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FaultContext {
    pub fault_va: u64,
    pub fault_ipa: u64,
    pub is_write: bool,
}

/// Outcome error when an `ISV=0` instruction cannot be safely emulated.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum EmulError {
    /// Opcode is not a recognized emulatable load/store or NOP.
    UnhandledInsn(u32),
    /// Computed access crossed a page boundary, targeted a different page than `fault_va`,
    /// or disagreed with the faulting read/write direction.
    FaultMismatch,
    /// Hypervisor register access failed.
    Hv(HvError),
}

impl From<HvError> for EmulError {
    fn from(err: HvError) -> Self {
        Self::Hv(err)
    }
}

/// Extend an index register `Rm` for register-offset addressing (DDI 0487 C6.2.131).
#[inline]
fn extend_reg(val: u64, option: u8, shift: u8) -> u64 {
    let extended = match option {
        0 => (val as u8) as u64,                // UXTB
        1 => (val as u16) as u64,               // UXTH
        2 => (val as u32) as u64,               // UXTW
        3 => val,                               // UXTX / LSL
        4 => ((val as i8) as i64) as u64,       // SXTB
        5 => ((val as i16) as i64) as u64,      // SXTH
        6 => ((val as i32) as i64) as u64,      // SXTW
        7 => val,                               // SXTX
        _ => val,
    };
    extended.wrapping_shl(u32::from(shift))
}

#[inline]
fn load_extend(raw: u64, size_bytes: usize, sign_extend: bool, width_32: bool) -> u64 {
    let bits = (size_bytes * 8) as u32;
    let masked = if bits == 64 { raw } else { raw & ((1u64 << bits) - 1) };
    let val = if sign_extend { sign_extend_bits(masked, bits) } else { masked };
    if width_32 { val & 0xFFFF_FFFF } else { val }
}

/// Compute `(access_va, writeback_base)` from base register value and addressing mode.
fn eval_addr(
    regs: &dyn VcpuRegAccess,
    rn: u8,
    addr: AddrMode,
) -> Result<(u64, Option<u64>), HvError> {
    let base = regs.read_base(rn)?;
    match addr {
        AddrMode::Offset(off) => Ok((base.wrapping_add_signed(off), None)),
        AddrMode::PreIndex(off) => {
            let eff = base.wrapping_add_signed(off);
            Ok((eff, Some(eff)))
        }
        AddrMode::PostIndex(off) => Ok((base, Some(base.wrapping_add_signed(off)))),
        AddrMode::RegOffset { rm, option, shift } => {
            let rm_val = regs.read_gpr(rm)?;
            let off = extend_reg(rm_val, option, shift);
            Ok((base.wrapping_add(off), None))
        }
    }
}

/// Enforce the single-page and faulting-direction invariant before touching MMIO:
/// - Access direction must match `fault.is_write`.
/// - `[va, va + total_size)` must lie completely inside the 4 KiB page of `fault.fault_va`.
///
/// Returns the corresponding guest physical address inside `fault.fault_ipa`'s 4 KiB page.
fn validate_and_map_access(
    va: u64,
    total_size: usize,
    is_write: bool,
    fault: FaultContext,
) -> Result<u64, EmulError> {
    if is_write != fault.is_write {
        return Err(EmulError::FaultMismatch);
    }
    let page = ARCH_MIN_PAGE_SIZE as u64;
    let page_mask = !(page - 1);
    let page_off = va & !page_mask;
    if (va & page_mask) != (fault.fault_va & page_mask) {
        return Err(EmulError::FaultMismatch);
    }
    let end_off = page_off.checked_add(total_size as u64).ok_or(EmulError::FaultMismatch)?;
    if end_off > page {
        return Err(EmulError::FaultMismatch);
    }
    Ok((fault.fault_ipa & page_mask) | page_off)
}

/// Read `len` bytes (`1, 2, 4, 8, 16, or 32`) from `mmio` in chunks of up to 8 bytes.
fn mmio_read_bytes(mmio: &MmioRouter, base_ipa: u64, buf: &mut [u8]) {
    let mut off = 0usize;
    while off < buf.len() {
        let rem = buf.len() - off;
        let chunk = if rem >= 8 { 8 } else if rem >= 4 { 4 } else if rem >= 2 { 2 } else { 1 };
        let val = mmio.read(base_ipa + off as u64, chunk).unwrap_or(0);
        let bytes = val.to_le_bytes();
        buf[off..off + chunk].copy_from_slice(&bytes[..chunk]);
        off += chunk;
    }
}

/// Write `buf` bytes (`1, 2, 4, 8, 16, or 32`) to `mmio` in chunks of up to 8 bytes.
fn mmio_write_bytes(mmio: &MmioRouter, base_ipa: u64, buf: &[u8]) {
    let mut off = 0usize;
    while off < buf.len() {
        let rem = buf.len() - off;
        let chunk = if rem >= 8 { 8 } else if rem >= 4 { 4 } else if rem >= 2 { 2 } else { 1 };
        let mut bytes = [0u8; 8];
        bytes[..chunk].copy_from_slice(&buf[off..off + chunk]);
        let val = u64::from_le_bytes(bytes);
        let _ = mmio.write(base_ipa + off as u64, chunk, val);
        off += chunk;
    }
}

/// Decode and emulate one faulting `ISV=0` AArch64 instruction against `regs` and `mmio`.
///
/// Caller advances `PC` by 4 when this returns `Ok(())`, and injects a Data Abort into EL1
/// when this returns `Err(_)`.
pub fn emulate_isv0(
    insn: u32,
    fault: FaultContext,
    regs: &mut dyn VcpuRegAccess,
    mmio: &MmioRouter,
) -> Result<(), EmulError> {
    let decoded = decode_insn(insn).ok_or(EmulError::UnhandledInsn(insn))?;

    match decoded {
        DecodedInsn::Nop => Ok(()),
        DecodedInsn::GprSingle { is_write, rt, rn, size, sign_extend, width_32, addr } => {
            let (va, wb) = eval_addr(regs, rn, addr)?;
            let ipa = validate_and_map_access(va, size, is_write, fault)?;

            if is_write {
                let val = regs.read_gpr(rt)?;
                let _ = mmio.write(ipa, size, val);
            } else {
                let raw = mmio.read(ipa, size).unwrap_or(0);
                let val = load_extend(raw, size, sign_extend, width_32);
                regs.write_gpr(rt, val)?;
            }

            if let Some(new_base) = wb {
                regs.write_base(rn, new_base)?;
            }
            Ok(())
        }
        DecodedInsn::SimdSingle { is_write, rt, rn, size, addr } => {
            let (va, wb) = eval_addr(regs, rn, addr)?;
            let ipa = validate_and_map_access(va, size, is_write, fault)?;

            if is_write {
                let q = regs.read_simd(rt)?;
                mmio_write_bytes(mmio, ipa, &q[..size]);
            } else {
                let mut q = [0u8; 16];
                mmio_read_bytes(mmio, ipa, &mut q[..size]);
                regs.write_simd(rt, q)?;
            }

            if let Some(new_base) = wb {
                regs.write_base(rn, new_base)?;
            }
            Ok(())
        }
        DecodedInsn::GprPair { is_write, rt, rt2, rn, elem_size, sign_extend, addr } => {
            let (va, wb) = eval_addr(regs, rn, addr)?;
            let total = elem_size * 2;
            let ipa = validate_and_map_access(va, total, is_write, fault)?;

            if is_write {
                let v1 = regs.read_gpr(rt)?;
                let v2 = regs.read_gpr(rt2)?;
                let _ = mmio.write(ipa, elem_size, v1);
                let _ = mmio.write(ipa + elem_size as u64, elem_size, v2);
            } else {
                let r1 = mmio.read(ipa, elem_size).unwrap_or(0);
                let r2 = mmio.read(ipa + elem_size as u64, elem_size).unwrap_or(0);
                let width_32 = elem_size == 4 && !sign_extend;
                let v1 = load_extend(r1, elem_size, sign_extend, width_32);
                let v2 = load_extend(r2, elem_size, sign_extend, width_32);
                regs.write_gpr(rt, v1)?;
                regs.write_gpr(rt2, v2)?;
            }

            if let Some(new_base) = wb {
                regs.write_base(rn, new_base)?;
            }
            Ok(())
        }
        DecodedInsn::SimdPair { is_write, rt, rt2, rn, elem_size, addr } => {
            let (va, wb) = eval_addr(regs, rn, addr)?;
            let total = elem_size * 2;
            let ipa = validate_and_map_access(va, total, is_write, fault)?;

            if is_write {
                let q1 = regs.read_simd(rt)?;
                let q2 = regs.read_simd(rt2)?;
                mmio_write_bytes(mmio, ipa, &q1[..elem_size]);
                mmio_write_bytes(mmio, ipa + elem_size as u64, &q2[..elem_size]);
            } else {
                let mut q1 = [0u8; 16];
                let mut q2 = [0u8; 16];
                mmio_read_bytes(mmio, ipa, &mut q1[..elem_size]);
                mmio_read_bytes(mmio, ipa + elem_size as u64, &mut q2[..elem_size]);
                regs.write_simd(rt, q1)?;
                regs.write_simd(rt2, q2)?;
            }

            if let Some(new_base) = wb {
                regs.write_base(rn, new_base)?;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::traits::MmioDevice;

    #[derive(Default)]
    struct FakeRegs {
        x: [u64; 31],
        sp: u64,
        q: [[u8; 16]; 32],
    }

    impl VcpuRegAccess for FakeRegs {
        fn read_gpr(&self, reg: u8) -> Result<u64, HvError> {
            if reg == 31 { Ok(0) } else { Ok(self.x[reg as usize]) }
        }
        fn write_gpr(&mut self, reg: u8, val: u64) -> Result<(), HvError> {
            if reg < 31 {
                self.x[reg as usize] = val;
            }
            Ok(())
        }
        fn read_base(&self, rn: u8) -> Result<u64, HvError> {
            if rn == 31 { Ok(self.sp) } else { Ok(self.x[rn as usize]) }
        }
        fn write_base(&mut self, rn: u8, val: u64) -> Result<(), HvError> {
            if rn == 31 {
                self.sp = val;
            } else {
                self.x[rn as usize] = val;
            }
            Ok(())
        }
        fn read_simd(&self, reg: u8) -> Result<[u8; 16], HvError> {
            Ok(self.q[reg as usize])
        }
        fn write_simd(&mut self, reg: u8, val: [u8; 16]) -> Result<(), HvError> {
            self.q[reg as usize] = val;
            Ok(())
        }
    }

    struct ScratchMmio {
        mem: Mutex<Vec<u8>>,
    }

    impl ScratchMmio {
        fn new(size: usize) -> Arc<Self> {
            Arc::new(Self { mem: Mutex::new(vec![0u8; size]) })
        }
    }

    impl MmioDevice for ScratchMmio {
        fn read(&self, offset: u64, size: usize) -> u64 {
            let mem = self.mem.lock().unwrap();
            let off = offset as usize;
            let mut b = [0u8; 8];
            b[..size].copy_from_slice(&mem[off..off + size]);
            u64::from_le_bytes(b)
        }
        fn write(&self, offset: u64, size: usize, value: u64) {
            let mut mem = self.mem.lock().unwrap();
            let off = offset as usize;
            let b = value.to_le_bytes();
            mem[off..off + size].copy_from_slice(&b[..size]);
        }
        fn name(&self) -> &'static str {
            "scratch"
        }
    }

    fn make_router(base: u64, dev: Arc<ScratchMmio>) -> MmioRouter {
        let mut b = MmioRouter::builder();
        b.register(base, 0x2000, dev);
        b.build().unwrap()
    }

    const fn enc_uimm(size: u32, v: u32, opc: u32, imm12: u32, rn: u32, rt: u32) -> u32 {
        (size << 30) | (0b111 << 27) | (v << 26) | (0b01 << 24) | (opc << 22) | (imm12 << 10) | (rn << 5) | rt
    }

    const fn enc_imm9(size: u32, v: u32, opc: u32, imm9: i32, idx: u32, rn: u32, rt: u32) -> u32 {
        let imm = (imm9 as u32) & 0x1ff;
        (size << 30) | (0b111 << 27) | (v << 26) | (opc << 22) | (imm << 12) | (idx << 10) | (rn << 5) | rt
    }

    #[allow(clippy::too_many_arguments)]
    const fn enc_reg_off(
        size: u32,
        v: u32,
        opc: u32,
        rm: u32,
        opt: u32,
        s: u32,
        rn: u32,
        rt: u32,
    ) -> u32 {
        (size << 30)
            | (0b111 << 27)
            | (v << 26)
            | (opc << 22)
            | (1 << 21)
            | (rm << 16)
            | (opt << 13)
            | (s << 12)
            | (0b10 << 10)
            | (rn << 5)
            | rt
    }

    #[allow(clippy::too_many_arguments)]
    const fn enc_pair(
        opc: u32,
        v: u32,
        mode: u32,
        is_load: u32,
        imm7: i32,
        rt2: u32,
        rn: u32,
        rt: u32,
    ) -> u32 {
        let imm = (imm7 as u32) & 0x7f;
        (opc << 30)
            | (0b101 << 27)
            | (v << 26)
            | (mode << 23)
            | (is_load << 22)
            | (imm << 15)
            | (rt2 << 10)
            | (rn << 5)
            | rt
    }

    #[test]
    fn decode_and_emulate_single_widths_and_sign_extensions() {
        let base_ipa = 0x1000_0000u64;
        let base_va = 0xffff_0000_1000_0000u64;
        let dev = ScratchMmio::new(0x2000);
        let router = make_router(base_ipa, dev.clone());
        let mut regs = FakeRegs::default();
        regs.x[1] = base_va;

        // STR X0, [X1, #0x10] (64-bit unsigned offset: imm12=2 -> 2*8=0x10)
        regs.x[0] = 0x1122_3344_8090_a0f0;
        let str_x0 = enc_uimm(0b11, 0, 0b00, 2, 1, 0);
        emulate_isv0(
            str_x0,
            FaultContext { fault_va: base_va + 0x10, fault_ipa: base_ipa + 0x10, is_write: true },
            &mut regs,
            &router,
        )
        .unwrap();
        assert_eq!(dev.read(0x10, 8), 0x1122_3344_8090_a0f0);

        // LDRB W2, [X1, #0x10] -> 0xf0
        let ldrb_w2 = enc_uimm(0b00, 0, 0b01, 0x10, 1, 2);
        emulate_isv0(
            ldrb_w2,
            FaultContext { fault_va: base_va + 0x10, fault_ipa: base_ipa + 0x10, is_write: false },
            &mut regs,
            &router,
        )
        .unwrap();
        assert_eq!(regs.x[2], 0xf0);

        // LDRSB X3, [X1, #0x10] -> sign-extended 64-bit -16
        let ldrsb_x3 = enc_uimm(0b00, 0, 0b10, 0x10, 1, 3);
        emulate_isv0(
            ldrsb_x3,
            FaultContext { fault_va: base_va + 0x10, fault_ipa: base_ipa + 0x10, is_write: false },
            &mut regs,
            &router,
        )
        .unwrap();
        assert_eq!(regs.x[3], (-16i64) as u64);

        // LDRSB W4, [X1, #0x10] -> sign-extended 32-bit 0xffff_fff0
        let ldrsb_w4 = enc_uimm(0b00, 0, 0b11, 0x10, 1, 4);
        emulate_isv0(
            ldrsb_w4,
            FaultContext { fault_va: base_va + 0x10, fault_ipa: base_ipa + 0x10, is_write: false },
            &mut regs,
            &router,
        )
        .unwrap();
        assert_eq!(regs.x[4], 0xffff_fff0);

        // LDRSH X5, [X1, #0x10] -> low 16 bits 0xa0f0 -> sign-extended 64-bit
        let ldrsh_x5 = enc_uimm(0b01, 0, 0b10, 0x08, 1, 5);
        emulate_isv0(
            ldrsh_x5,
            FaultContext { fault_va: base_va + 0x10, fault_ipa: base_ipa + 0x10, is_write: false },
            &mut regs,
            &router,
        )
        .unwrap();
        assert_eq!(regs.x[5], 0xffff_ffff_ffff_a0f0);

        // LDRSW X6, [X1, #0x10] -> low 32 bits 0x8090_a0f0 -> sign-extended 64-bit
        let ldrsw_x6 = enc_uimm(0b10, 0, 0b10, 0x04, 1, 6);
        emulate_isv0(
            ldrsw_x6,
            FaultContext { fault_va: base_va + 0x10, fault_ipa: base_ipa + 0x10, is_write: false },
            &mut regs,
            &router,
        )
        .unwrap();
        assert_eq!(regs.x[6], 0xffff_ffff_8090_a0f0);
    }

    #[test]
    fn decode_and_emulate_pre_post_writeback_reg_offset_and_pair() {
        let base_ipa = 0x2000_0000u64;
        let base_va = 0xffff_8000_2000_0000u64;
        let dev = ScratchMmio::new(0x2000);
        let router = make_router(base_ipa, dev.clone());
        let mut regs = FakeRegs::default();
        regs.x[1] = base_va + 0x20;
        regs.x[0] = 0xaaaa_bbbb_cccc_dddd;

        // STR X0, [X1, #8]! (pre-indexed)
        let str_pre = enc_imm9(0b11, 0, 0b00, 8, 0b11, 1, 0);
        emulate_isv0(
            str_pre,
            FaultContext { fault_va: base_va + 0x28, fault_ipa: base_ipa + 0x28, is_write: true },
            &mut regs,
            &router,
        )
        .unwrap();
        assert_eq!(dev.read(0x28, 8), 0xaaaa_bbbb_cccc_dddd);
        assert_eq!(regs.x[1], base_va + 0x28);

        // LDR X2, [X1], #-8 (post-indexed)
        let ldr_post = enc_imm9(0b11, 0, 0b01, -8, 0b01, 1, 2);
        emulate_isv0(
            ldr_post,
            FaultContext { fault_va: base_va + 0x28, fault_ipa: base_ipa + 0x28, is_write: false },
            &mut regs,
            &router,
        )
        .unwrap();
        assert_eq!(regs.x[2], 0xaaaa_bbbb_cccc_dddd);
        assert_eq!(regs.x[1], base_va + 0x20);

        // STUR / LDUR (unscaled negative offset) with SP (rn = 31)
        regs.sp = base_va + 0x40;
        regs.x[9] = 0x5566_7788;
        let stur_w9 = enc_imm9(0b10, 0, 0b00, -4, 0b00, 31, 9);
        emulate_isv0(
            stur_w9,
            FaultContext { fault_va: base_va + 0x3c, fault_ipa: base_ipa + 0x3c, is_write: true },
            &mut regs,
            &router,
        )
        .unwrap();
        assert_eq!(dev.read(0x3c, 4), 0x5566_7788);

        // STR W3, [X1, W4, UXTW #2] (register offset)
        regs.x[3] = 0x1234_5678;
        regs.x[4] = 0xffff_ffff_0000_0003; // UXTW masks upper 32 bits -> 3 << 2 = 12 -> 0x2c
        let str_reg = enc_reg_off(0b10, 0, 0b00, 4, 0b010, 1, 1, 3);
        emulate_isv0(
            str_reg,
            FaultContext { fault_va: base_va + 0x2c, fault_ipa: base_ipa + 0x2c, is_write: true },
            &mut regs,
            &router,
        )
        .unwrap();
        assert_eq!(dev.read(0x2c, 4), 0x1234_5678);

        // STP X5, X6, [X1, #0x40]! (64-bit pair pre-index: imm7=8 -> 8*8=0x40)
        regs.x[5] = 0x0102_0304_0506_0708;
        regs.x[6] = 0x090a_0b0c_0d0e_0f10;
        let stp_pre = enc_pair(0b10, 0, 0b011, 0, 8, 6, 1, 5);
        emulate_isv0(
            stp_pre,
            FaultContext { fault_va: base_va + 0x60, fault_ipa: base_ipa + 0x60, is_write: true },
            &mut regs,
            &router,
        )
        .unwrap();
        assert_eq!(dev.read(0x60, 8), 0x0102_0304_0506_0708);
        assert_eq!(dev.read(0x68, 8), 0x090a_0b0c_0d0e_0f10);
        assert_eq!(regs.x[1], base_va + 0x60);

        // LDP X7, X8, [X1] (64-bit pair signed offset 0)
        let ldp_off = enc_pair(0b10, 0, 0b010, 1, 0, 8, 1, 7);
        emulate_isv0(
            ldp_off,
            FaultContext { fault_va: base_va + 0x60, fault_ipa: base_ipa + 0x60, is_write: false },
            &mut regs,
            &router,
        )
        .unwrap();
        assert_eq!(regs.x[7], 0x0102_0304_0506_0708);
        assert_eq!(regs.x[8], 0x090a_0b0c_0d0e_0f10);

        // LDPSW X10, X11, [X1] (sign-extending 32-bit pair load)
        dev.write(0x80, 4, 0x8000_0001);
        dev.write(0x84, 4, 0x7fff_ffff);
        regs.x[1] = base_va + 0x80;
        let ldpsw = enc_pair(0b01, 0, 0b010, 1, 0, 11, 1, 10);
        emulate_isv0(
            ldpsw,
            FaultContext { fault_va: base_va + 0x80, fault_ipa: base_ipa + 0x80, is_write: false },
            &mut regs,
            &router,
        )
        .unwrap();
        assert_eq!(regs.x[10], 0xffff_ffff_8000_0001);
        assert_eq!(regs.x[11], 0x0000_0000_7fff_ffff);

        // SIMD 128-bit STR Q2, [X1, #0x10] & LDR Q3, [X1, #0x10]
        regs.q[2] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let str_q2 = enc_uimm(0b00, 1, 0b10, 1, 1, 2); // imm12=1 << 4 = 0x10
        emulate_isv0(
            str_q2,
            FaultContext { fault_va: base_va + 0x90, fault_ipa: base_ipa + 0x90, is_write: true },
            &mut regs,
            &router,
        )
        .unwrap();
        let ldr_q3 = enc_uimm(0b00, 1, 0b11, 1, 1, 3);
        emulate_isv0(
            ldr_q3,
            FaultContext { fault_va: base_va + 0x90, fault_ipa: base_ipa + 0x90, is_write: false },
            &mut regs,
            &router,
        )
        .unwrap();
        assert_eq!(regs.q[3], regs.q[2]);

        // PRFM and DC CIVAC are harmless NOPs on MMIO.
        let prfm = enc_uimm(0b11, 0, 0b10, 0, 1, 0);
        let dc_civac = 0xd50b_7e20u32;
        assert_eq!(decode_insn(prfm), Some(DecodedInsn::Nop));
        assert_eq!(decode_insn(dc_civac), Some(DecodedInsn::Nop));
        emulate_isv0(
            dc_civac,
            FaultContext { fault_va: base_va + 0x90, fault_ipa: base_ipa + 0x90, is_write: true },
            &mut regs,
            &router,
        )
        .unwrap();
    }

    #[test]
    fn rejects_cross_page_and_direction_mismatch_without_side_effects() {
        let base_ipa = 0x3000_0000u64;
        let base_va = 0xffff_8000_3000_0000u64;
        let dev = ScratchMmio::new(0x2000);
        let router = make_router(base_ipa, dev.clone());
        let mut regs = FakeRegs::default();
        regs.x[0] = 0xdead_beef_cafe_babe;
        // 4 bytes from 4 KiB page boundary: an 8-byte store crosses the page!
        regs.x[1] = base_va + 0x0ffc;

        let str_pre = enc_imm9(0b11, 0, 0b00, 0, 0b11, 1, 0);
        let err = emulate_isv0(
            str_pre,
            FaultContext { fault_va: base_va + 0x0ffc, fault_ipa: base_ipa + 0x0ffc, is_write: true },
            &mut regs,
            &router,
        )
        .unwrap_err();
        assert_eq!(err, EmulError::FaultMismatch);
        assert_eq!(dev.read(0x0ffc, 8), 0);

        // Direction mismatch: store instruction on a read fault must be rejected.
        regs.x[1] = base_va + 0x10;
        let err = emulate_isv0(
            str_pre,
            FaultContext { fault_va: base_va + 0x10, fault_ipa: base_ipa + 0x10, is_write: false },
            &mut regs,
            &router,
        )
        .unwrap_err();
        assert_eq!(err, EmulError::FaultMismatch);
        assert_eq!(dev.read(0x10, 8), 0);
    }

    #[test]
    fn stage1_page_table_walker_translates_4k_and_16k_tables() {
        struct FlatPhys {
            base: u64,
            data: Vec<u8>,
        }
        impl FlatPhys {
            fn write_u64(&mut self, ipa: u64, val: u64) {
                let off = (ipa - self.base) as usize;
                self.data[off..off + 8].copy_from_slice(&val.to_le_bytes());
            }
        }
        impl GuestPhysReader for FlatPhys {
            fn read_phys(&self, ipa: u64, buf: &mut [u8]) -> bool {
                let Some(off) = ipa.checked_sub(self.base).map(|v| v as usize) else {
                    return false;
                };
                if off + buf.len() > self.data.len() {
                    return false;
                }
                buf.copy_from_slice(&self.data[off..off + buf.len()]);
                true
            }
        }

        let base = 0x4000_0000u64;
        let mut phys = FlatPhys { base, data: vec![0u8; 256 * 1024] };

        // 1. MMU disabled -> identity translation.
        let mmu_off = Stage1MmuState { sctlr_el1: 0, tcr_el1: 0, ttbr0_el1: 0, ttbr1_el1: 0 };
        assert_eq!(translate_va_to_ipa(&mmu_off, 0x0000_1234, &phys), Some(0x0000_1234));

        // 2. 4 KiB granule, 48-bit VA (T1SZ=16, TG1=0b10), 4-level walk in TTBR1.
        let l0 = base;
        let l1 = base + 0x1000;
        let l2 = base + 0x2000;
        let l3 = base + 0x3000;
        let target_page = 0x4001_0000u64;
        let va = 0xffff_8000_0020_1abc_u64;
        // Extract indices for 48-bit 4 KiB VA:
        let i0 = (va >> 39) & 0x1ff;
        let i1 = (va >> 30) & 0x1ff;
        let i2 = (va >> 21) & 0x1ff;
        let i3 = (va >> 12) & 0x1ff;
        phys.write_u64(l0 + i0 * 8, l1 | 0b11);
        phys.write_u64(l1 + i1 * 8, l2 | 0b11);
        phys.write_u64(l2 + i2 * 8, l3 | 0b11);
        phys.write_u64(l3 + i3 * 8, target_page | 0b11);

        let mmu_4k = Stage1MmuState {
            sctlr_el1: 1,
            tcr_el1: (16 << 16) | (0b10 << 30), // T1SZ=16, TG1=4KiB
            ttbr0_el1: 0,
            ttbr1_el1: l0 | (0x42u64 << 48), // non-zero ASID must be ignored
        };
        assert_eq!(translate_va_to_ipa(&mmu_4k, va, &phys), Some(target_page | 0xabc));
        assert_eq!(translate_va_to_ipa(&mmu_4k, va + 0x1000, &phys), None);

        // 3. 16 KiB granule, 47-bit VA (T0SZ=17, TG0=0b10), 3-level walk in TTBR0 (levels 1,2,3).
        let t1 = base + 0x10000;
        let t2 = base + 0x14000;
        let t3 = base + 0x18000;
        let va16 = 0x0000_0000_0400_5678_u64;
        let j1 = (va16 >> 36) & 0x7ff;
        let j2 = (va16 >> 25) & 0x7ff;
        let j3 = (va16 >> 14) & 0x7ff;
        let target16 = 0x4002_0000u64;
        phys.write_u64(t1 + j1 * 8, t2 | 0b11);
        phys.write_u64(t2 + j2 * 8, t3 | 0b11);
        phys.write_u64(t3 + j3 * 8, target16 | 0b11);

        let mmu_16k = Stage1MmuState {
            sctlr_el1: 1,
            tcr_el1: 17 | (0b10 << 14), // T0SZ=17, TG0=16KiB
            ttbr0_el1: t1,
            ttbr1_el1: 0,
        };
        assert_eq!(
            translate_va_to_ipa(&mmu_16k, va16, &phys),
            Some(target16 | (va16 & 0x3fff))
        );

        // 4. 4 KiB granule 2 MiB block descriptor at level 2 (bits [1:0] == 0b01).
        let block_va = 0xffff_8000_0040_1234_u64;
        let bi2 = (block_va >> 21) & 0x1ff;
        let block_oa = 0x4020_0000u64; // 2 MiB aligned
        phys.write_u64(l2 + bi2 * 8, block_oa | 0b01);
        assert_eq!(
            translate_va_to_ipa(&mmu_4k, block_va, &phys),
            Some(block_oa | (block_va & 0x1f_ffff))
        );
    }
}
