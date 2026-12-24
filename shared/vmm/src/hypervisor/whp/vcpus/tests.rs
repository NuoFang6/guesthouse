// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use windows_sys::Win32::System::Hypervisor::WHvPartitionPropertyCodeInterruptClockFrequency;

use super::super::tests::{Vm, start_in_real_mode, vm};
use super::*;
use crate::pio::{PioDevice, PioRouterBuilder};

const APIC: u64 = 0xfee0_0000;
const SOON: Duration = Duration::from_secs(10);
/// Ports 0x20 to 0x23 of [`Hook`].
const HOOK: u8 = 0x20;

/// Calls back on a write, on the processor's thread.
struct Hook(Box<dyn Fn(u16) + Send + Sync>);

impl PioDevice for Hook {
    fn pio_read(&self, _offset: u16, _size: usize) -> u32 {
        0
    }

    fn pio_write(&self, offset: u16, _size: usize, _value: u32) {
        (self.0)(offset);
    }

    fn name(&self) -> &'static str {
        "hook"
    }
}

/// Starts the second processor at 0x2000 and goes on to `then`.
fn two_code(then: &[u8]) -> Vec<u8> {
    #[rustfmt::skip]
    let mut code = vec![
        0x66, 0xc7, 0x06, 0xf0, 0x00, 0xff, 0x01, 0x00, 0x00, // mov dword [0xf0], 0x1ff    local APIC on
        0x66, 0xc7, 0x06, 0x00, 0x03, 0x00, 0x45, 0x0c, 0x00, // mov dword [0x300], 0xc4500  INIT to the others
        0x66, 0xc7, 0x06, 0x00, 0x03, 0x02, 0x46, 0x0c, 0x00, // mov dword [0x300], 0xc4602  start them at 0x2000
    ];
    code.extend_from_slice(then);
    code
}

/// The first processor starts the second and goes on to `first`. The second runs `second`.
fn two(first: &[u8], second: &[u8]) -> Option<Vm> {
    let vm = vm(2, &two_code(first))?;
    vm.mem.write_bytes(0x2000, second).unwrap();
    Some(vm)
}

fn manager(vm: &Vm, hook: impl Fn(u16) + Send + Sync + 'static) -> WhpVcpuManager {
    let mut pio = PioRouterBuilder::new();
    pio.register(0x10, 4, Arc::clone(&vm.ports) as Arc<dyn PioDevice>);
    pio.register(u16::from(HOOK), 4, Arc::new(Hook(Box::new(hook))));
    WhpVcpuManager::new(
        Arc::clone(&vm.partition),
        Arc::clone(&vm.irq),
        Arc::clone(&vm.mem),
        Arc::new(pio.build().unwrap()),
        Arc::clone(&vm.mmio),
        None,
        // The others wait for the first to start them.
        Box::new(|index, partition| if index == 0 { start_in_real_mode(partition, 0, APIC) } else { Ok(()) }),
    )
    .unwrap()
}

/// How often a port was written to.
fn writes(vm: &Vm, port: u64) -> usize {
    vm.ports.seen().iter().filter(|write| write.0 == port).count()
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + SOON;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        thread::sleep(Duration::from_millis(1));
    }
}

const OUT_10_FOREVER: [u8; 4] = [0xe6, 0x10, 0xeb, 0xfc]; // out 0x10, al; jmp back
const OUT_11_FOREVER: [u8; 4] = [0xe6, 0x11, 0xeb, 0xfc];
const SPIN: [u8; 2] = [0xeb, 0xfe]; // jmp to itself
const HALT: [u8; 4] = [0xfa, 0xf4, 0xeb, 0xfd]; // cli; hlt; jmp back

