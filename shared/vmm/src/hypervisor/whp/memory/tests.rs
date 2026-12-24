// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! RAM that a guest gets piece by piece. A PC without the hypervisor skips the live tests.

use std::time::{Duration, Instant};

use super::super::tests::{CODE, Recorder, one_at_a_time, start_in_real_mode};
use super::super::{WhpExit, WhpIrqChip, WhpVcpu};
use super::*;
use crate::mmio::MmioRouter;
use crate::pio::{PioDevice, PioRouterBuilder};

const MIB: u64 = 1 << 20;
const HANDLER: u64 = 0x2000;
const VECTOR: u64 = 0x20;

struct Guest {
    vcpus: Vec<WhpVcpu>,
    mapper: WhpStage2Mapper,
    mem: Arc<GuestMemory>,
    ports: Arc<Recorder>,
    partition: Arc<WhpPartition>,
    /// Last, so the VM is gone before the next test's turn.
    _turn: MutexGuard<'static, ()>,
}

/// A VM whose processors all start `code` in real mode, with a recorder at ports 0x10 to 0x13. Their data segment is
/// all of the first 4 GiB, and their stack ends at `stack`.
fn guest(num_vcpus: u32, code: &[u8], ram: u64, stack: u64) -> Option<Guest> {
    if let Err(err) = WhpPartition::available() {
        eprintln!("skipped: {err}");
        return None;
    }
    let turn = one_at_a_time();
    let partition = Arc::new(WhpPartition::new(num_vcpus).unwrap());
    let mem = Arc::new(GuestMemory::new_shm(0, ram as usize).unwrap());
    mem.write_bytes(CODE, code).unwrap();
    let mapper = WhpStage2Mapper::new(Arc::clone(&partition));
    mapper.map_guest_memory(&mem).unwrap();
    let ports = Arc::new(Recorder::default());
    let mut pio = PioRouterBuilder::new();
    pio.register(0x10, 4, Arc::clone(&ports) as Arc<dyn PioDevice>);
    let pio = Arc::new(pio.build().unwrap());
    let irq = Arc::new(WhpIrqChip::new(Arc::clone(&partition)));
    let mmio = Arc::new(MmioRouter::builder().build().unwrap());
    let vcpus = (0..num_vcpus).map(|index| {
        let (irq, mem) = (Arc::clone(&irq), Arc::clone(&mem));
        let vcpu = WhpVcpu::new(Arc::clone(&partition), index, irq, mem, Arc::clone(&pio), Arc::clone(&mmio));
        start_in_real_mode(&partition, index, 0).unwrap();
        let names = [WHvX64RegisterDs, WHvX64RegisterSs];
        let mut segments = partition.registers(index, &names).unwrap();
        // SAFETY: both are segments. The limit counts in pages from now on.
        unsafe {
            segments[0].Segment.Limit = u32::MAX;
            segments[0].Segment.Anonymous.Attributes |= 1 << 15;
            segments[1].Segment.Base = stack - 0x8000;
        }
        partition.set_registers(index, &names, &segments).unwrap();
        // All but the first wait for a start that nobody sends here.
        let awake = WHV_REGISTER_VALUE { Reg64: 0 };
        partition.set_registers(index, &[WHvRegisterInternalActivityState], &[awake]).unwrap();
        vcpu.unwrap()
    });
    let vcpus = vcpus.collect();
    Some(Guest { vcpus, mapper, mem, ports, partition, _turn: turn })
}

impl Guest {
    /// Run all processors until each has written to a port `writes` times.
    fn run(&mut self, writes: usize) -> Vec<(u64, usize, u64)> {
        let wanted = writes * self.vcpus.len();
        let started = Instant::now();
        let ports = &*self.ports;
        std::thread::scope(|scope| {
            let cancellers: Vec<_> = self.vcpus.iter().map(WhpVcpu::canceller).collect();
            for vcpu in &mut self.vcpus {
                scope.spawn(move || {
                    while ports.seen().len() < wanted && started.elapsed() < Duration::from_secs(20) {
                        match vcpu.run() {
                            WhpExit::Handled | WhpExit::Cancelled => {}
                            // Also said by the count.
                            other => return eprintln!("{other:?}"),
                        }
                    }
                });
            }
            while ports.seen().len() < wanted && started.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(1));
            }
            let done = ports.seen().len();
            while started.elapsed() < Duration::from_secs(20) {
                cancellers.iter().for_each(|canceller| canceller.cancel().unwrap());
                std::thread::sleep(Duration::from_millis(5));
                if done >= wanted {
                    break;
                }
            }
        });
        let seen = ports.seen();
        assert_eq!(seen.len(), wanted, "{seen:x?}");
        seen
    }

    fn there(&self) -> Vec<Range<u64>> {
        self.partition.mappings.lock().mapped[0].there()
    }
}

