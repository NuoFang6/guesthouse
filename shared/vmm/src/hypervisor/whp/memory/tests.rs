// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Guest RAM that is given back while a guest runs. A PC without the hypervisor skips the live ones.

use std::sync::MutexGuard;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use super::super::tests::{CODE, Recorder, one_at_a_time, start_in_real_mode};
use super::super::vcpu::WhpVcpuCanceller;
use super::super::{WhpExit, WhpIrqChip, WhpVcpu};
use super::*;
use crate::mmio::MmioRouter;
use crate::pio::{PioDevice, PioRouterBuilder};

const MIB: u64 = 1 << 20;
/// Where the guest's data segment starts.
const DATA: u64 = 4 * MIB;

struct Guest {
    vcpu: WhpVcpu,
    mapper: WhpStage2Mapper,
    mem: Arc<GuestMemory>,
    ports: Arc<Recorder>,
    /// Last, so the VM is gone before the next test's turn.
    _turn: MutexGuard<'static, ()>,
}

/// One processor that starts `code` in real mode, with a recorder at ports 0x10 to 0x13.
fn guest(code: &[u8], ram: u64) -> Option<Guest> {
    if let Err(err) = WhpPartition::available() {
        eprintln!("skipped: {err}");
        return None;
    }
    let turn = one_at_a_time();
    let partition = Arc::new(WhpPartition::new(1).unwrap());
    let mem = Arc::new(GuestMemory::new_shm(0, ram as usize).unwrap());
    mem.write_bytes(CODE, code).unwrap();
    let mapper = WhpStage2Mapper::new(Arc::clone(&partition));
    mapper.map_guest_memory(&mem).unwrap();
    let ports = Arc::new(Recorder::default());
    let mut pio = PioRouterBuilder::new();
    pio.register(0x10, 4, Arc::clone(&ports) as Arc<dyn PioDevice>);
    let irq = Arc::new(WhpIrqChip::new(Arc::clone(&partition)));
    let mmio = Arc::new(MmioRouter::builder().build().unwrap());
    let pio = Arc::new(pio.build().unwrap());
    let vcpu = WhpVcpu::new(Arc::clone(&partition), 0, irq, Arc::clone(&mem), pio, mmio).unwrap();
    start_in_real_mode(&partition, 0, DATA).unwrap();
    Some(Guest { vcpu, mapper, mem, ports, _turn: turn })
}

/// Stops the guest when it is dropped, also by a failed test.
struct Stop<'a> {
    over: &'a AtomicBool,
    canceller: WhpVcpuCanceller,
}

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.over.store(true, Ordering::SeqCst);
        let _ = self.canceller.cancel();
    }
}

impl Guest {
    /// Run it while `meanwhile` does its work, and stop it then.
    fn run_during(&mut self, meanwhile: impl FnOnce(&GuestMemory) + Send) {
        let over = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let mem = &*self.mem;
            let stop = Stop { over: &over, canceller: self.vcpu.canceller() };
            let worker = scope.spawn(move || {
                let _stop = stop;
                meanwhile(mem);
            });
            while !over.load(Ordering::SeqCst) {
                match self.vcpu.run() {
                    WhpExit::Handled | WhpExit::Cancelled => {}
                    other => panic!("{other:?}"),
                }
            }
            worker.join().unwrap();
        });
    }
}