#[test]
fn a_pause_holds_every_processor_and_the_guests_time() {
    let Some(vm) = two(&OUT_10_FOREVER, &OUT_11_FOREVER) else { return };
    let cpus = manager(&vm, |_| {});
    thread::sleep(Duration::from_millis(50));
    assert!(vm.ports.seen().is_empty(), "nothing runs before the start");
    assert!(!cpus.status().running);
    cpus.start();
    wait_until("both processors run", || writes(&vm, 0) > 10 && writes(&vm, 1) > 10);

    cpus.stop().unwrap();
    cpus.stop().unwrap();
    let (seen, time) = (vm.ports.seen().len(), cpus.clock().guest_time_ns());
    let offset = cpus.clock().clock_offset();
    thread::sleep(Duration::from_millis(100));
    assert_eq!((vm.ports.seen().len(), cpus.clock().guest_time_ns()), (seen, time));
    assert!(cpus.status().paused && !cpus.status().running);
    assert_eq!(cpus.status().online_vcpus, 2);

    cpus.cont().unwrap();
    let (on, tw) = (writes(&vm, 0), writes(&vm, 1));
    wait_until("both processors go on", || writes(&vm, 0) > on && writes(&vm, 1) > tw);
    assert!(cpus.clock().guest_time_ns() > time);
    assert!(cpus.clock().clock_offset() >= offset + 50_000_000, "the pause is no time for the guest");
    cpus.request_shutdown(ExitReason::PowerOff);
    cpus.request_shutdown(ExitReason::Quit);
    assert_eq!(cpus.wait(), ExitReason::PowerOff);
    assert_eq!(cpus.status().exit_reason.as_deref(), Some("poweroff"));
    assert_eq!(cpus.stop(), Err(VmmError::Busy));
}

#[test]
fn the_local_apics_timer_stands_still_in_a_pause() {
    const SET_TO: Duration = Duration::from_millis(400);
    #[rustfmt::skip]
    let mut code = vec![
        0x66, 0xc7, 0x06, 0xf0, 0x00, 0xff, 0x01, 0x00, 0x00, // mov dword [0xf0], 0x1ff   local APIC on
        0x66, 0xc7, 0x06, 0xe0, 0x03, 0x0b, 0x00, 0x00, 0x00, // mov dword [0x3e0], 0xb    divide by 1
        0x66, 0xc7, 0x06, 0x20, 0x03, 0x40, 0x00, 0x00, 0x00, // mov dword [0x320], 0x40   once, vector 0x40
        0x66, 0xc7, 0x06, 0x80, 0x03,                         // mov dword [0x380], ticks
    ];
    let ticks_at = 0x1000 + code.len() as u64;
    code.extend_from_slice(&[0, 0, 0, 0, 0xfb, 0xe6, 0x10, 0xf4, 0xeb, 0xfd]); // sti; out 0x10, al; hlt; jmp back
    let Some(vm) = vm(1, &code) else { return };
    let hertz = vm.partition.number(WHvPartitionPropertyCodeInterruptClockFrequency).unwrap();
    vm.mem.write_u32_le(ticks_at, (hertz * SET_TO.as_millis() as u64 / 1000) as u32).unwrap();
    vm.mem.write_bytes(0x1100, &[0xe6, 0x11, 0xcf]).unwrap(); // out 0x11, al; iret
    vm.mem.write_u32_le(0x40 * 4, 0x1100).unwrap();
    let cpus = manager(&vm, |_| {});
    // Measured from before it runs to after it has stopped, so a slow PC makes it longer and never shorter.
    let started = Instant::now();
    cpus.start();
    wait_until("the timer is set", || writes(&vm, 0) == 1);
    cpus.stop().unwrap();
    let ran = started.elapsed();
    thread::sleep(SET_TO);
    let on = Instant::now();
    cpus.cont().unwrap();
    wait_until("it goes off after all", || writes(&vm, 1) == 1);
    let took = ran + on.elapsed();
    assert!(took >= SET_TO * 95 / 100, "it went on counting in the pause: {took:?}");
}

#[test]
fn no_pause_is_missed() {
    // One processor is always on its way in or out, one never leaves by itself.
    let Some(vm) = two(&OUT_10_FOREVER, &SPIN) else { return };
    let cpus = manager(&vm, |_| {});
    cpus.start();
    for round in 0..500 {
        let asked = Instant::now();
        cpus.stop().unwrap_or_else(|err| panic!("pause {round}: {err}"));
        assert!(asked.elapsed() < Duration::from_secs(1), "a processor heard of pause {round} late");
        let seen = vm.ports.seen().len();
        cpus.cont().unwrap();
        wait_until("it goes on", || vm.ports.seen().len() > seen);
    }
}

