// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use super::*;

const MIB: u64 = 1 << 20;

/// Notes what the guest was kept from, and looks at the memory meanwhile.
#[derive(Default)]
struct Guest {
    asked: Mutex<Vec<(u64, u64)>>,
    mem: Mutex<std::sync::Weak<GuestMemory>>,
    refuses: bool,
}

impl GuestSide for Guest {
    fn without_guest(&self, gpa: u64, len: u64, free: &mut dyn FnMut()) -> Result<(), VmmError> {
        self.asked.lock().unwrap().push((gpa, len));
        if self.refuses {
            return Err(VmmError::Denied);
        }
        let mem = self.mem.lock().unwrap().upgrade().unwrap();
        for inside in [gpa, gpa + len - 1] {
            assert!(mem.read_bytes(inside, &mut [0]).is_none(), "a device reaches {inside:#x}");
            assert!(mem.write_bytes(inside, &[1]).is_none());
        }
        assert!(mem.read_bytes(gpa - 1, &mut [0; 2]).is_none(), "one that begins before it");
        for outside in [gpa - 1, gpa + len] {
            assert!(mem.read_bytes(outside, &mut [0]).is_some(), "{outside:#x} is none of it");
        }
        free();
        Ok(())
    }
}

fn memory(refuses: bool) -> (Arc<GuestMemory>, Arc<Guest>) {
    let mem = Arc::new(GuestMemory::new_split(0, 16 * MIB as usize, 1 << 32, 32 * MIB as usize).unwrap());
    let guest = Arc::new(Guest { refuses, ..Guest::default() });
    *guest.mem.lock().unwrap() = Arc::downgrade(&mem);
    mem.set_guest_side(Arc::clone(&guest) as _);
    (mem, guest)
}

/// Whether the page at `gpa` takes any of the PC's RAM for this process.
fn is_resident(mem: &GuestMemory, gpa: u64) -> bool {
    use windows_sys::Win32::System::ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let offset = mem.checked_offset(gpa, 1).unwrap();
    let mut page = PSAPI_WORKING_SET_EX_INFORMATION {
        VirtualAddress: mem.host_ptr().wrapping_add(offset).cast(),
        ..Default::default()
    };
    // SAFETY: one entry of the size said, about an address of our own.
    let ok = unsafe {
        K32QueryWorkingSetEx(GetCurrentProcess(), (&raw mut page).cast(), size_of_val(&page) as u32)
    };
    assert_ne!(ok, 0, "{}", io::Error::last_os_error());
    // SAFETY: every bit pattern is a valid number. The lowest bit says that the page is there.
    unsafe { page.VirtualAttributes.Flags & 1 != 0 }
}

#[test]
fn whole_pieces_go_back_to_the_pc_and_can_be_used_again() {
    let (mem, guest) = memory(false);
    for gpa in [2 * MIB, 4 * MIB, 6 * MIB, 8 * MIB, (1 << 32) + 2 * MIB] {
        mem.write_u64_le(gpa, 7).unwrap();
        assert!(is_resident(&mem, gpa));
    }
    // From the middle of one to the middle of another.
    assert_eq!(mem.discard_range(3 * MIB, 6 * MIB as usize), Some(4 * MIB as usize));
    assert_eq!(mem.discard_range((1 << 32) + 2 * MIB, 2 * MIB as usize), Some(2 * MIB as usize));
    assert_eq!(*guest.asked.lock().unwrap(), [(4 * MIB, 4 * MIB), ((1 << 32) + 2 * MIB, 2 * MIB)]);
    for gpa in [4 * MIB, 6 * MIB, (1 << 32) + 2 * MIB] {
        assert!(!is_resident(&mem, gpa), "{gpa:#x}");
        mem.write_u64_le(gpa, 8).unwrap();
        assert_eq!(mem.read_u64_le(gpa), Some(8));
    }
    assert_eq!([2 * MIB, 8 * MIB].map(|gpa| mem.read_u64_le(gpa)), [Some(7); 2]);
}

#[test]
fn a_range_that_is_no_ram_or_less_than_a_piece_is_left_alone() {
    let (mem, guest) = memory(false);
    for (gpa, len) in [
        (15 * MIB, 2 * MIB),
        (16 * MIB, MIB),
        (u64::MAX - 4095, 4096),
        (0, 1 << 40),
        ((1 << 32) - 1, 4 * MIB),
    ] {
        assert_eq!(mem.discard_range(gpa, len as usize), None, "{gpa:#x}");
    }
    for (gpa, len) in [(2 * MIB, 0), (2 * MIB, 2 * MIB - 1), (3 * MIB, 2 * MIB), (2 * MIB + 1, 2 * MIB)] {
        assert_eq!(mem.discard_range(gpa, len as usize), Some(0), "{gpa:#x}");
    }
    assert!(guest.asked.lock().unwrap().is_empty());
}

