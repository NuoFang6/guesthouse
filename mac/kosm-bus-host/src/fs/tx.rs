// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Batched non-blocking 24-byte `GhfsDoorbell` writer for `guesthouse-fsd`'s request pipe.

use super::shm::GhfsDoorbell;
use std::collections::VecDeque;
use std::io;
use std::mem::size_of;
use std::os::fd::RawFd;

const DOORBELL_BYTES: usize = size_of::<GhfsDoorbell>();
/// Pack up to 32 × 24 B = 768 B doorbells (<= 4096 B `PIPE_BUF`) into a single `write()` syscall.
const TX_WRITE_BATCH_MAX: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TxFlushOutcome {
    Done,
    WouldBlock,
    Closed,
}

/// Flushes queued 24-byte `GhfsDoorbell` entries into `tx_fd` in contiguous stack-packed
/// batches of up to 32 doorbells (768 bytes) per `libc::write()` syscall.
/// Returns `(outcome, write_syscalls)`.
pub(super) fn flush_doorbell_queue(
    tx_fd: RawFd,
    tx_queue: &mut VecDeque<GhfsDoorbell>,
    tx_partial_off: &mut usize,
) -> (TxFlushOutcome, usize) {
    let mut buf = [0u8; TX_WRITE_BATCH_MAX * DOORBELL_BYTES];
    let mut writes = 0usize;

    while !tx_queue.is_empty() {
        let mut packed = 0usize;
        let mut skip = *tx_partial_off;
        for db in tx_queue.iter().take(TX_WRITE_BATCH_MAX) {
            // SAFETY: `GhfsDoorbell` is `#[repr(C)]` POD of 24 bytes with no padding holes.
            let raw = unsafe {
                std::slice::from_raw_parts((db as *const GhfsDoorbell).cast::<u8>(), DOORBELL_BYTES)
            };
            let rem = &raw[skip..];
            buf[packed..packed + rem.len()].copy_from_slice(rem);
            packed += rem.len();
            skip = 0;
        }

        writes += 1;
        // SAFETY: `tx_fd` is a valid non-blocking pipe with `F_SETNOSIGPIPE`; `buf[..packed]` is readable.
        let n = unsafe { libc::write(tx_fd, buf.as_ptr().cast(), packed) };
        if n > 0 {
            let total = *tx_partial_off + n as usize;
            let completed = total / DOORBELL_BYTES;
            *tx_partial_off = total % DOORBELL_BYTES;
            for _ in 0..completed {
                tx_queue.pop_front();
            }
            continue;
        }
        if n < 0 {
            match io::Error::last_os_error().raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::EAGAIN) => return (TxFlushOutcome::WouldBlock, writes),
                _ => return (TxFlushOutcome::Closed, writes),
            }
        }
        return (TxFlushOutcome::Closed, writes);
    }
    (TxFlushOutcome::Done, writes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::shm::GHFS_DB_REQ;
    use crate::shm::PipePair;

    #[test]
    fn flush_doorbell_queue_batches_32_entries_into_single_write_and_handles_partial() {
        let pipe = PipePair::new().unwrap();
        let mut q: VecDeque<GhfsDoorbell> = (0..32u64)
            .map(|i| GhfsDoorbell {
                token: 100 + i,
                len: 64 + i as u32,
                error: 0,
                slot: i as u16,
                kind: GHFS_DB_REQ,
                flags: 0,
                aux: i as u32,
            })
            .collect();
        let mut partial = 0usize;
        let (outcome, syscalls) = flush_doorbell_queue(pipe.write_fd(), &mut q, &mut partial);
        assert_eq!(outcome, TxFlushOutcome::Done);
        assert_eq!(syscalls, 1, "32 doorbells (768 B) must flush in 1 contiguous write()");
        assert!(q.is_empty());
        assert_eq!(partial, 0);

        let mut got = [0u8; 32 * DOORBELL_BYTES];
        // SAFETY: reading 768 bytes from pipe read end.
        let n = unsafe { libc::read(pipe.read_fd(), got.as_mut_ptr().cast(), got.len()) };
        assert_eq!(n as usize, got.len());
        for i in 0..32usize {
            let mut db = GhfsDoorbell::default();
            // SAFETY: copying 24 aligned bytes into POD `GhfsDoorbell`.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    got.as_ptr().add(i * DOORBELL_BYTES),
                    (&mut db as *mut GhfsDoorbell).cast::<u8>(),
                    DOORBELL_BYTES,
                );
            }
            assert_eq!(db.token, 100 + i as u64);
            assert_eq!(db.slot, i as u16);
        }

        // Partial offset resume across 3 entries writes exact remaining 62 bytes in 1 syscall.
        for i in 0..3u64 {
            q.push_back(GhfsDoorbell { token: 500 + i, len: 40, slot: i as u16, ..Default::default() });
        }
        partial = 10;
        let (outcome2, syscalls2) = flush_doorbell_queue(pipe.write_fd(), &mut q, &mut partial);
        assert_eq!(outcome2, TxFlushOutcome::Done);
        assert_eq!(syscalls2, 1);
        assert!(q.is_empty());
        assert_eq!(partial, 0);
        let mut rem = [0u8; 3 * DOORBELL_BYTES];
        // SAFETY: reading remaining 62 bytes from pipe read end.
        let n2 = unsafe { libc::read(pipe.read_fd(), rem.as_mut_ptr().cast(), rem.len()) };
        assert_eq!(n2 as usize, 3 * DOORBELL_BYTES - 10);
    }
}