#[test]
fn a_halted_vm_pauses_and_ends() {
    let Some(vm) = two(&HALT, &HALT) else { return };
    let cpus = manager(&vm, |_| {});
    cpus.start();
    thread::sleep(Duration::from_millis(50));
    cpus.stop().unwrap();
    let time = cpus.clock().guest_time_ns();
    cpus.cont().unwrap();
    assert!(cpus.status().running);
    wait_until("its time goes on", || cpus.clock().guest_time_ns() > time);
    cpus.stop().unwrap();
    // It is over, and no longer paused, for a caller who asks what became of it.
    cpus.request_shutdown(ExitReason::Quit);
    assert!(!cpus.status().paused && !cpus.status().running);
    assert_eq!(cpus.stop(), Err(VmmError::Busy));
    assert_eq!(cpus.cont(), Ok(()));
    assert_eq!(cpus.wait(), ExitReason::Quit);
    assert_eq!(cpus.status().online_vcpus, 0);
}

#[test]
fn everyone_who_waits_gets_the_reason() {
    let Some(vm) = two(&SPIN, &SPIN) else { return };
    let cpus = manager(&vm, |_| {});
    cpus.start();
    thread::scope(|scope| {
        let waiting = [scope.spawn(|| cpus.wait()), scope.spawn(|| cpus.wait())];
        thread::sleep(Duration::from_millis(50));
        let early = waiting.iter().filter(|thread| thread.is_finished()).count();
        cpus.request_shutdown(ExitReason::PowerOff);
        assert_eq!(early, 0, "it was still running");
        for thread in waiting {
            assert_eq!(thread.join().unwrap(), ExitReason::PowerOff);
        }
    });
}

/// Runs the resets of a VM the way a machine does, and hands out each cause. Dropping it ends the VM, so
/// that nothing of it is left for the next test to run into.
struct Resets {
    causes: Receiver<WhpResetCause>,
    cpus: Arc<WhpVcpuManager>,
    thread: Option<JoinHandle<()>>,
}

impl Resets {
    fn of(cpus: &Arc<WhpVcpuManager>) -> Self {
        let (sender, causes) = channel();
        let thread = thread::spawn({
            let cpus = Arc::clone(cpus);
            move || {
                while let Some(cause) = cpus.wait_for_reset() {
                    let result = cpus.perform_reset(SOON, || Ok(()));
                    let _ = sender.send(cause);
                    if let Err(err) = result {
                        cpus.request_shutdown(ExitReason::Fatal(err.to_string()));
                    }
                }
            }
        });
        Self { causes, cpus: Arc::clone(cpus), thread: Some(thread) }
    }

    fn next(&self) -> WhpResetCause {
        let cause = self.causes.recv_timeout(SOON).unwrap();
        assert_eq!(self.cpus.status().exit_reason, None);
        cause
    }
}

impl Drop for Resets {
    fn drop(&mut self) {
        self.cpus.request_shutdown(ExitReason::Quit);
        let _ = self.thread.take().unwrap().join();
    }
}

#[test]
fn a_guest_resets_itself_by_a_port_and_by_a_triple_fault() {
    #[rustfmt::skip]
    let code = [
        0x2e, 0xfe, 0x06, 0x00, 0x30,       // inc byte cs:[0x3000]
        0x2e, 0x80, 0x3e, 0x00, 0x30, 0x02, // cmp byte cs:[0x3000], 2
        0x72, 0x04,                         // jb port
        0x74, 0x06,                         // je fault
        0xeb, 0x0f,                         // jmp done
        0xe6, HOOK, 0xeb, 0xfe,             // port: out HOOK, al; jmp to itself
        0x90,
        0x2e, 0x0f, 0x01, 0x1e, 0x10, 0x30, // fault: lidt cs:[0x3010], which is empty
        0xcc,                               // int3
        0x90, 0x90, 0x90,
        0xe6, 0x10, 0xeb, 0xfe,             // done: out 0x10, al; jmp to itself
    ];
    let Some(vm) = two(&code, &OUT_11_FOREVER) else { return };
    let remote = Arc::new(OnceLock::<WhpVcpuRemote>::new());
    let ask = Arc::clone(&remote);
    let cpus = Arc::new(manager(&vm, move |_| ask.get().unwrap().request_reset(WhpResetCause::GuestPort)));
    let _ = remote.set(cpus.remote());
    let resets = Resets::of(&cpus);
    cpus.start();
    assert_eq!(resets.next(), WhpResetCause::GuestPort);
    match resets.next() {
        WhpResetCause::TripleFault(detail) => assert!(detail.contains("triple fault"), "{detail}"),
        other => panic!("{other:?}"),
    }
    wait_until("the third start gets through", || writes(&vm, 0) == 1);
    let second = writes(&vm, 1);
    wait_until("the second processor was started again", || writes(&vm, 1) > second);
}

