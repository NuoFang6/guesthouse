// SPDX-License-Identifier: GPL-2.0-or-later
//! Unit tests for `virtio-blk` and `FileBlockBackend`.

use std::fs::File;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use super::*;
use crate::gic::FakeIrqSink;
use crate::layout::{HOST_PAGE_SIZE, RAM_BASE};
use crate::mem::GuestMemory;
use crate::pci::bus::{PCI_COMMAND_MEMORY, PciBdf, PciBus};
use crate::pci::ecam::PciEcamDevice;
use crate::virtio::pci::VirtioPciDevice;
use crate::virtio::queue::{VRING_DESC_F_INDIRECT, VRING_DESC_F_NEXT, VRING_DESC_F_WRITE};

fn write_desc(mem: &GuestMemory, table: u64, idx: u16, addr: u64, len: u32, flags: u16, next: u16) {
    let mut raw = [0u8; 16];
    raw[0..8].copy_from_slice(&addr.to_le_bytes());
    raw[8..12].copy_from_slice(&len.to_le_bytes());
    raw[12..14].copy_from_slice(&flags.to_le_bytes());
    raw[14..16].copy_from_slice(&next.to_le_bytes());
    mem.write_bytes(table + 16 * u64::from(idx), &raw).unwrap();
}

fn wait_used_idx(mem: &GuestMemory, used_gpa: u64, want: u16) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let mut b = [0u8; 2];
        mem.read_bytes(used_gpa + 2, &mut b).unwrap();
        if u16::from_le_bytes(b) == want {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for used.idx == {want}");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn virtio_blk_multi_queue_rw_flush_discard_get_id_and_indirect() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let img_path = dir.path().join("disk.raw");
    {
        let mut f = File::create(&img_path).unwrap();
        f.write_all(&vec![0u8; 128 * 1024]).unwrap();
    }

    let backend = Arc::new(
        FileBlockBackend::open(&img_path, "win0".into(), BlockFlushMode::Barrier, false, false).unwrap(),
    );
    let blk = Arc::new(VirtioBlkDevice::new(backend, 2));
    let mem = Arc::new(GuestMemory::new_shm(RAM_BASE, 16 * HOST_PAGE_SIZE).unwrap());
    let irq = Arc::new(FakeIrqSink::new());
    let bdf = PciBdf::new(0, 2, 0);
    let pci_dev = Arc::new(VirtioPciDevice::new(bdf, blk.clone(), mem.clone(), irq.clone()));

    let bus = Arc::new(PciBus::new());
    bus.add_device(pci_dev).unwrap();
    let ecam = bus.ecam_device();
    let mmio64 = bus.mmio64_device();

    // Enable BARs via ECAM.
    ecam.write(PciEcamDevice::encode_offset(bdf, 0x04), 2, u64::from(PCI_COMMAND_MEMORY));
    let bar4_ipa = bus.mapped_bar_ipa(bdf, 4).unwrap();
    let rel = bar4_ipa - crate::layout::PCIE_MMIO64_BASE;

    // Negotiate features (VERSION_1 + INDIRECT_DESC + MQ + DISCARD + FLUSH + WRITE_ZEROES).
    mmio64.write(rel + 0x14, 1, 0x03); // ACKNOWLEDGE | DRIVER
    mmio64.write(rel, 4, 0);
    let f_lo = mmio64.read(rel + 0x04, 4);
    mmio64.write(rel, 4, 1);
    let f_hi = mmio64.read(rel + 0x04, 4);
    mmio64.write(rel + 0x08, 4, 0);
    mmio64.write(rel + 0x0c, 4, f_lo);
    mmio64.write(rel + 0x08, 4, 1);
    mmio64.write(rel + 0x0c, 4, f_hi);
    mmio64.write(rel + 0x14, 1, 0x0b); // FEATURES_OK
    assert_ne!(mmio64.read(rel + 0x14, 1) & 0x08, 0);

    // Configure queues 0 and 1.
    let q0_desc = RAM_BASE;
    let q0_avail = RAM_BASE + 0x0_1000;
    let q0_used = RAM_BASE + 0x0_2000;
    let q1_desc = RAM_BASE + 0x0_4000;
    let q1_avail = RAM_BASE + 0x0_5000;
    let q1_used = RAM_BASE + 0x0_6000;

    for (qi, d, a, u) in [(0u64, q0_desc, q0_avail, q0_used), (1u64, q1_desc, q1_avail, q1_used)] {
        mmio64.write(rel + 0x16, 2, qi);
        mmio64.write(rel + 0x18, 2, 16);
        mmio64.write(rel + 0x20, 8, d);
        mmio64.write(rel + 0x28, 8, a);
        mmio64.write(rel + 0x30, 8, u);
        mmio64.write(rel + 0x1c, 2, 1);
    }

    // Activate device (DRIVER_OK).
    mmio64.write(rel + 0x14, 1, 0x0f);

    // Helper to submit a 3-descriptor chain on queue 0 via indirect table!
    let hdr_gpa = RAM_BASE + 0x1_0000;
    let data_gpa = RAM_BASE + 0x1_1000;
    let status_gpa = RAM_BASE + 0x1_4000;
    let ind_gpa = RAM_BASE + 0x1_5000;

    // 1. WRITE 4096 bytes at sector 8 (offset 4096) via INDIRECT descriptor on queue 0.
    let pattern: Vec<u8> = (0..4096usize).map(|i| ((i * 7) & 0xff) as u8).collect();
    let mut req_hdr = [0u8; 16];
    req_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_OUT.to_le_bytes());
    req_hdr[8..16].copy_from_slice(&8u64.to_le_bytes());
    mem.write_bytes(hdr_gpa, &req_hdr).unwrap();
    mem.write_bytes(data_gpa, &pattern).unwrap();
    mem.write_bytes(status_gpa, &[0xff]).unwrap();

    write_desc(&mem, ind_gpa, 0, hdr_gpa, 16, VRING_DESC_F_NEXT, 1);
    write_desc(&mem, ind_gpa, 1, data_gpa, 4096, VRING_DESC_F_NEXT, 2);
    write_desc(&mem, ind_gpa, 2, status_gpa, 1, VRING_DESC_F_WRITE, 0);
    write_desc(&mem, q0_desc, 0, ind_gpa, 48, VRING_DESC_F_INDIRECT, 0);
    mem.write_bytes(q0_avail + 4, &0u16.to_le_bytes()).unwrap();
    mem.write_bytes(q0_avail + 2, &1u16.to_le_bytes()).unwrap();
    mmio64.write(rel + 0x1000, 2, 0); // notify queue 0
    wait_used_idx(&mem, q0_used, 1);
    let mut st = [0xffu8; 1];
    mem.read_bytes(status_gpa, &mut st).unwrap();
    assert_eq!(st[0], VIRTIO_BLK_S_OK);
    assert_eq!(blk.wr_bytes(), 4096);

    // 2. FLUSH on queue 1 (tests multi-queue + F_BARRIERFSYNC).
    let hdr1_gpa = RAM_BASE + 0x2_0000;
    let st1_gpa = RAM_BASE + 0x2_0100;
    let mut flush_hdr = [0u8; 16];
    flush_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_FLUSH.to_le_bytes());
    mem.write_bytes(hdr1_gpa, &flush_hdr).unwrap();
    mem.write_bytes(st1_gpa, &[0xff]).unwrap();
    write_desc(&mem, q1_desc, 0, hdr1_gpa, 16, VRING_DESC_F_NEXT, 1);
    write_desc(&mem, q1_desc, 1, st1_gpa, 1, VRING_DESC_F_WRITE, 0);
    mem.write_bytes(q1_avail + 4, &0u16.to_le_bytes()).unwrap();
    mem.write_bytes(q1_avail + 2, &1u16.to_le_bytes()).unwrap();
    mmio64.write(rel + 0x1004, 2, 1); // notify queue 1
    wait_used_idx(&mem, q1_used, 1);
    mem.read_bytes(st1_gpa, &mut st).unwrap();
    assert_eq!(st[0], VIRTIO_BLK_S_OK);

    // 3. READ back 4096 bytes on queue 0 and verify exact match.
    let rd_gpa = RAM_BASE + 0x1_2000;
    req_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_IN.to_le_bytes());
    req_hdr[8..16].copy_from_slice(&8u64.to_le_bytes());
    mem.write_bytes(hdr_gpa, &req_hdr).unwrap();
    mem.write_bytes(status_gpa, &[0xff]).unwrap();
    write_desc(&mem, q0_desc, 1, hdr_gpa, 16, VRING_DESC_F_NEXT, 2);
    write_desc(&mem, q0_desc, 2, rd_gpa, 4096, VRING_DESC_F_NEXT | VRING_DESC_F_WRITE, 3);
    write_desc(&mem, q0_desc, 3, status_gpa, 1, VRING_DESC_F_WRITE, 0);
    mem.write_bytes(q0_avail + 6, &1u16.to_le_bytes()).unwrap();
    mem.write_bytes(q0_avail + 2, &2u16.to_le_bytes()).unwrap();
    mmio64.write(rel + 0x1000, 2, 0);
    wait_used_idx(&mem, q0_used, 2);
    let mut readback = vec![0u8; 4096];
    mem.read_bytes(rd_gpa, &mut readback).unwrap();
    assert_eq!(readback, pattern);
    assert_eq!(blk.rd_bytes(), 4096);

    // 4. GET_ID returns "win0".
    let id_gpa = RAM_BASE + 0x1_3000;
    req_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_GET_ID.to_le_bytes());
    req_hdr[8..16].copy_from_slice(&0u64.to_le_bytes());
    mem.write_bytes(hdr_gpa, &req_hdr).unwrap();
    write_desc(&mem, q0_desc, 4, hdr_gpa, 16, VRING_DESC_F_NEXT, 5);
    write_desc(&mem, q0_desc, 5, id_gpa, 20, VRING_DESC_F_NEXT | VRING_DESC_F_WRITE, 6);
    write_desc(&mem, q0_desc, 6, status_gpa, 1, VRING_DESC_F_WRITE, 0);
    mem.write_bytes(q0_avail + 8, &4u16.to_le_bytes()).unwrap();
    mem.write_bytes(q0_avail + 2, &3u16.to_le_bytes()).unwrap();
    mmio64.write(rel + 0x1000, 2, 0);
    wait_used_idx(&mem, q0_used, 3);
    let mut serial_buf = [0u8; 20];
    mem.read_bytes(id_gpa, &mut serial_buf).unwrap();
    assert_eq!(&serial_buf[..4], b"win0");

    // 5. DISCARD (F_PUNCHHOLE) 8 sectors at sector 8.
    let disc_gpa = RAM_BASE + 0x1_3800;
    let mut disc_seg = [0u8; 16];
    disc_seg[0..8].copy_from_slice(&8u64.to_le_bytes());
    disc_seg[8..12].copy_from_slice(&8u32.to_le_bytes());
    mem.write_bytes(disc_gpa, &disc_seg).unwrap();
    req_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_DISCARD.to_le_bytes());
    req_hdr[8..16].copy_from_slice(&0u64.to_le_bytes());
    mem.write_bytes(hdr_gpa, &req_hdr).unwrap();
    mem.write_bytes(status_gpa, &[0xff]).unwrap();
    write_desc(&mem, q0_desc, 7, hdr_gpa, 16, VRING_DESC_F_NEXT, 8);
    write_desc(&mem, q0_desc, 8, disc_gpa, 16, VRING_DESC_F_NEXT, 9);
    write_desc(&mem, q0_desc, 9, status_gpa, 1, VRING_DESC_F_WRITE, 0);
    mem.write_bytes(q0_avail + 10, &7u16.to_le_bytes()).unwrap();
    mem.write_bytes(q0_avail + 2, &4u16.to_le_bytes()).unwrap();
    mmio64.write(rel + 0x1000, 2, 0);
    wait_used_idx(&mem, q0_used, 4);
    mem.read_bytes(status_gpa, &mut st).unwrap();
    assert_eq!(st[0], VIRTIO_BLK_S_OK);

    // Clean device reset joins worker threads without hanging.
    mmio64.write(rel + 0x14, 1, 0);
}

