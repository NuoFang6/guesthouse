// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Four processors at once signal to the time sync, open and close its channel, and leave the bus and come back,
//! on the real bus with its worker, through pauses and a reset.

use std::sync::OnceLock;

use super::super::super::{WhpClock, WhpVcpuRemote};
use super::*;
use crate::devices::vmbus::{HvTimeSync, VmbusChannelConfig, VmbusChannelHandle, VmbusDevice};

const CPUS: u32 = 4;
// More of the guest's memory.
const RINGS: u64 = 0x1_0000; // Four pages.
pub(super) const POSTS: u64 = 0x1_4000; // 256 bytes for each message.
const PAGES: u64 = 0x1_8000; // Two for each processor, for its messages and events.
const PROGRAMS: u64 = 0x2_0000; // Four for each.

// The messages, at their place in `POSTS`.
pub(super) const CONTACT: u64 = 0;
pub(super) const REQUEST_OFFERS: u64 = 1;
pub(super) const GIVE_RINGS: u64 = 2;
pub(super) const OPEN: u64 = 3;
const CLOSE: u64 = 4;
const TAKE_RINGS_BACK: u64 = 5;
const UNLOAD: u64 = 6;

pub(super) fn write_messages(mem: &GuestMemory) {
    let page = |n| (RINGS / 4096) as u32 + n;
    let mut open = vec![0; 35];
    open[..5].copy_from_slice(&[1, 1, 1, 0, 2]);
    let rings = vec![1, 1, 1 << 16 | 40, 4 * 4096, 0, page(0), 0, page(1), 0, page(2), 0, page(3), 0];
    for (at, kind, words) in [
        (CONTACT, 14, vec![0x50003, 0, 2, 0, 0x3000, 0, 0x4000, 0]),
        (REQUEST_OFFERS, 3, vec![]),
        (GIVE_RINGS, 8, rings),
        (OPEN, 5, open),
        (CLOSE, 7, vec![1]),
        (TAKE_RINGS_BACK, 11, vec![1, 1]),
        (UNLOAD, 16, vec![]),
    ] {
        let size = 8 + 4 * words.len() as u32;
        // On connection 1, and in it the message for the bus.
        let all = [1, 0, 1, size, kind, 0].into_iter().chain(words);
        let bytes: Vec<u8> = all.flat_map(u32::to_le_bytes).collect();
        mem.write_bytes(POSTS + at * 256, &bytes).unwrap();
    }
}

/// What processor `vp` does over and over. With `takes` the first one makes room for our messages.
fn program(vp: u32, takes: bool) -> Vec<u8> {
    let messages = PAGES + u64::from(vp) * 0x2000;
    let mut code = Code::default();
    code.set_hypercalls_up();
    code.write_msr(0x4000_0083, messages | 1).write_msr(0x4000_0082, (messages + 0x1000) | 1);
    code.write_msr(0x4000_0090 + u32::from(VMBUS_MESSAGE_SINT), VECTOR).write_msr(0x4000_0080, 1);
    let again = code.0.len() as i32;
    let call = |code: &mut Code, input, parameter| {
        code.load(input, parameter).raw(&[0x0f, 0x01, if host_is_amd() { 0xd9 } else { 0xc1 }]);
    };
    let signal = |code: &mut Code, count| (0..count).for_each(|_| call(code, FAST_SIGNAL, 1));
    let post = |code: &mut Code, message| call(code, POST, POSTS + message * 256);
    match vp {
        0 => {
            if takes {
                code.point_rsi_at(messages + u64::from(VMBUS_MESSAGE_SINT) * 256);
                code.raw(&[0xc7, 0x06, 0, 0, 0, 0, 0x0f, 0xae, 0xf0]); // mov dword [rsi], 0; mfence
                code.write_msr(HV_X64_MSR_EOM, 0);
            }
            signal(&mut code, 1);
        }
        1 => {
            for message in [CONTACT, REQUEST_OFFERS, GIVE_RINGS, OPEN] {
                post(&mut code, message);
            }
            signal(&mut code, 20);
        }
        2 => {
            for message in [CLOSE, OPEN, OPEN, TAKE_RINGS_BACK, GIVE_RINGS, OPEN] {
                signal(&mut code, 1);
                post(&mut code, message);
            }
        }
        _ => {
            signal(&mut code, 200);
            post(&mut code, UNLOAD);
        }
    }
    let back = again - (code.0.len() as i32 + 5);
    code.raw(&[0xe9]).raw(&back.to_le_bytes()); // jmp
    assert!(code.0.len() <= 0x4000);
    code.0
}

/// What came of it, over all runs.
#[derive(Default)]
struct Seen {
    opened: AtomicU64,
    closed: AtomicU64,
    /// By the worker, for one signal or many.
    notified: AtomicU64,
    /// By each processor, and heard.
    signals: [AtomicU64; CPUS as usize],
    refused: AtomicU64,
}

fn count(what: &AtomicU64) {
    what.fetch_add(1, Ordering::Relaxed);
}

struct Device(Arc<HvTimeSync>, Arc<Seen>);