fn load(address: u64) -> Vec<u8> {
    let mut code = vec![0x67, 0x66, 0xa1]; // mov eax, [address]
    code.extend((address as u32).to_le_bytes());
    code.extend([0x66, 0xe7, 0x10]); // out 0x10, eax
    code
}

fn store(address: u64, value: u32) -> Vec<u8> {
    let mut code = vec![0x67, 0x66, 0xc7, 0x05]; // mov dword [address], value
    code.extend((address as u32).to_le_bytes());
    code.extend(value.to_le_bytes());
    code
}

const STAY: [u8; 2] = [0xeb, 0xfe];

/// Whether something of the PC's is behind this page.
fn is_resident(mem: &GuestMemory, gpa: u64) -> bool {
    use windows_sys::Win32::System::ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let page = mem.host_ptr().wrapping_add(gpa as usize);
    let mut info = PSAPI_WORKING_SET_EX_INFORMATION { VirtualAddress: page.cast(), ..Default::default() };
    // SAFETY: one entry of the size said. Its first bit says whether the page is there.
    unsafe {
        let size = size_of_val(&info) as u32;
        assert_ne!(K32QueryWorkingSetEx(GetCurrentProcess(), (&raw mut info).cast(), size), 0);
        info.VirtualAttributes.Flags & 1 != 0
    }
}

#[test]
fn a_guest_gets_a_piece_of_its_ram_when_it_first_gets_there() {
    const FIRST: u64 = 5 * MIB;
    const SECOND: u64 = 9 * MIB + 0x10;
    let code =
        [load(FIRST), load(FIRST + 4), store(SECOND, 0x5566_7788), load(SECOND), STAY.to_vec()].concat();
    let Some(mut guest) = guest(1, &code, 16 * MIB, 0x8000) else { return };
    guest.mem.write_u32_le(FIRST, 0x1122_3344).unwrap();
    assert_eq!(guest.there(), []);
    let spare = has_ram_to_spare();
    let seen: Vec<_> = guest.run(3).iter().map(|(_, _, value)| *value).collect();
    // What we had put there, nothing where nobody had, and its own.
    assert_eq!(seen, [0x1122_3344, 0, 0x5566_7788]);
    assert_eq!(guest.mem.read_u32_le(SECOND), Some(0x5566_7788));
    assert_eq!(guest.there(), [0..2 * MIB, 4 * MIB..6 * MIB, 8 * MIB..10 * MIB]);
    // The whole piece at once, and nothing of the others.
    if spare {
        assert!([4 * MIB, 6 * MIB - 4096, 8 * MIB].iter().all(|gpa| is_resident(&guest.mem, *gpa)));
    }
    assert!([2 * MIB, 6 * MIB, 10 * MIB].iter().all(|gpa| !is_resident(&guest.mem, *gpa)));
    // It is one mapping still, whatever the guest has of it.
    assert_eq!(guest.mapper.map(guest.mem.host_ptr(), 2 * MIB, 4096, true), Err(VmmError::Exists));
    guest.mapper.unmap(0, 16 * MIB as usize).unwrap();
}

#[test]
fn ram_ends_where_it_ends_also_in_the_middle_of_a_piece() {
    const END: u64 = 5 * MIB;
    let code = [store(END - 4, 7), load(END - 4), load(END), STAY.to_vec()].concat();
    let Some(mut guest) = guest(1, &code, END, 0x8000) else { return };
    let seen: Vec<_> = guest.run(2).iter().map(|(_, _, value)| *value).collect();
    assert_eq!(seen, [7, 0xffff_ffff]);
    assert_eq!(guest.there(), [0..2 * MIB, 4 * MIB..END]);
}

#[test]
fn an_interrupt_finds_its_stack_where_the_guest_has_not_been() {
    // pop ax, which is where it was interrupted; out 0x10, ax; and there it stays
    const TELL: [u8; 5] = [0x58, 0xe7, 0x10, 0xeb, 0xfe];
    const STACK_END: u64 = 8 * MIB;
    const INTERRUPTS_ON: u64 = 0x202;
    // By an instruction, and from outside.
    let by_itself = [0xcd, VECTOR as u8]; // int
    for (code, from) in [(by_itself, CODE + 2), (STAY, CODE)] {
        let Some(mut guest) = guest(1, &code, 16 * MIB, STACK_END) else { return };
        guest.mem.write_bytes(HANDLER, &TELL).unwrap();
        guest.mem.write_u32_le(VECTOR * 4, HANDLER as u32).unwrap();
        if code == STAY {
            const IS_PENDING: u64 = 1;
            let names = [WHvX64RegisterRflags, WHvRegisterPendingInterruption];
            let values = [INTERRUPTS_ON, IS_PENDING | VECTOR << 16].map(|n| WHV_REGISTER_VALUE { Reg64: n });
            guest.partition.set_registers(0, &names, &values).unwrap();
        }
        assert_eq!(guest.run(1), [(0, 2, from)]);
        assert_eq!(guest.there(), [0..2 * MIB, 6 * MIB..8 * MIB]);
    }
}