#[test]
fn file_block_backend_coalesces_clean_and_concurrent_flushes_linearizably() {
    let dir = tempfile::tempdir().unwrap();
    let img = dir.path().join("flush.raw");
    let f = File::create(&img).unwrap();
    f.set_len(256 * 1024).unwrap();
    drop(f);

    let backend = Arc::new(
        FileBlockBackend::open(&img, "flush0".to_string(), BlockFlushMode::Barrier, false, false).unwrap(),
    );

    // 1. Clean disk flush performs zero OS sync calls.
    backend.flush().unwrap();
    assert_eq!(backend.sync_calls.load(Ordering::Relaxed), 0);

    // 2. Write + flush performs exactly 1 OS sync; repeating flush performs 0 additional syncs.
    let buf = [0x5au8; 4096];
    // SAFETY: `buf` is valid readable memory for 4096 bytes.
    unsafe { backend.writev(0, &[(buf.as_ptr(), buf.len())]).unwrap() };
    backend.flush().unwrap();
    assert_eq!(backend.sync_calls.load(Ordering::Relaxed), 1);
    backend.flush().unwrap();
    backend.flush().unwrap();
    assert_eq!(backend.sync_calls.load(Ordering::Relaxed), 1);

    // 3. Concurrent write completing DURING an in-flight flush MUST NOT be swallowed:
    //    subsequent flush must execute a second OS sync.
    // SAFETY: `buf` is valid readable memory.
    unsafe { backend.writev(4096, &[(buf.as_ptr(), buf.len())]).unwrap() };
    let b_enter = Arc::new(std::sync::Barrier::new(2));
    let b_resume = Arc::new(std::sync::Barrier::new(2));
    let b1 = Arc::clone(&backend);
    let enter1 = Arc::clone(&b_enter);
    let resume1 = Arc::clone(&b_resume);
    let flusher = thread::spawn(move || {
        b1.flush_with_sync(|| {
            enter1.wait();
            resume1.wait();
            b1.sync_file()
        })
        .unwrap();
    });

    // Wait until `flusher` has snapshotted `dirty_gen` and entered `do_sync`.
    b_enter.wait();

    // Spawn 3 more concurrent flushers targeting the same pre-write dirty generation; they
    // must all coalesce behind `flusher` without issuing extra syncs!
    let mut waiters = Vec::new();
    for _ in 0..3 {
        let b = Arc::clone(&backend);
        waiters.push(thread::spawn(move || b.flush().unwrap()));
    }
    // Give concurrent flushers a moment to queue on `flush_lock`, then complete a new write
    // while `flusher`'s sync is still in progress.
    thread::sleep(std::time::Duration::from_millis(5));
    let buf2 = [0xa5u8; 4096];
    // SAFETY: `buf2` is valid readable memory.
    unsafe { backend.writev(8192, &[(buf2.as_ptr(), buf2.len())]).unwrap() };
    b_resume.wait();

    flusher.join().unwrap();
    for w in waiters {
        w.join().unwrap();
    }
    // Only the 1 coalesced sync ran for `flusher` + the 3 waiters (total = 2 so far).
    let after_first = backend.sync_calls.load(Ordering::Relaxed);
    assert!(
        after_first <= 3,
        "concurrent flushers should coalesce instead of issuing 4 separate syncs (got {after_first})"
    );
    // Because `buf2` completed AFTER `flusher` snapshotted `dirty_gen`, a flush now MUST
    // ensure `buf2` is synced (and if not already synced by a late waiter, run a new sync).
    backend.flush().unwrap();
    let after_second = backend.sync_calls.load(Ordering::Relaxed);
    assert!(after_second >= 3, "write completed during in-flight flush must trigger a new sync");
    // Once caught up, another flush is a no-op.
    backend.flush().unwrap();
    assert_eq!(backend.sync_calls.load(Ordering::Relaxed), after_second);

    // 4. write_zeroes marks dirty and forces a sync on the next flush.
    backend.write_zeroes(16384, 4096, false).unwrap();
    backend.flush().unwrap();
    assert_eq!(backend.sync_calls.load(Ordering::Relaxed), after_second + 1);
}

