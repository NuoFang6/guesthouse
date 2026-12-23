// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A guest that sets the timer chip to a thousand interrupts a second and counts them.

use std::time::Instant;

use super::super::tests::{Vm, start_in_real_mode, vm};
use super::super::{WhpResetCause, WhpVcpuManager};
use super::*;
use crate::arch::x86_64::PitTick;
use crate::hypervisor::VmClock;
use crate::pio::{PioDevice, PioRouterBuilder};

const APIC: u64 = 0xfee0_0000;
const SOON: Duration = Duration::from_secs(10);
const A_WHILE: Duration = Duration::from_millis(300);
const NOTHING: PitTick = PitTick { interrupt: false, wait: None };

#[rustfmt::skip]
const CODE: [u8; 47] = [
    0x66, 0xc7, 0x06, 0xf0, 0x00, 0xff, 0x01, 0x00, 0x00,       // mov dword [0xf0], 0x1ff  local APIC on
    0x26, 0x66, 0xc7, 0x06, 0x00, 0x00, 0x14, 0x00, 0x00, 0x00, // mov dword es:[0], 0x14  I/O APIC pin 2
    0x26, 0x66, 0xc7, 0x06, 0x10, 0x00, 0x40, 0x00, 0x00, 0x00, // mov dword es:[0x10], 0x40  edge, vector 0x40
    0xb0, 0x34, 0xe6, 0x43,                                     // out 0x43, 0x34  channel 0, periodic
    0xb0, 0xa9, 0xe6, 0x40,                                     // out 0x40, 0xa9  1193, so 1000 a second
    0xb0, 0x04, 0xe6, 0x40,                                     // out 0x40, 0x04
    0xfb,                                                       // sti
    0xe6, 0x10,                                                 // out 0x10, al
    0xf4,                                                       // hlt
    0xeb, 0xfd,                                                 // jmp back to hlt
];
#[rustfmt::skip]
const HANDLER: [u8; 12] = [
    0xe6, 0x11,                                           // out 0x11, al
    0x66, 0xc7, 0x06, 0xb0, 0x00, 0x00, 0x00, 0x00, 0x00, // mov dword [0xb0], 0  done with it
    0xcf,                                                 // iret
];

struct Guest {
    cpus: WhpVcpuManager,
    pit: WhpPit,
    vm: Vm,
}

fn guest() -> Option<Guest> {
    let vm = vm(1, &CODE)?;
    vm.mem.write_bytes(0x1100, &HANDLER).unwrap();
    vm.mem.write_u32_le(0x40 * 4, 0x1100).unwrap();
    let pit = WhpPit::new(&vm.partition, &vm.irq).unwrap();
    let mut pio = PioRouterBuilder::new();
    pio.register(0x10, 4, Arc::clone(&vm.ports) as Arc<dyn PioDevice>);
    pio.register(0x40, 4, Arc::new(pit.ports().pit_device()));
    let cpus = WhpVcpuManager::new(
        Arc::clone(&vm.partition),
        Arc::clone(&vm.irq),
        Arc::clone(&vm.mem),
        Arc::new(pio.build().unwrap()),
        Arc::clone(&vm.mmio),
        Box::new(|index, partition| start_in_real_mode(partition, index, APIC)),
    );
    Some(Guest { cpus: cpus.unwrap(), pit, vm })
}

impl Guest {
    fn starts(&self) -> usize {
        self.vm.ports.seen().iter().filter(|write| write.0 == 0).count()
    }

    fn ticks(&self) -> u64 {
        self.vm.ports.seen().iter().filter(|write| write.0 == 1).count() as u64
    }

    fn wait_for_ticks(&self, more: u64) {
        let (deadline, wanted) = (Instant::now() + SOON, self.ticks() + more);
        while self.ticks() < wanted {
            assert!(Instant::now() < deadline, "{} ticks came, not {wanted}", self.ticks());
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Whether the ticks since `then` are those of the guest's time since then.
    fn check_rate(&self, then: (u64, u64)) {
        let (ticks, ms) = (self.ticks() - then.0, (self.time() - then.1) / 1_000_000);
        // A busy PC can lose some. It never gives more than the few that are made up for.
        assert!((ms / 2..=ms + 10).contains(&ticks), "{ticks} ticks in {ms} ms");
    }

    fn time(&self) -> u64 {
        self.cpus.clock().guest_time_ns()
    }
}

#[test]
fn a_guest_gets_the_ticks_it_asked_for_and_none_for_a_pause() {
    let Some(guest) = guest() else { return };
    let interrupt = guest.pit.ports().interrupt();
    assert_eq!(interrupt.poll(), NOTHING);
    guest.cpus.start();
    guest.wait_for_ticks(1);
    let then = (guest.ticks(), guest.time());
    thread::sleep(A_WHILE);
    guest.check_rate(then);

    guest.cpus.stop().unwrap();
    assert_eq!(interrupt.poll(), NOTHING, "the thread sleeps through a pause");
    let ticks = guest.ticks();
    thread::sleep(A_WHILE);
    assert_eq!(guest.ticks(), ticks);
    guest.cpus.cont().unwrap();
    guest.wait_for_ticks(1);
    guest.check_rate(then);

    // Masked, as the guest could do it.
    let io_apic = guest.vm.irq.io_apic();
    io_apic.write(0x00, 4, 0x14);
    io_apic.write(0x10, 4, 0x1_0040);
    assert_eq!(interrupt.poll(), NOTHING, "the thread sleeps while nobody listens");
}

#[test]
fn a_reset_ends_the_ticks_until_the_next_guest_sets_them() {
    let Some(guest) = guest() else { return };
    guest.cpus.start();
    guest.wait_for_ticks(5);
    for round in 1..=3 {
        guest.cpus.request_reset(WhpResetCause::Host);
        guest.cpus.wait_for_reset().unwrap();
        let reset = || {
            guest.pit.ports().reset();
            guest.vm.mmio.reset_all();
            assert_eq!(guest.pit.ports().interrupt().poll(), NOTHING);
            Ok(())
        };
        guest.cpus.perform_reset(SOON, reset).unwrap();
        guest.wait_for_ticks(5);
        assert_eq!(guest.starts(), 1 + round);
        let then = (guest.ticks(), guest.time());
        thread::sleep(Duration::from_millis(50));
        guest.check_rate(then);
    }
}