#[test]
fn processors_that_get_to_a_piece_together_both_go_on() {
    const PIECES: u64 = 64;
    let mut code = vec![0x66, 0xbb]; // mov ebx, the second piece
    code.extend((PIECE as u32).to_le_bytes());
    code.extend([0xf0, 0x67, 0x66, 0xff, 0x03]); // next: lock inc dword [ebx]
    code.extend([0xf3, 0x90]); // wait: pause
    code.extend([0x67, 0x66, 0x83, 0x3b, 0x02]); // cmp dword [ebx], 2
    code.extend([0x72, -9i8 as u8]); // jb wait
    code.extend([0x66, 0x81, 0xc3]); // add ebx, a piece
    code.extend((PIECE as u32).to_le_bytes());
    code.extend([0x66, 0x81, 0xfb]); // cmp ebx, the end
    code.extend(((PIECES * PIECE) as u32).to_le_bytes());
    code.extend([0x72, -30i8 as u8]); // jb next
    code.extend([0xe6, 0x10]); // out 0x10, al
    code.extend(STAY);
    let Some(mut guest) = guest(2, &code, PIECES * PIECE, 0x8000) else { return };
    guest.run(1);
    assert!((1..PIECES).all(|piece| guest.mem.read_u32_le(piece * PIECE) == Some(2)));
    assert_eq!(guest.partition.mappings.given(), PIECES);
}

#[test]
fn an_access_is_repeated_only_for_a_piece_that_came_meanwhile() {
    let Some(mut guest) = guest(1, &[&[0xe6, 0x10][..], &STAY].concat(), 4 * MIB, 0x8000) else { return };
    guest.run(1);
    let (partition, mappings) = (&*guest.partition, &guest.partition.mappings);
    let given = mappings.given();
    assert_eq!(given, 1);
    // It was there before the processor ran, so it left for something else.
    assert_eq!(mappings.access(partition, CODE, given), Access::ToDo);
    assert_eq!(mappings.access(partition, CODE, given - 1), Access::Again);
    assert_eq!(mappings.access(partition, 4 * MIB, given - 1), Access::ToDo);
    assert_eq!(mappings.access(partition, 2 * MIB, given), Access::Again);
    assert_eq!(mappings.given(), given + 1);
    assert_eq!(mappings.give_all(partition), Ok(()));
}

#[test]
fn pieces_begin_at_multiples_of_their_size() {
    let ram = |pieces: [bool; 3]| Mapping {
        ipa: MIB,
        size: 4 * MIB,
        host: 0,
        writable: true,
        pieces: Some(pieces.to_vec()),
        _owner: None,
    };
    let of_all = ram([true; 3]);
    let pieces = [0, 1, 2].map(|index| of_all.piece(index));
    assert_eq!(pieces, [MIB..2 * MIB, 2 * MIB..4 * MIB, 4 * MIB..5 * MIB]);
    assert_eq!(of_all.there(), std::slice::from_ref(&(MIB..5 * MIB)));
    assert_eq!(ram([true, false, true]).there(), [MIB..2 * MIB, 4 * MIB..5 * MIB]);
    assert_eq!(ram([false; 3]).there(), []);
}

#[test]
fn nothing_else_gets_a_place_in_ram_where_the_guest_has_not_been() {
    const END: u64 = 5 * MIB;
    let Some(guest) = guest(1, &STAY, END, 0x8000) else { return };
    let (partition, mappings) = (&guest.partition, &guest.partition.mappings);
    let bar = Arc::new(GuestMemory::new_shm(0, MIB as usize).unwrap());
    let reserve = |at, size| WhpReservation::new(Arc::clone(partition), at, size);
    // SAFETY: `bar` owns the pages it is passed along with.
    let map = |at| unsafe {
        guest.mapper.map_shared_slice(bar.host_ptr(), at, MIB as usize, true, Arc::clone(&bar) as _)
    };
    // In a whole piece, in the short one at the end, and over the end.
    for (at, size) in [(2 * MIB, MIB), (2 * MIB, 2 * MIB), (4 * MIB, MIB), (4 * MIB, 2 * MIB)] {
        assert_eq!(reserve(at, size).err(), Some(VmmError::Exists), "0x{size:x} at 0x{at:x}");
        assert_eq!(map(at), Err(VmmError::Exists));
    }
    assert_eq!(guest.there(), []);
    // What follows the RAM stays another's when the guest gets the piece before it, also for more RAM.
    let _kept = reserve(END, MIB).unwrap();
    assert_eq!(mappings.access(partition, END - 4, 0), Access::Again);
    assert_eq!(guest.there(), std::slice::from_ref(&(4 * MIB..END)));
    assert_eq!(mappings.access(partition, END, 0), Access::ToDo);
    assert_eq!(map(END), Err(VmmError::Exists));
    let more = Arc::new(GuestMemory::new_shm(END, 4 * MIB as usize).unwrap());
    assert_eq!(guest.mapper.map_guest_memory(&more), Err(VmmError::Exists));
    assert_eq!(mappings.access(partition, END + 2 * MIB, 0), Access::ToDo);
}