#[test]
fn what_somebody_keeps_stays_until_they_let_go_of_it() {
    let (mem, guest) = memory(false);
    let picture = mem.keep(5 * MIB, 2 * MIB as usize).unwrap();
    let again = mem.keep(5 * MIB, 2 * MIB as usize).unwrap();
    assert!(mem.keep(15 * MIB, 2 * MIB as usize).is_none());
    mem.write_u64_le(6 * MIB, 7).unwrap();
    assert_eq!(mem.discard_range(2 * MIB, 8 * MIB as usize), Some(4 * MIB as usize));
    assert_eq!(*guest.asked.lock().unwrap(), [(2 * MIB, 2 * MIB), (8 * MIB, 2 * MIB)]);
    assert_eq!(mem.read_u64_le(6 * MIB), Some(7));
    drop(picture);
    assert_eq!(mem.discard_range(4 * MIB, 4 * MIB as usize), Some(0), "the other one still keeps it");
    drop(again);
    assert_eq!(mem.discard_range(4 * MIB, 4 * MIB as usize), Some(4 * MIB as usize));
}

#[test]
fn a_transfer_in_flight_is_waited_for() {
    let (mem, guest) = memory(false);
    let transfer = mem.begin_owned_dma();
    let giving = {
        let mem = Arc::clone(&mem);
        std::thread::spawn(move || mem.discard_range(2 * MIB, 2 * MIB as usize))
    };
    while !mem.dma_drain_pending() {
        std::thread::yield_now();
    }
    assert!(guest.asked.lock().unwrap().is_empty());
    drop(transfer);
    assert_eq!(giving.join().unwrap(), Some(2 * MIB as usize));
}

#[test]
fn memory_that_another_program_has_is_not_given_back() {
    let (mem, guest) = memory(false);
    mem.mark_shared_with_external_worker().unwrap();
    assert_eq!(mem.discard_range(2 * MIB, 2 * MIB as usize), Some(0));
    assert!(guest.asked.lock().unwrap().is_empty());
}

#[test]
fn after_a_failure_it_is_not_tried_again() {
    let (mem, guest) = memory(true);
    mem.write_u64_le(2 * MIB, 7).unwrap();
    for _ in 0..3 {
        assert_eq!(mem.discard_range(2 * MIB, 2 * MIB as usize), Some(0));
    }
    assert_eq!(guest.asked.lock().unwrap().len(), 1);
    assert_eq!(mem.read_u64_le(2 * MIB), Some(7), "it is open again, with what was in it");
}

#[test]
fn a_guest_that_reports_without_end_gets_no_more_than_its_share() {
    let give_back = GiveBack::default();
    let start = Instant::now();
    assert_eq!(give_back.allowance(MOST_PER_SECOND - PIECE, start), MOST_PER_SECOND - PIECE);
    let soon = start + Duration::from_millis(999);
    assert_eq!(give_back.allowance(8 * PIECE, soon), PIECE);
    assert_eq!(give_back.allowance(PIECE, soon), 0);
    assert_eq!(give_back.allowance(PIECE, start + Duration::from_secs(1)), PIECE);
}

#[test]
fn the_free_pages_between_those_that_are_kept_are_found() {
    let range = |start, end| Range { start, end };
    let find = |kept: &[Range], start, end| first_free(kept, range(start, end), 10).map(|r| (r.start, r.end));
    assert_eq!(find(&[], 10, 50), Some((10, 50)));
    assert_eq!(find(&[range(35, 36)], 10, 50), Some((10, 30)));
    assert_eq!(find(&[range(35, 36)], 30, 50), Some((40, 50)));
    // In any order, next to each other and across.
    assert_eq!(find(&[range(25, 30), range(5, 21)], 10, 50), Some((30, 50)));
    assert_eq!(find(&[range(0, 100)], 10, 50), None);
    assert_eq!(find(&[range(0, 10), range(50, 60)], 10, 50), Some((10, 50)));
}

#[test]
fn who_has_to_stop_leaves_the_rest_alone() {
    let mem = Arc::new(GuestMemory::new_shm(0, 256 * MIB as usize).unwrap());
    let guest = Arc::new(Guest::default());
    *guest.mem.lock().unwrap() = Arc::downgrade(&mem);
    mem.set_guest_side(Arc::clone(&guest) as _);
    let stopped = || guest.asked.lock().unwrap().len() == 2;
    assert_eq!(mem.discard_range_until(2 * MIB, 250 * MIB as usize, stopped), Some(128 * MIB as usize));
    assert_eq!(*guest.asked.lock().unwrap(), [(2 * MIB, 64 * MIB), (66 * MIB, 64 * MIB)]);
}
