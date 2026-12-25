// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! How long it takes to have very many pieces of memory taken from a guest. A guest that loses the card has them all
//! taken out before its programs end.

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::time::Instant;

use guesthouse_gpupv::ProgramId;
use guesthouse_gpupv::starter::LAST_WORD;

use super::super::super::tests::vm;
use super::*;
use crate::devices::gpupv_windows::{MOST_SHOWN, Window};

const PAGE: usize = 0x1000;
/// Far from the guest's RAM, and with a hole after each piece as other sizes leave them.
const AT: u64 = 64 << 30;
const SOURCE: usize = 16 << 20;

#[test]
#[ignore = "it only measures"]
fn many_pieces_are_taken_out() {
    let Some(vm) = vm(1, &[0xf4]) else { return };
    let Ok(memory) = WhpForeignMemory::new(Arc::clone(&vm.partition)) else { return };
    let layout = Layout::from_size_align(SOURCE, PAGE).unwrap();
    // SAFETY: the layout has a size.
    let source = unsafe { alloc_zeroed(layout) };
    assert!(!source.is_null());
    // SAFETY: memory of this process, for as long as it's mapped below.
    (0..SOURCE).step_by(PAGE).for_each(|at| unsafe { source.add(at).write_volatile(1) });
    let own = guesthouse_gpupv::handles::this_process();
    for count in [1 << 12, 1 << 16, 1 << 18, 1 << 20] {
        let place = |piece: usize| AT + 2 * (piece * PAGE) as u64;
        let from = Instant::now();
        for piece in 0..count {
            let address = source.expose_provenance() + piece * PAGE % SOURCE;
            memory.map(own, address as u64, place(piece), PAGE as u64, true).unwrap();
        }
        let shown = from.elapsed();
        let from = Instant::now();
        (0..count).for_each(|piece| memory.unmap(place(piece), PAGE as u64).unwrap());
        println!("{count} pieces: shown in {shown:?}, taken out in {:?}", from.elapsed());
    }
    // SAFETY: made above with this layout, and nothing of it is mapped any more.
    unsafe { dealloc(source, layout) };
}

/// As many as a guest is ever shown, and larger ones too. The larger ones have a gap between them, as they begin at
/// larger pages.
#[test]
#[ignore = "it measures, and wants a PC that has nothing else to do"]
fn all_that_a_guest_may_be_shown_is_taken_out_in_time() {
    const LARGE: usize = 2 << 20;
    let layout = Layout::from_size_align(SOURCE, LARGE).unwrap();
    // SAFETY: the layout has a size.
    let source = unsafe { alloc_zeroed(layout) };
    assert!(!source.is_null());
    let address = source.expose_provenance() as u64;
    let own = guesthouse_gpupv::handles::this_process();
    // The largest are 16 GiB in all, as much as a card has.
    for (bytes, count) in [(PAGE, MOST_SHOWN), ((64 << 10) + PAGE, MOST_SHOWN), (LARGE + PAGE, 1 << 13)] {
        let Some(vm) = vm(1, &[0xf4]) else { return };
        let Ok(memory) = WhpForeignMemory::new(Arc::clone(&vm.partition)) else { return };
        let room = (bytes.next_multiple_of(LARGE) * count) as u64;
        let window = Window::new(Arc::new(memory), AT..AT + room, Arc::default(), Arc::default());
        assert!(window.place(AT, room));
        for piece in 0..count {
            // One program alone can't have so many.
            let program = ProgramId(1 + piece as u32 % 2);
            assert!(window.show(program, own, (address, bytes as u64), true).is_some());
        }
        let from = Instant::now();
        assert!(window.close());
        let took = from.elapsed();
        println!("{count} pieces of {bytes:#x} bytes: taken out in {took:?}");
        assert!(took < LAST_WORD);
        assert!(window.give_up_lost());
    }
    // SAFETY: made above with this layout, and nothing of it is mapped any more.
    unsafe { dealloc(source, layout) };
}

/// After a program's process has gone, each 64 KiB that the program still gets to is a piece of its own. The guest's
/// next kernel waits until they are all taken out.
#[test]
#[ignore = "it only measures"]
fn many_places_are_given_up_that_have_lost_their_memory() {
    const TOUCHED: u64 = 64 << 10;
    /// Shown again and again, so that the PC needn't have as much as the guest sees.
    const SHOWN: usize = 1 << 30;
    let layout = Layout::from_size_align(SHOWN, 2 << 20).unwrap();
    // SAFETY: the layout has a size.
    let source = unsafe { alloc_zeroed(layout) };
    assert!(!source.is_null());
    let own = guesthouse_gpupv::handles::this_process();
    let program = ProgramId(1);
    for gigabytes in [4, 16, 64, 240] {
        let Some(vm) = vm(1, &[0xf4]) else { return };
        let Ok(memory) = WhpForeignMemory::new(Arc::clone(&vm.partition)) else { return };
        let bytes = gigabytes << 30;
        let window = Window::new(Arc::new(memory), AT..AT + bytes, Arc::default(), Arc::default());
        assert!(window.place(AT, bytes));
        for _ in 0..gigabytes {
            let address = source.expose_provenance() as u64;
            assert!(window.show(program, own, (address, SHOWN as u64), true).is_some());
        }
        let from = Instant::now();
        assert!(window.lose(program));
        let lost = from.elapsed();
        let from = Instant::now();
        assert!((0..bytes / TOUCHED).all(|place| window.fill_in(AT + place * TOUCHED)));
        let touched = from.elapsed();
        let from = Instant::now();
        assert!(window.give_up_lost());
        println!(
            "{gigabytes} GiB: lost in {lost:?}, {} places touched in {touched:?}, given up in {:?}",
            bytes / TOUCHED,
            from.elapsed()
        );
    }
    // SAFETY: made above with this layout, and nothing of it is mapped any more.
    unsafe { dealloc(source, layout) };
}