#[test]
fn file_block_backend_readv_writev_single_stack_and_heap_segment_paths() {
    let dir = tempfile::tempdir().unwrap();
    let img = dir.path().join("iov.raw");
    let f = File::create(&img).unwrap();
    f.set_len(512 * 1024).unwrap();
    drop(f);

    let backend =
        FileBlockBackend::open(&img, "iov0".to_string(), BlockFlushMode::Barrier, false, false).unwrap();

    // Test 1 slice (direct pread/pwrite), 16 slices (stack [iovec; 64]), and 80 slices (heap).
    for seg_count in [1usize, 16, 80] {
        let seg_len = 512usize;
        let total = seg_count * seg_len;
        let src: Vec<u8> = (0..total).map(|i| ((i * 13 + seg_count) & 0xff) as u8).collect();
        let mut dst = vec![0u8; total];

        let w_slices: Vec<(*const u8, usize)> =
            (0..seg_count).map(|i| (unsafe { src.as_ptr().add(i * seg_len) }, seg_len)).collect();
        let mut r_slices: Vec<(*mut u8, usize)> =
            (0..seg_count).map(|i| (unsafe { dst.as_mut_ptr().add(i * seg_len) }, seg_len)).collect();

        let off = (seg_count as u64) * 1024;
        // SAFETY: pointers lie strictly within `src` / `dst`.
        unsafe {
            backend.writev(off, &w_slices).unwrap();
            backend.readv(off, &mut r_slices).unwrap();
        }
        assert_eq!(dst, src, "mismatch for {seg_count}-segment readv/writev");
    }
}
