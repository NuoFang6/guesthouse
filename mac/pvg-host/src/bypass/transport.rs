// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Kosmodrom's words on QEMU's socket, beside the ones in `wire` (QEMU's patch 0012 to `pvg-fwd`).
//!
//! - READY's third number says that this process takes Kosmodrom (bit 0). QEMU then gives the guest BAR
//!   4 and four MSI vectors, and sends DOORBELL at once, with the read end of the doorbell's
//!   eventfd (a pipe on macOS) as ancillary data.
//! - SETUP comes when the guest's kernel has written its kernel block's and device page's
//!   addresses into BAR 4 and asked for it. It is not answered.
//! - CLOCK precedes each SETUP (and may arrive again afterwards): the Mac's counter less the
//!   guest's virtual counter (hvf's vtimer offset), for the device page's clock line.
//! - Vector 2 is raised with `wire`'s INTERRUPT, as the device's vectors are.

use crate::wire::MESSAGE_BYTES;

const READY: u32 = 0x82;
const DOORBELL: u32 = 6;
const SETUP: u32 = 7;
const CLOCK: u32 = 8;
const EARLY_FB: u32 = 9;
/// READY's third number: this process takes Kosmodrom.
const READY_KOSM: u64 = 1;
/// READY's third number, with the bit above: this process has no device, Kosmodrom alone (QEMU's
/// patch 0015, `kosm-only=on`).
const READY_ONLY: u64 = 2;
/// Kosmodrom's MSI vector.
pub const VECTOR: u32 = 2;

/// Where the guest's kernel put its two pages, in guest physical addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setup {
    pub kernel_block: u64,
    pub kernel_block_bytes: u64,
    pub device_page: u64,
}

fn word32(message: &[u8; MESSAGE_BYTES], at: usize) -> u32 {
    u32::from_le_bytes(message[at..at + 4].try_into().expect("four bytes"))
}

fn word64(message: &[u8; MESSAGE_BYTES], at: usize) -> u64 {
    u64::from_le_bytes(message[at..at + 8].try_into().expect("eight bytes"))
}

/// READY: no register bytes, and in their place the size of the picture the firmware may show (0 by 0 for none).
pub fn ready_alone(width: u32, height: u32) -> [u8; MESSAGE_BYTES] {
    let mut bytes = [0; MESSAGE_BYTES];
    bytes[0..4].copy_from_slice(&READY.to_le_bytes());
    bytes[8..16].copy_from_slice(&(u64::from(width) | u64::from(height) << 32).to_le_bytes());
    bytes[24..32].copy_from_slice(&(READY_KOSM | READY_ONLY).to_le_bytes());
    bytes
}

/// The firmware's framebuffer on a device with Kosmodrom alone, as the guest named it: where it
/// is in guest memory, its size and its bytes. All of it is the guest's word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EarlyFb {
    pub address: u64,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
}

/// EARLY_FB: `Some(None)` says the firmware's picture is over, `None` another message.
pub fn early_fb(message: &[u8; MESSAGE_BYTES]) -> Option<Option<EarlyFb>> {
    (word32(message, 0) == EARLY_FB).then(|| {
        let (address, size) = (word64(message, 8), word64(message, 16));
        (address != 0).then_some(EarlyFb {
            address,
            width: size as u32,
            height: (size >> 32) as u32,
            bytes: word64(message, 24),
        })
    })
}

/// Whether a message is DOORBELL (its file comes with it).
pub fn is_doorbell(message: &[u8; MESSAGE_BYTES]) -> bool {
    word32(message, 0) == DOORBELL
}

/// SETUP's three numbers, or `None` for another message.
pub fn setup(message: &[u8; MESSAGE_BYTES]) -> Option<Setup> {
    (word32(message, 0) == SETUP).then(|| Setup {
        kernel_block: word64(message, 8),
        device_page: word64(message, 16),
        kernel_block_bytes: word64(message, 24),
    })
}

/// CLOCK's number, or `None` for another message.
pub fn clock(message: &[u8; MESSAGE_BYTES]) -> Option<u64> {
    (word32(message, 0) == CLOCK).then(|| word64(message, 8))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_reads_as_qemu_writes_it() {
        let mut message = [0u8; MESSAGE_BYTES];
        message[0..4].copy_from_slice(&SETUP.to_le_bytes());
        message[8..16].copy_from_slice(&0x1_2345_c000u64.to_le_bytes());
        message[16..24].copy_from_slice(&0x1_0000_4000u64.to_le_bytes());
        message[24..32].copy_from_slice(&0x8000u64.to_le_bytes());
        assert_eq!(
            setup(&message),
            Some(Setup {
                kernel_block: 0x1_2345_c000,
                kernel_block_bytes: 0x8000,
                device_page: 0x1_0000_4000
            })
        );
        assert!(!is_doorbell(&message));
        let alone = ready_alone(1280, 800);
        assert_eq!((word64(&alone, 8), word64(&alone, 16), word64(&alone, 24)), (800 << 32 | 1280, 0, 3));
        message[0..4].copy_from_slice(&EARLY_FB.to_le_bytes());
        message[16..24].copy_from_slice(&(800u64 << 32 | 1280).to_le_bytes());
        let shown = EarlyFb { address: 0x1_2345_c000, width: 1280, height: 800, bytes: 0x8000 };
        assert_eq!(early_fb(&message), Some(Some(shown)));
        message[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(early_fb(&message), Some(None));
    }
}