#[test]
fn the_last_piece_of_ram_leaves_what_a_device_has_after_it() {
    const END: u64 = 5 * MIB;
    let code = [load(END - 4), load(END), STAY.to_vec()].concat();
    let Some(mut guest) = guest(1, &code, END, 0x8000) else { return };
    let bar = Arc::new(GuestMemory::new_shm(0, MIB as usize).unwrap());
    // SAFETY: `bar` owns the pages it is passed along with.
    unsafe {
        guest
            .mapper
            .map_shared_slice(bar.host_ptr(), END, MIB as usize, true, Arc::clone(&bar) as _)
            .unwrap();
    }
    guest.mem.write_u32_le(END - 4, 7).unwrap();
    bar.write_u32_le(0, 9).unwrap();
    let seen: Vec<_> = guest.run(2).iter().map(|(_, _, value)| *value).collect();
    assert_eq!(seen, [7, 9]);
}

#[test]
fn a_guest_can_be_given_all_that_is_missing() {
    const FIRST: u64 = 5 * MIB;
    const SECOND: u64 = 9 * MIB;
    let code = [load(FIRST), store(SECOND, 7), load(SECOND), STAY.to_vec()].concat();
    let Some(mut guest) = guest(1, &code, 11 * MIB, 0x8000) else { return };
    let (partition, mappings) = (&*guest.partition, &guest.partition.mappings);
    assert_eq!(mappings.access(partition, FIRST, 0), Access::Again);
    assert_eq!(mappings.give_all(partition), Ok(()));
    assert_eq!(mappings.give_all(partition), Ok(()));
    assert_eq!(guest.there(), std::slice::from_ref(&(0..11 * MIB)));
    assert!([0, 2 * MIB, 8 * MIB].iter().all(|gpa| !is_resident(&guest.mem, *gpa)));
    let seen: Vec<_> = guest.run(2).iter().map(|(_, _, value)| *value).collect();
    assert_eq!(seen, [0, 7]);
    guest.mapper.unmap(0, 11 * MIB as usize).unwrap();
}

/// Windows maps nothing that doesn't begin with a page.
fn have_ram_refused(guest: &Guest, refused: bool) {
    let host = &mut guest.partition.mappings.lock().mapped[0].host;
    *host = if refused { *host + 1 } else { *host - 1 };
}

#[test]
fn a_guest_waits_for_ram_that_windows_refuses_and_goes_on_with_it() {
    const PLACE: u64 = 5 * MIB;
    let Some(mut guest) = guest(1, &[load(PLACE), STAY.to_vec()].concat(), 16 * MIB, 0x8000) else { return };
    guest.mem.write_u32_le(PLACE, 7).unwrap();
    assert_eq!(guest.partition.mappings.access(&guest.partition, CODE, 0), Access::Again);
    have_ram_refused(&guest, true);
    for _ in 0..20 {
        // Each time it could be paused or ended.
        assert_eq!(guest.vcpus[0].run(), WhpExit::Handled);
    }
    assert!(guest.ports.seen().is_empty());
    assert!(guest.partition.mappings.give_all(&guest.partition).is_err());
    assert_eq!(guest.there(), std::slice::from_ref(&(0..2 * MIB)));
    have_ram_refused(&guest, false);
    assert_eq!(guest.run(1), [(0, 4, 7)]);
}

#[test]
fn a_guest_that_never_gets_its_ram_ends() {
    let Some(mut guest) = guest(1, &STAY, 16 * MIB, 0x8000) else { return };
    have_ram_refused(&guest, true);
    let started = Instant::now();
    let end = loop {
        match guest.vcpus[0].run() {
            WhpExit::Handled => assert!(started.elapsed() < Duration::from_secs(60)),
            other => break other,
        }
    };
    have_ram_refused(&guest, false);
    assert!(matches!(&end, WhpExit::Fatal(why) if why.contains("can't have its RAM")), "{end:?}");
    assert!(started.elapsed() >= Duration::from_secs(9), "{:?}", started.elapsed());
}
