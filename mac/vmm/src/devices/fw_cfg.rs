// SPDX-License-Identifier: GPL-2.0-or-later
//! QEMU-compatible `fw_cfg` MMIO + DMA device (`0x0902_0000`, `qemu,fw-cfg-mmio`)
//! required by EDK2 `ArmVirtQemu` and Linux `qemu_fw_cfg`.
//!
//! Wire semantics match QEMU `hw/nvram/fw_cfg.c` (`DEVICE_BIG_ENDIAN` on ARM64 LE guests):
//! - `+0x00` Data register (1/2/4/8 B reads returning stream bytes in host-memory order).
//! - `+0x08` Selector register (16-bit big-endian write selecting key and resetting cursor).
//! - `+0x10` DMA register (64-bit big-endian read returns `"QEMU CFG"`, 64-bit BE write or
//!   split 32-bit BE writes to `+0x10` high then `+0x14` low trigger DMA).

use std::collections::BTreeMap;
use std::sync::atomic::{Ordering, fence};
use std::sync::{Arc, Mutex};

use crate::mem::GuestMemory;
use crate::traits::MmioDevice;

// Standard QEMU fw_cfg selectors.
pub const FW_CFG_SIGNATURE: u16 = 0x0000;
pub const FW_CFG_ID: u16 = 0x0001;
pub const FW_CFG_NOGRAPHIC: u16 = 0x0004;
pub const FW_CFG_NB_CPUS: u16 = 0x0005;
pub const FW_CFG_BOOT_MENU: u16 = 0x000e;
pub const FW_CFG_MAX_CPUS: u16 = 0x000f;
pub const FW_CFG_FILE_DIR: u16 = 0x0019;
pub const FW_CFG_FILE_FIRST: u16 = 0x0020;

// Feature flags in FW_CFG_ID.
const FW_CFG_VERSION: u32 = 0x01;
const FW_CFG_VERSION_DMA: u32 = 0x02;

// DMA control bits (big-endian u32 in FWCfgDmaAccess).
const FW_CFG_DMA_CTL_ERROR: u32 = 0x01;
const FW_CFG_DMA_CTL_READ: u32 = 0x02;
const FW_CFG_DMA_CTL_SKIP: u32 = 0x04;
const FW_CFG_DMA_CTL_SELECT: u32 = 0x08;
const FW_CFG_DMA_CTL_WRITE: u32 = 0x10;

// Register offsets inside the 24-byte MMIO window.
const REG_DATA: u64 = 0x00;
const REG_SELECTOR: u64 = 0x08;
const REG_DMA_HI: u64 = 0x10;
const REG_DMA_LO: u64 = 0x14;

/// Maximum filename length in a 64-byte `FWCfgFile` directory entry (including trailing NUL).
const FW_CFG_MAX_FILE_PATH: usize = 56;
/// Bounded chunk size for streaming DMA reads without whole-transfer host allocations.
const FW_CFG_DMA_CHUNK_SIZE: usize = 64 * 1024;
static FW_CFG_ZERO_CHUNK: [u8; FW_CFG_DMA_CHUNK_SIZE] = [0u8; FW_CFG_DMA_CHUNK_SIZE];

struct FwCfgInner {
    entries: BTreeMap<u16, Vec<u8>>,
    files: BTreeMap<String, Vec<u8>>,
    cur_selector: u16,
    cur_offset: usize,
    dma_addr_hi: u64,
}