impl VmbusDevice for Device {
    fn name(&self) -> &'static str {
        self.0.name()
    }

    fn config(&self) -> VmbusChannelConfig {
        self.0.config()
    }

    fn on_open(&self, channel: VmbusChannelHandle, user_data: &[u8; 120]) -> Result<(), VmmError> {
        count(&self.1.opened);
        self.0.on_open(channel, user_data)
    }

    fn on_close(&self) {
        count(&self.1.closed);
        self.0.on_close();
    }

    fn on_notify(&self, channel: &VmbusChannelHandle) {
        count(&self.1.notified);
        self.0.on_notify(channel);
    }

    fn on_reset(&self) {
        self.0.on_reset();
    }
}

struct Calls(Arc<VmbusBridge>, Arc<Seen>);

impl VmbusExitHandler for Calls {
    fn on_synic_msr(&self, update: SynicMsrUpdate) {
        self.0.on_synic_msr(update);
    }

    fn on_hypercall(&self, call: HypercallInfo) -> u64 {
        let result = self.0.on_hypercall(call);
        if result != 0 {
            count(&self.1.refused);
        } else if call.input as u16 == HVCALL_SIGNAL_EVENT {
            count(&self.1.signals[call.vcpu_idx as usize]);
        }
        result
    }
}

#[derive(Clone, Copy, Debug)]
enum End {
    Running,
    Paused,
    Resetting,
}

#[test]
fn processors_that_signal_open_and_close_at_once_get_along() {
    let seen = Arc::new(Seen::default());
    let started = Instant::now();
    for takes in [false, true] {
        for end in [End::Running, End::Paused, End::Resetting] {
            if !crowd(takes, end, &seen) {
                return;
            }
        }
    }
    let number = |what: &AtomicU64| what.load(Ordering::Relaxed);
    let Seen { opened, closed, notified, signals, refused } = &*seen;
    let (signals, others) = (signals.each_ref().map(number), [opened, closed, notified, refused].map(number));
    println!("signals {signals:?}, opened, closed, notified, refused {others:?} in {:?}", started.elapsed());
    assert!(signals.iter().chain(&others).all(|&count| count > 0), "{signals:?} {others:?}");
}

/// `false` on a PC that can't run it.
fn crowd(takes: bool, end: End, seen: &Arc<Seen>) -> bool {
    let program_at = |vp: u32| PROGRAMS + u64::from(vp) * 0x4000;
    let Some(vm) = vm(CPUS, &[]) else { return false };
    write_tables(&vm.mem);
    write_messages(&vm.mem);
    for vp in 0..CPUS {
        vm.mem.write_bytes(program_at(vp), &program(vp, takes)).unwrap();
    }
    let synic = Arc::new(WhpSynic::new(Arc::clone(&vm.partition)));
    let bridge = VmbusBridge::new(Arc::clone(&vm.mem), synic, 5, 0, 0).unwrap();
    let remote = Arc::new(OnceLock::<WhpVcpuRemote>::new());
    let asked = Arc::clone(&remote);
    let is_paused = move || asked.get().is_some_and(WhpVcpuRemote::is_paused);
    let clock = Arc::new(WhpClock::new(Arc::clone(&vm.partition)));
    let timesync = HvTimeSync::new(clock, Arc::new(is_paused));
    bridge.register_device(Arc::new(Device(Arc::clone(&timesync), Arc::clone(seen)))).unwrap();
    let cpus = WhpVcpuManager::new(
        Arc::clone(&vm.partition),
        Arc::clone(&vm.irq),
        Arc::clone(&vm.mem),
        Arc::new(PioRouterBuilder::new().build().unwrap()),
        Arc::clone(&vm.mmio),
        Some(Arc::new(Calls(Arc::clone(&bridge), Arc::clone(seen)))),
        Box::new(move |vp, partition| start_in(true, partition, vp, program_at(vp))),
    )
    .unwrap();
    let _ = remote.set(cpus.remote());
    bridge.start_workers().unwrap();
    timesync.start_worker().unwrap();
    let resumed = Arc::clone(&timesync);
    cpus.when_resumed(Box::new(move || resumed.resumed()));

    let a_while = || std::thread::sleep(Duration::from_millis(20));
    cpus.start();
    for round in 0..4 {
        a_while();
        cpus.stop().unwrap();
        cpus.cont().unwrap();
        if round == 2 {
            a_while();
            cpus.request_reset(WhpResetCause::Host);
            assert_eq!(cpus.wait_for_reset(), Some(WhpResetCause::Host));
            let devices = || {
                bridge.reset();
                Ok(())
            };
            cpus.perform_reset(Duration::from_secs(5), devices).unwrap();
        }
    }
    a_while();
    assert_eq!(cpus.status().exit_reason, None);
    match end {
        End::Running => {}
        End::Paused => cpus.stop().unwrap(),
        End::Resetting => cpus.request_reset(WhpResetCause::Host),
    }
    let (vm, _turn) = vm.without_turn();
    let took = time_the_end(move || {
        drop(cpus);
        bridge.shutdown();
        timesync.shutdown();
        drop((timesync, bridge, remote, vm));
    });
    println!("ends {end:?} in {took:?}");
    true
}