#[test]
fn a_reset_leaves_the_second_processor_waiting() {
    #[rustfmt::skip]
    let mut code = vec![
        0x2e, 0xfe, 0x06, 0x00, 0x30,       // inc byte cs:[0x3000]
        0x2e, 0x80, 0x3e, 0x00, 0x30, 0x02, // cmp byte cs:[0x3000], 2
        0x74, 27,                           // je past the start of the other
    ];
    let start_the_other = two_code(&OUT_10_FOREVER);
    assert_eq!(start_the_other.len(), 27 + OUT_10_FOREVER.len());
    code.extend_from_slice(&start_the_other);
    let Some(vm) = vm(2, &code) else { return };
    vm.mem.write_bytes(0x2000, &OUT_11_FOREVER).unwrap();
    let cpus = manager(&vm, |_| {});
    cpus.start();
    wait_until("both processors run", || writes(&vm, 0) > 0 && writes(&vm, 1) > 0);
    cpus.request_reset(WhpResetCause::Host);
    assert_eq!(cpus.wait_for_reset(), Some(WhpResetCause::Host));
    let mut seen = (0, 0);
    let devices = || {
        seen = (writes(&vm, 0), writes(&vm, 1));
        thread::sleep(Duration::from_millis(50));
        assert_eq!((writes(&vm, 0), writes(&vm, 1)), seen, "nothing runs while the devices are reset");
        // Someone may pause it meanwhile, and think better of it.
        cpus.stop().unwrap();
        cpus.cont().unwrap();
        Ok(())
    };
    cpus.perform_reset(SOON, devices).unwrap();
    wait_until("the first runs again", || writes(&vm, 0) > seen.0 + 100);
    assert_eq!(writes(&vm, 1), seen.1, "nobody has started the second");
}

#[test]
fn a_halted_vm_is_reset() {
    let code = [0xe6, 0x12, 0xfa, 0xf4, 0xeb, 0xfd]; // out 0x12, al; cli; hlt; jmp back
    let Some(vm) = two(&code, &HALT) else { return };
    let cpus = Arc::new(manager(&vm, |_| {}));
    let resets = Resets::of(&cpus);
    cpus.start();
    for starts in 1..4 {
        wait_until("it starts", || writes(&vm, 2) == starts);
        thread::sleep(Duration::from_millis(20));
        cpus.request_reset(WhpResetCause::Host);
        resets.next();
    }
}

#[test]
fn the_end_wins_over_a_reset() {
    let Some(vm) = two(&OUT_10_FOREVER, &SPIN) else { return };
    let cpus = manager(&vm, |_| {});
    cpus.start();
    cpus.request_reset(WhpResetCause::Host);
    let devices = || {
        cpus.request_shutdown(ExitReason::PowerOff);
        wait_until("the threads are over", || cpus.status().online_vcpus == 0);
        Ok(())
    };
    assert_eq!(cpus.perform_reset(SOON, devices), Err(VmmError::Busy));
    assert_eq!(cpus.wait_for_reset(), None);
    assert_eq!(cpus.wait(), ExitReason::PowerOff);
}

#[test]
fn a_reset_waits_for_a_busy_device_as_long_as_it_is_told_to() {
    let Some(vm) = two(&[0xe6, HOOK, 0xeb, 0xfe], &SPIN) else { return };
    let (arrived, arrival) = channel();
    let cpus = manager(&vm, move |_| {
        let _ = arrived.send(());
        thread::sleep(Duration::from_millis(600));
    });
    cpus.start();
    arrival.recv_timeout(SOON).unwrap();
    cpus.request_reset(WhpResetCause::Host);
    let not_yet = || panic!("the device is still at it");
    let err = cpus.perform_reset(Duration::from_millis(50), not_yet).unwrap_err().to_string();
    assert!(err.contains("did not stop for a reset"), "{err}");
    cpus.perform_reset(SOON, || Ok(())).unwrap();
    arrival.recv_timeout(SOON).expect("it starts over");
}