impl FwCfgInner {
    fn new(num_cpus: u32) -> Self {
        let mut inner = Self {
            entries: BTreeMap::new(),
            files: BTreeMap::new(),
            cur_selector: 0,
            cur_offset: 0,
            dma_addr_hi: 0,
        };
        inner.entries.insert(FW_CFG_SIGNATURE, b"QEMU".to_vec());
        inner.entries.insert(FW_CFG_ID, (FW_CFG_VERSION | FW_CFG_VERSION_DMA).to_le_bytes().to_vec());
        inner.entries.insert(FW_CFG_NOGRAPHIC, 1u16.to_le_bytes().to_vec());
        let cpus = (num_cpus.min(u32::from(u16::MAX)) as u16).to_le_bytes().to_vec();
        inner.entries.insert(FW_CFG_NB_CPUS, cpus.clone());
        inner.entries.insert(FW_CFG_BOOT_MENU, 1u16.to_le_bytes().to_vec());
        inner.entries.insert(FW_CFG_MAX_CPUS, cpus);
        // Default EDK2 boot timeouts (0 seconds; skips 5 s FrontPage countdown).
        inner.add_file("etc/boot-fail-wait", 0u32.to_le_bytes().to_vec());
        inner.add_file("etc/boot-menu-wait", 0u16.to_le_bytes().to_vec());
        inner
    }

    fn add_file(&mut self, name: &str, data: Vec<u8>) {
        self.files.insert(name.to_owned(), data);
        self.rebuild_file_dir();
    }

    fn rebuild_file_dir(&mut self) {
        // Remove previous dynamic file selectors (>= FW_CFG_FILE_FIRST).
        self.entries.retain(|&k, _| k < FW_CFG_FILE_FIRST);

        let count = self.files.len() as u32;
        let mut dir = Vec::with_capacity(4 + self.files.len() * 64);
        dir.extend_from_slice(&count.to_be_bytes());

        // BTreeMap iterates in sorted lexicographic order, matching QEMU.
        let mut next_sel = FW_CFG_FILE_FIRST;
        let files_snapshot: Vec<(String, Vec<u8>)> =
            self.files.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        for (name, data) in files_snapshot {
            let sel = next_sel;
            next_sel = next_sel.wrapping_add(1);
            let size_be = (data.len() as u32).to_be_bytes();
            let sel_be = sel.to_be_bytes();
            let mut name_buf = [0u8; FW_CFG_MAX_FILE_PATH];
            let copy_len = name.len().min(FW_CFG_MAX_FILE_PATH - 1);
            name_buf[..copy_len].copy_from_slice(&name.as_bytes()[..copy_len]);

            dir.extend_from_slice(&size_be);
            dir.extend_from_slice(&sel_be);
            dir.extend_from_slice(&0u16.to_be_bytes());
            dir.extend_from_slice(&name_buf);

            self.entries.insert(sel, data);
        }

        self.entries.insert(FW_CFG_FILE_DIR, dir);
    }

    fn select(&mut self, key: u16) {
        self.cur_selector = key;
        self.cur_offset = 0;
    }

    fn read_byte(&mut self) -> u8 {
        let Some(entry) = self.entries.get(&self.cur_selector) else {
            return 0;
        };
        if self.cur_offset < entry.len() {
            let b = entry[self.cur_offset];
            self.cur_offset += 1;
            b
        } else {
            0
        }
    }