#[test]
fn a_guest_uses_ram_again_that_was_given_back() {
    #[rustfmt::skip]
    let code = [
        0x66, 0xa1, 0x00, 0x00,                               // mov eax, [0]
        0x66, 0xe7, 0x10,                                     // out 0x10, eax
        0x66, 0xc7, 0x06, 0x00, 0x00, 0x78, 0x56, 0x34, 0x12, // mov dword [0], 0x12345678
        0x66, 0xa1, 0x00, 0x00,                               // mov eax, [0]
        0x66, 0xe7, 0x10,                                     // out 0x10, eax
        0xeb, 0xfe,                                           // jmp $
    ];
    const BEFORE: u32 = 0x1122_3344;
    let Some(mut guest) = guest(&code, 16 * MIB) else { return };
    for gpa in [DATA - 4, DATA, DATA + 2 * MIB] {
        guest.mem.write_u32_le(gpa, BEFORE).unwrap();
    }
    assert_eq!(guest.mem.discard_range(DATA, 2 * MIB as usize), Some(2 * MIB as usize));
    let ports = Arc::clone(&guest.ports);
    guest.run_during(|_| {
        let since = Instant::now();
        while ports.seen().len() < 2 && since.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    let seen = guest.ports.seen();
    assert_eq!(seen.len(), 2, "{seen:x?}");
    // Windows doesn't promise which.
    assert!([0, u64::from(BEFORE)].contains(&seen[0].2), "{seen:x?}");
    assert_eq!(seen[1], (0, 4, 0x1234_5678));
    // Both sides are on the same page, and those beside it are as they were.
    assert_eq!(guest.mem.read_u32_le(DATA), Some(0x1234_5678));
    assert_eq!([DATA - 4, DATA + 2 * MIB].map(|gpa| guest.mem.read_u32_le(gpa)), [Some(BEFORE); 2]);
    // It is one mapping still, for who takes all of it away.
    guest.mapper.unmap(0, 16 * MIB as usize).unwrap();
}

#[test]
fn a_guest_never_sees_a_hole_where_its_ram_is_being_given_back() {
    #[rustfmt::skip]
    let code = [
        0x66, 0xa1, 0x00, 0x00,       // mov eax, [0]
        0x66, 0x83, 0xf8, 0xff,       // cmp eax, -1    what is read where nothing is
        0x74, 0x07,                   // je hole
        0x66, 0xff, 0x06, 0x04, 0x00, // inc dword [4]
        0xeb, 0xef,                   // jmp to the start
        0xe6, 0x10,                   // hole: out 0x10, al
        0xeb, 0xfe,                   // jmp $
    ];
    let Some(mut guest) = guest(&code, 16 * MIB) else { return };
    guest.run_during(|mem| {
        for _ in 0..300 {
            assert_eq!(mem.discard_range(DATA, 4 * MIB as usize), Some(4 * MIB as usize));
        }
    });
    assert!(guest.ports.seen().is_empty());
    assert_eq!(guest.mapper.partition.mappings.taken(), 600);
    let before = guest.mem.read_u32_le(DATA + 4);
    guest.run_during(|_| std::thread::sleep(Duration::from_millis(50)));
    assert_ne!(guest.mem.read_u32_le(DATA + 4), before, "it doesn't run any more");
}

#[test]
fn an_access_is_repeated_only_for_ram_that_was_taken_meanwhile() {
    let mappings = Mappings::default();
    let entry = |ipa, writable| Mapping { ipa, size: 0x1000, host: 0x1000, writable, _owner: None };
    mappings.lock().extend([entry(0, true), entry(0x1000, false)]);
    let all = |taken| [0xfff, 0x1000, 0x2000].map(|gpa| mappings.access(gpa, taken));
    assert_eq!(all(0), [Access::ToDo; 3]);
    mappings.taken.store(2, Ordering::SeqCst);
    // It began to run before that, or in the middle of it.
    for taken in [0, 1] {
        assert_eq!(all(taken), [Access::Again, Access::ToDo, Access::ToDo]);
    }
    assert_eq!(all(2), [Access::ToDo; 3]);
    mappings.lost.store(true, Ordering::SeqCst);
    assert_eq!(all(2), [Access::Lost, Access::ToDo, Access::ToDo]);
}

/// Prints what each step costs by the size of the piece, and what the PC has of it.
#[test]
#[ignore = "takes 1 GiB, and says something only on a quiet PC"]
fn what_giving_back_a_gib_costs() {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    /// What the PC has left, and what this process takes, in MiB.
    fn memory() -> [i64; 2] {
        let mut status =
            MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        let mut own = PROCESS_MEMORY_COUNTERS::default();
        // SAFETY: two structures of the sizes said.
        unsafe {
            assert_ne!(GlobalMemoryStatusEx(&raw mut status), 0);
            let size = size_of_val(&own) as u32;
            assert_ne!(K32GetProcessMemoryInfo(GetCurrentProcess(), &raw mut own, size), 0);
        }
        [status.ullAvailPhys, own.WorkingSetSize as u64].map(|bytes| (bytes / MIB) as i64)
    }
    const RAM: u64 = 1024 * MIB;
    const ROUNDS: u32 = 5;
    let Some(guest) = guest(&[0xf4], RAM) else { return };
    let use_all = || {
        for gpa in (0..RAM).step_by(4096) {
            guest.mem.write_u32_le(gpa, 1).unwrap();
        }
    };
    let partition = &guest.mapper.partition;
    let (api, handle) = (partition.api, partition.handle);
    for piece in [2, 8, 32, 64, 256].map(|mib| mib * MIB) {
        let (mut changes, mut took) = ([0; 2], [Duration::ZERO; 4]);
        for _ in 0..ROUNDS {
            let start = Instant::now();
            use_all();
            took[0] += start.elapsed();
            let before = memory();
            for gpa in (0..RAM).step_by(piece as usize) {
                let host = guest.mem.host_ptr().wrapping_add(gpa as usize);
                let mut step = |at: usize, run: &dyn Fn()| {
                    let start = Instant::now();
                    run();
                    took[at] += start.elapsed();
                };
                // SAFETY: what `without_guest` does, with nobody else about.
                unsafe {
                    step(1, &|| assert_eq!((api.WHvUnmapGpaRange)(handle, gpa, piece), 0));
                    step(2, &|| crate::os::discard_guest_ram(host, piece as usize).unwrap());
                    step(3, &|| {
                        assert_eq!((api.WHvMapGpaRange)(handle, host.cast(), gpa, piece, RAM_FLAGS), 0);
                    });
                }
            }
            for (change, (after, before)) in changes.iter_mut().zip(memory().into_iter().zip(before)) {
                *change += after - before;
            }
        }
        let [used, unmap, discard, map] = took.map(|time| time / ROUNDS);
        let [available, own] = changes.map(|change| change / i64::from(ROUNDS));
        eprintln!(
            "by {} MiB: unmap {unmap:.1?}, discard {discard:.1?}, map {map:.1?}, using all of it {used:.1?}. \
             The PC has {available:+} MiB, this process {own:+} MiB",
            piece / MIB
        );
    }
}