#[test]
fn a_paused_vm_is_reset_and_stays_paused() {
    let code = [0xe6, 0x12, 0xe6, 0x10, 0xeb, 0xfc]; // out 0x12, al; out 0x10, al; jmp back to that
    let Some(vm) = two(&code, &SPIN) else { return };
    let cpus = Arc::new(manager(&vm, |_| {}));
    let resets = Resets::of(&cpus);
    let remote = cpus.remote();
    assert!(!remote.is_paused());
    cpus.start();
    wait_until("it runs", || writes(&vm, 0) > 0);
    assert!(!remote.is_paused());
    cpus.stop().unwrap();
    assert!(remote.is_paused());
    let seen = vm.ports.seen().len();
    cpus.request_reset(WhpResetCause::Host);
    assert_eq!(resets.next(), WhpResetCause::Host);
    let time = cpus.clock().guest_time_ns();
    thread::sleep(Duration::from_millis(50));
    assert_eq!(cpus.clock().guest_time_ns(), time, "its new time stands still too");
    assert_eq!(vm.ports.seen().len(), seen);
    assert_eq!(writes(&vm, 2), 1);
    assert!(remote.is_paused());
    cpus.cont().unwrap();
    assert!(!remote.is_paused());
    wait_until("it starts over", || writes(&vm, 2) == 2);
}

#[test]
fn a_processor_stuck_in_a_device_fails_the_pause_and_nothing_else() {
    let code = [0xe6, HOOK, 0xe6, 0x10, 0xeb, 0xfc]; // out HOOK, al; out 0x10, al; jmp back to that
    let Some(vm) = two(&code, &OUT_11_FOREVER) else { return };
    let (go, gate): (Sender<()>, Receiver<()>) = channel();
    let (arrived, arrival) = channel();
    let gate = Mutex::new(gate);
    let cpus = manager(&vm, move |_| {
        arrived.send(()).unwrap();
        gate.lock().unwrap().recv_timeout(SOON).unwrap();
    });
    cpus.start();
    arrival.recv_timeout(SOON).unwrap();
    let err = cpus.stop_within(Duration::from_millis(500)).unwrap_err().to_string();
    assert!(err.contains("[0]"), "{err}");
    assert!(cpus.status().running);
    let second = writes(&vm, 1);
    wait_until("the other processor goes on", || writes(&vm, 1) > second);
    go.send(()).unwrap();
    wait_until("so does the first", || writes(&vm, 0) > 0);
    cpus.stop().unwrap();
}

#[test]
fn a_device_that_panics_ends_the_vm() {
    let Some(vm) = two(&[0xe6, HOOK, 0xeb, 0xfe], &SPIN) else { return };
    let cpus = manager(&vm, |_| panic!("a test's panic, not a failure"));
    cpus.start();
    let reason = "the thread of processor 0 panicked: a test's panic, not a failure";
    assert_eq!(cpus.wait(), ExitReason::Fatal(reason.into()));
    assert_eq!(cpus.wait(), ExitReason::Fatal(reason.into()));
    assert_eq!(cpus.wait_for_reset(), None);
}

#[test]
fn a_processor_whose_thread_comes_late_is_paused_like_any_other() {
    // Started at once, a VM often is ahead of its threads.
    for _ in 0..20 {
        let Some(vm) = two(&OUT_10_FOREVER, &SPIN) else { return };
        let cpus = manager(&vm, |_| {});
        cpus.start();
        cpus.stop().unwrap();
        let seen = vm.ports.seen().len();
        thread::sleep(Duration::from_millis(20));
        assert_eq!(vm.ports.seen().len(), seen);
    }
}

#[test]
fn a_vm_that_never_starts_leaves_nothing_behind() {
    let Some(vm) = two(&OUT_10_FOREVER, &SPIN) else { return };
    let cpus = manager(&vm, |_| {});
    let shared = Arc::downgrade(&cpus.shared);
    drop(cpus);
    assert_eq!(shared.strong_count(), 0, "a thread is still there");
    assert!(vm.ports.seen().is_empty());
}