    fn execute_dma(&mut self, mem: &GuestMemory, dma_gpa: u64) {
        fence(Ordering::Acquire);
        let mut req = [0u8; 16];
        if mem.read_bytes(dma_gpa, &mut req).is_none() {
            return;
        }
        let control = u32::from_be_bytes([req[0], req[1], req[2], req[3]]);
        let length = u32::from_be_bytes([req[4], req[5], req[6], req[7]]) as usize;
        let address =
            u64::from_be_bytes([req[8], req[9], req[10], req[11], req[12], req[13], req[14], req[15]]);

        if (control & FW_CFG_DMA_CTL_SELECT) != 0 {
            self.select((control >> 16) as u16);
        }

        let is_read = (control & FW_CFG_DMA_CTL_READ) != 0;
        let is_skip = (control & FW_CFG_DMA_CTL_SKIP) != 0;
        let is_write = (control & FW_CFG_DMA_CTL_WRITE) != 0;

        let mut error = false;
        if is_write {
            // Guest DMA writes are not supported for read-only firmware config items.
            error = true;
        } else if is_read {
            if length > 0 {
                // Validate full `[address, address + length)` bounds before writing any bytes,
                // then stream entry bytes and trailing zeros in bounded <= 64 KiB chunks so
                // large `-kernel`/`-initrd` transfers succeed with O(64 KiB) host memory.
                if mem.checked_offset(address, length).is_none() {
                    error = true;
                } else {
                    let mut written = 0usize;
                    if let Some(entry) = self.entries.get(&self.cur_selector) {
                        let avail = entry.len().saturating_sub(self.cur_offset).min(length);
                        while written < avail {
                            let n = (avail - written).min(FW_CFG_DMA_CHUNK_SIZE);
                            let Some(dst_gpa) = address.checked_add(written as u64) else {
                                error = true;
                                break;
                            };
                            let src = &entry[self.cur_offset + written..self.cur_offset + written + n];
                            if mem.write_bytes(dst_gpa, src).is_none() {
                                error = true;
                                break;
                            }
                            written += n;
                        }
                        if !error {
                            self.cur_offset = self.cur_offset.saturating_add(length);
                        }
                    }
                    while !error && written < length {
                        let n = (length - written).min(FW_CFG_DMA_CHUNK_SIZE);
                        let Some(dst_gpa) = address.checked_add(written as u64) else {
                            error = true;
                            break;
                        };
                        if mem.write_bytes(dst_gpa, &FW_CFG_ZERO_CHUNK[..n]).is_none() {
                            error = true;
                            break;
                        }
                        written += n;
                    }
                }
            }
        } else if is_skip {
            self.cur_offset = self.cur_offset.saturating_add(length);
        }

        let status = if error { FW_CFG_DMA_CTL_ERROR } else { 0 };
        fence(Ordering::Release);
        let _ = mem.write_bytes(dma_gpa, &status.to_be_bytes());
    }
}

/// QEMU-compatible `fw_cfg` MMIO+DMA peripheral.
pub struct FwCfg {
    mem: Arc<GuestMemory>,
    inner: Mutex<FwCfgInner>,
}

impl FwCfg {
    /// Create a new `fw_cfg` instance configured for `num_cpus` and backed by `mem` for DMA.
    pub fn new(num_cpus: u32, mem: Arc<GuestMemory>) -> Self {
        Self { mem, inner: Mutex::new(FwCfgInner::new(num_cpus)) }
    }

    /// Register or replace a named firmware configuration file (e.g. `"opt/com.ruxn.guesthouse/tso"`).
    pub fn add_file(&self, name: &str, data: Vec<u8>) {
        self.inner.lock().unwrap().add_file(name, data);
    }

    /// Convenience helper registering a UTF-8 string file (without trailing NUL, matching QEMU `-fw_cfg string=`).
    pub fn add_string(&self, name: &str, value: &str) {
        self.add_file(name, value.as_bytes().to_vec());
    }
}

impl MmioDevice for FwCfg {
    fn read(&self, offset: u64, size: usize) -> u64 {
        let mut st = self.inner.lock().unwrap();
        match offset {
            REG_DATA => {
                // On ARM64 little-endian guests, QEMU's DEVICE_BIG_ENDIAN swaps the big-endian
                // shift-register output so the guest register holds stream bytes in little-endian
                // order (storing the register writes stream bytes [b0, b1, ...] in memory order).
                let n = size.min(8);
                let mut bytes = [0u8; 8];
                for slot in &mut bytes[..n] {
                    *slot = st.read_byte();
                }
                u64::from_le_bytes(bytes)
            }
            REG_DMA_HI => {
                // DMA signature "QEMU CFG" in big-endian register order (swapped for LE guest).
                match size {
                    8 => u64::from_le_bytes(*b"QEMU CFG"),
                    4 => u64::from(u32::from_le_bytes(*b"QEMU")),
                    _ => 0,
                }
            }
            REG_DMA_LO => match size {
                4 => u64::from(u32::from_le_bytes(*b" CFG")),
                _ => 0,
            },
            _ => 0,
        }
    }

