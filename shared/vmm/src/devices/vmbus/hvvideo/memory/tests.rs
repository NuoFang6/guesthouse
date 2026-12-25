// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The video memory beside a graphics card's window, both as large as they get. The guest places the two, in a VM
//! that no processor runs in.

use std::sync::MutexGuard;

use super::*;
use crate::arch::x86_64::{X86_VMBUS_MMIO32_BASE, X86_VMBUS_MMIO32_SIZE};
use crate::devices::gpupv_ids::GPUPV_GLOBAL_MMIO_MB;
use crate::devices::gpupv_windows::Window;
use crate::devices::ramfb::{MAX_RAMFB_BYTES, MAX_RAMFB_HEIGHT, MAX_RAMFB_WIDTH};
use crate::hypervisor::whp::tests::one_at_a_time;
use crate::hypervisor::whp::{WhpForeignMemory, WhpPartition, WhpStage2Mapper};
use crate::machine::{DEFAULT_VMBUS_MMIO_BASE, DEFAULT_VMBUS_MMIO_SIZE};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
const PAGE: u64 = 4 << 10;
/// As the VMBus has them.
const LOW: Range<u64> = X86_VMBUS_MMIO32_BASE..X86_VMBUS_MMIO32_BASE + X86_VMBUS_MMIO32_SIZE;
const HIGH: Range<u64> = DEFAULT_VMBUS_MMIO_BASE..DEFAULT_VMBUS_MMIO_BASE + DEFAULT_VMBUS_MMIO_SIZE;
/// What the card's channel asks a guest to make room for.
const CARDS: u64 = GPUPV_GLOBAL_MMIO_MB as u64 * MIB;
const SCREENS: u64 = SIZE as u64;

struct Machine {
    screen: VideoMemory,
    card: Window,
    partition: Arc<WhpPartition>,
    /// Last, so the VM is gone before the next test's turn.
    _turn: MutexGuard<'static, ()>,
}

/// `None` on a PC that can't run a VM, or has a Windows too old for a card's memory.
fn machine() -> Option<Machine> {
    if let Err(e) = WhpPartition::available() {
        eprintln!("skipped: {e}");
        return None;
    }
    let turn = one_at_a_time();
    let partition = Arc::new(WhpPartition::new(1).unwrap());
    let foreign = WhpForeignMemory::new(Arc::clone(&partition));
    let foreign = foreign.inspect_err(|e| eprintln!("skipped: {e}")).ok()?;
    let card = Window::new(Arc::new(foreign), HIGH, Arc::default(), Arc::default());
    let ram = GuestMemory::new_shm(0, 1 << 20).unwrap();
    let mapper = Arc::new(WhpStage2Mapper::new(Arc::clone(&partition)));
    let screen = VideoMemory::new(&ram, mapper, vec![LOW, HIGH]).unwrap();
    Some(Machine { screen, card, partition, _turn: turn })
}

const CARD_AT: u64 = HIGH.start + GIB;
/// Places of the video memory that have a part of a card's window at [`CARD_AT`], and those that have none.
const OVER_IT: [u64; 5] = [
    CARD_AT - SCREENS + PAGE,
    CARD_AT,
    CARD_AT + CARDS / 2 + 0x3000,
    CARD_AT + CARDS - SCREENS,
    CARD_AT + CARDS - PAGE,
];
const BESIDE_IT: [u64; 3] = [CARD_AT - SCREENS, CARD_AT + CARDS, LOW.start];

#[test]
fn the_largest_picture_fits_the_video_memory() {
    const { assert!(MAX_RAMFB_WIDTH as u64 * MAX_RAMFB_HEIGHT as u64 * 4 <= SCREENS) };
    const { assert!(MAX_RAMFB_BYTES == SIZE) };
    // Both have room, and the screen also where Windows looks for it first.
    const { assert!(CARDS + SCREENS <= HIGH.end - HIGH.start && SCREENS <= LOW.end - LOW.start) };
}

#[test]
fn a_screen_gets_no_place_in_a_cards_window() {
    let Some(mut machine) = machine() else { return };
    let Machine { screen, card, .. } = &mut machine;
    assert!(card.place(CARD_AT, CARDS));
    for at in OVER_IT {
        assert_eq!(screen.put(Some(at)), Err(VmmError::Exists), "{at:#x}");
        assert!(!screen.is_there());
    }
    for at in BESIDE_IT {
        screen.put(Some(at)).unwrap();
        // It loses the place that it had, as after any place that it can't have.
        assert_eq!(screen.put(Some(CARD_AT)), Err(VmmError::Exists));
        assert!(!screen.is_there());
    }
    // The guest's next kernel may turn them round.
    assert!(card.give_up_lost());
    screen.put(Some(CARD_AT)).unwrap();
}

#[test]
fn a_card_gets_no_window_over_the_screens_memory() {
    let Some(mut machine) = machine() else { return };
    let Machine { screen, card, .. } = &mut machine;
    for at in OVER_IT {
        screen.put(Some(at)).unwrap();
        assert!(!card.place(CARD_AT, CARDS), "{at:#x}");
        assert!(screen.is_there());
    }
    for at in BESIDE_IT {
        screen.put(Some(at)).unwrap();
        assert!(card.place(CARD_AT, CARDS), "{at:#x}");
        assert!(card.give_up_lost());
    }
    // One that is refused has none any more, and gets the next that is free.
    screen.put(Some(CARD_AT + CARDS)).unwrap();
    assert!(card.place(CARD_AT, CARDS) && !card.place(CARD_AT + MIB, CARDS));
    screen.put(Some(CARD_AT)).unwrap();
    assert!(card.place(CARD_AT + SCREENS, CARDS));
}

/// A process has one VM at a time, and the next has to be able to start.
#[test]
fn a_window_goes_with_its_device() {
    let Some(machine) = machine() else { return };
    // The turn is the first here, so that it ends last.
    let Machine { _turn, partition, screen, card } = machine;
    assert!(card.place(CARD_AT, CARDS));
    drop((screen, card));
    assert_eq!(Arc::strong_count(&partition), 1);
}