    fn write(&self, offset: u64, size: usize, value: u64) {
        let mut st = self.inner.lock().unwrap();
        match offset {
            REG_SELECTOR => {
                // Guest writes big-endian 16-bit selector via SwapBytes16/cpu_to_be16.
                let key = match size {
                    2 => (value as u16).swap_bytes(),
                    4 => ((value & 0xffff) as u16).swap_bytes(),
                    1 => value as u16,
                    _ => (value as u16).swap_bytes(),
                };
                st.select(key);
            }
            REG_DMA_HI => {
                if size == 8 {
                    let dma_gpa = value.swap_bytes();
                    st.dma_addr_hi = 0;
                    st.execute_dma(&self.mem, dma_gpa);
                } else if size == 4 {
                    let hi = (value as u32).swap_bytes();
                    st.dma_addr_hi = u64::from(hi) << 32;
                }
            }
            REG_DMA_LO if size == 4 => {
                let lo = (value as u32).swap_bytes();
                let dma_gpa = st.dma_addr_hi | u64::from(lo);
                st.dma_addr_hi = 0;
                st.execute_dma(&self.mem, dma_gpa);
            }
            _ => {}
        }
    }

    fn name(&self) -> &'static str {
        "fw_cfg"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{HOST_PAGE_SIZE, RAM_BASE};

    #[test]
    fn fw_cfg_mmio_signature_id_file_dir_and_dma_64bit_and_split_32bit() {
        let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, 4 * HOST_PAGE_SIZE).unwrap());
        let fw = FwCfg::new(4, mem.clone());
        fw.add_string("opt/com.ruxn.guesthouse/tso", "1");
        fw.add_string("opt/com.ruxn.guesthouse/graphics", "kosm");

        // 1. Read FW_CFG_SIGNATURE ("QEMU") via 16-bit BE selector + 32-bit MMIO data read.
        fw.write(REG_SELECTOR, 2, u64::from(FW_CFG_SIGNATURE.swap_bytes()));
        let sig_word = fw.read(REG_DATA, 4) as u32;
        assert_eq!(&sig_word.to_le_bytes(), b"QEMU");

        // 2. Read FW_CFG_ID (VERSION | DMA = 3) via MMIO.
        fw.write(REG_SELECTOR, 2, u64::from(FW_CFG_ID.swap_bytes()));
        assert_eq!(fw.read(REG_DATA, 4) as u32, 3);

        // 3. Read DMA signature at +0x10 (64-bit and split 32-bit).
        assert_eq!(fw.read(REG_DMA_HI, 8).swap_bytes(), 0x5145_4d55_2043_4647);
        assert_eq!((fw.read(REG_DMA_HI, 4) as u32).swap_bytes(), 0x5145_4d55);
        assert_eq!((fw.read(REG_DMA_LO, 4) as u32).swap_bytes(), 0x2043_4647);

        // 4. DMA SELECT | READ of FW_CFG_FILE_DIR via single 64-bit write at +0x10.
        let desc_gpa = RAM_BASE + 0x100;
        let dir_gpa = RAM_BASE + 0x1000;
        let dir_len = 4 + 4 * 64; // etc/boot-fail-wait + etc/boot-menu-wait + graphics + tso
        let ctrl = (u32::from(FW_CFG_FILE_DIR) << 16) | FW_CFG_DMA_CTL_SELECT | FW_CFG_DMA_CTL_READ;
        let mut req = [0u8; 16];
        req[0..4].copy_from_slice(&ctrl.to_be_bytes());
        req[4..8].copy_from_slice(&(dir_len as u32).to_be_bytes());
        req[8..16].copy_from_slice(&dir_gpa.to_be_bytes());
        mem.write_bytes(desc_gpa, &req).unwrap();

        fw.write(REG_DMA_HI, 8, desc_gpa.swap_bytes());

        // Control word cleared to 0 on success.
        let mut ctrl_after = [0u8; 4];
        mem.read_bytes(desc_gpa, &mut ctrl_after).unwrap();
        assert_eq!(u32::from_be_bytes(ctrl_after), 0);

        let mut dir_bytes = vec![0u8; dir_len];
        mem.read_bytes(dir_gpa, &mut dir_bytes).unwrap();
        let count = u32::from_be_bytes(dir_bytes[0..4].try_into().unwrap());
        assert_eq!(count, 4);

        // Find "opt/com.ruxn.guesthouse/graphics" selector and size.
        let mut gfx_sel = None;
        let mut gfx_size = 0u32;
        for i in 0..count as usize {
            let entry = &dir_bytes[4 + i * 64..4 + (i + 1) * 64];
            let sz = u32::from_be_bytes(entry[0..4].try_into().unwrap());
            let sel = u16::from_be_bytes(entry[4..6].try_into().unwrap());
            let nul = entry[8..].iter().position(|&b| b == 0).unwrap();
            let name = std::str::from_utf8(&entry[8..8 + nul]).unwrap();
            if name == "opt/com.ruxn.guesthouse/graphics" {
                gfx_sel = Some(sel);
                gfx_size = sz;
            }
        }
        let gfx_sel = gfx_sel.expect("graphics entry present in FW_CFG_FILE_DIR");
        assert_eq!(gfx_size, 4);

        // 5. DMA SELECT | READ of "graphics" via SPLIT 32-bit hi (+0x10) then lo (+0x14) writes.
        let out_gpa = RAM_BASE + 0x2000;
        let ctrl2 = (u32::from(gfx_sel) << 16) | FW_CFG_DMA_CTL_SELECT | FW_CFG_DMA_CTL_READ;
        req[0..4].copy_from_slice(&ctrl2.to_be_bytes());
        req[4..8].copy_from_slice(&gfx_size.to_be_bytes());
        req[8..16].copy_from_slice(&out_gpa.to_be_bytes());
        mem.write_bytes(desc_gpa, &req).unwrap();

        let hi_be = ((desc_gpa >> 32) as u32).swap_bytes();
        let lo_be = (desc_gpa as u32).swap_bytes();
        fw.write(REG_DMA_HI, 4, u64::from(hi_be));
        // DMA must NOT execute before low 32 bits are written.
        mem.read_bytes(desc_gpa, &mut ctrl_after).unwrap();
        assert_eq!(u32::from_be_bytes(ctrl_after), ctrl2);

        fw.write(REG_DMA_LO, 4, u64::from(lo_be));
        mem.read_bytes(desc_gpa, &mut ctrl_after).unwrap();
        assert_eq!(u32::from_be_bytes(ctrl_after), 0);

        let mut gfx_val = [0u8; 4];
        mem.read_bytes(out_gpa, &mut gfx_val).unwrap();
        assert_eq!(&gfx_val, b"kosm");
    }

    #[test]
    fn t_fwcfg_1_streams_large_dma_in_bounded_chunks_and_rejects_invalid_gpa_before_copy() {
        // 24 MiB guest RAM so a 20 MiB DMA transfer exceeds the old 16 MiB cap proposal and
        // spans > 300 chunks of FW_CFG_DMA_CHUNK_SIZE (64 KiB) without a whole-transfer alloc.
        const { assert!(FW_CFG_DMA_CHUNK_SIZE <= 64 * 1024) };
        let ram_size = 24 * 1024 * 1024;
        let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, ram_size).unwrap());
        let fw = FwCfg::new(2, mem.clone());

        // Multi-chunk file (150 KiB = 2 full 64 KiB chunks + partial 3rd chunk).
        let file_len = 150 * 1024;
        let payload: Vec<u8> =
            (0..file_len).map(|i: usize| ((i.wrapping_mul(31) ^ 0x5a) & 0xff) as u8).collect();
        fw.add_file("opt/test/large", payload.clone());

        // Find selector for "opt/test/large" via FW_CFG_FILE_DIR.
        let desc_gpa = RAM_BASE + 0x100;
        let dir_gpa = RAM_BASE + 0x1000;
        let dir_len = 4 + 3 * 64;
        let write_dma_req = |ctrl: u32, len: u32, addr: u64| {
            let mut req = [0u8; 16];
            req[0..4].copy_from_slice(&ctrl.to_be_bytes());
            req[4..8].copy_from_slice(&len.to_be_bytes());
            req[8..16].copy_from_slice(&addr.to_be_bytes());
            mem.write_bytes(desc_gpa, &req).unwrap();
            fw.write(REG_DMA_HI, 8, desc_gpa.swap_bytes());
            let mut status = [0u8; 4];
            mem.read_bytes(desc_gpa, &mut status).unwrap();
            u32::from_be_bytes(status)
        };

        assert_eq!(
            write_dma_req(
                (u32::from(FW_CFG_FILE_DIR) << 16) | FW_CFG_DMA_CTL_SELECT | FW_CFG_DMA_CTL_READ,
                dir_len as u32,
                dir_gpa,
            ),
            0
        );
        let mut dir_bytes = vec![0u8; dir_len];
        mem.read_bytes(dir_gpa, &mut dir_bytes).unwrap();
        let count = u32::from_be_bytes(dir_bytes[0..4].try_into().unwrap()) as usize;
        let mut large_sel = None;
        for i in 0..count {
            let e = &dir_bytes[4 + i * 64..4 + (i + 1) * 64];
            let nul = e[8..].iter().position(|&b| b == 0).unwrap();
            if &e[8..8 + nul] == b"opt/test/large" {
                large_sel = Some(u16::from_be_bytes([e[4], e[5]]));
            }
        }
        let large_sel = large_sel.expect("large test file selector");

        // 1. Valid 20 MiB DMA read: pre-fill sentinel samples across entry and trailing-zero zones.
        let dma_len = 20 * 1024 * 1024usize;
        let dst_gpa = RAM_BASE + 0x10_0000;
        let sample_offsets = [0usize, 65535, 65536, file_len - 1, file_len, file_len + 65536, dma_len - 64];
        for &off in &sample_offsets {
            mem.write_bytes(dst_gpa + off as u64, &[0xa5u8; 64]).unwrap();
        }

        let ctrl = (u32::from(large_sel) << 16) | FW_CFG_DMA_CTL_SELECT | FW_CFG_DMA_CTL_READ;
        assert_eq!(write_dma_req(ctrl, dma_len as u32, dst_gpa), 0);

        let mut got_head = vec![0u8; file_len];
        mem.read_bytes(dst_gpa, &mut got_head).unwrap();
        assert_eq!(got_head, payload);

        // Verify trailing zeros across multiple chunks and the final bytes of the 20 MiB transfer.
        let mut zcheck = [0xffu8; 64];
        for &off in &[file_len, file_len + 65536, 16 * 1024 * 1024, dma_len - 64] {
            mem.read_bytes(dst_gpa + off as u64, &mut zcheck).unwrap();
            assert_eq!(zcheck, [0u8; 64], "expected zero fill at offset {off}");
        }

        // 2. Invalid GPA (partially past end of GuestMemory): error bit set, NO bytes overwritten.
        let partial_gpa = mem.end_ipa() - 32;
        let sentinel = [0x5cu8; 32];
        mem.write_bytes(partial_gpa, &sentinel).unwrap();
        assert_eq!(write_dma_req(ctrl, 64, partial_gpa), FW_CFG_DMA_CTL_ERROR);
        let mut after_partial = [0u8; 32];
        mem.read_bytes(partial_gpa, &mut after_partial).unwrap();
        assert_eq!(after_partial, sentinel, "invalid DMA range must not copy any bytes");

        // 3. u32::MAX length (larger than GuestMemory) and wrapping u64::MAX address -> error bit.
        let guard_gpa = RAM_BASE + 0x2_0000;
        mem.write_bytes(guard_gpa, &sentinel).unwrap();
        assert_eq!(write_dma_req(ctrl, u32::MAX, guard_gpa), FW_CFG_DMA_CTL_ERROR);
        let mut after_huge = [0u8; 32];
        mem.read_bytes(guard_gpa, &mut after_huge).unwrap();
        assert_eq!(after_huge, sentinel);

        assert_eq!(write_dma_req(ctrl, 64, u64::MAX - 16), FW_CFG_DMA_CTL_ERROR);
        assert_eq!(write_dma_req(ctrl, 64, RAM_BASE - 64), FW_CFG_DMA_CTL_ERROR);
    }
}
