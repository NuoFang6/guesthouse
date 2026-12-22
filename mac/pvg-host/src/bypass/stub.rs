// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The stub consumer (`GUESTHOUSE_KOSM=stub`): the helper's side of Kosmodrom's rings without Metal,
//! for the transport's own tests. It does what PROTOCOL.md section 5 says of the
//! ring thread, and no more:
//!
//! - fills the device page (caps of a stub, version, epoch, READY), magic last;
//! - in each pass reads every context's `ring_head`, then drains the kernel ring (`K_CTX_OPEN`
//!   maps a context's block by the layout in the record; `K_REGION_NEW` writes a made-up
//!   `gpu_base` into the region slot and bumps `values_seq`; `K_REGION_FREE` answers `free_done`
//!   at once; `K_CTX_CLOSE` answers `closed`), then decodes each context up to the head it read:
//!   every `COMMIT` is completed at once (`completed[queue]` in the header and the kernel block),
//!   other records are skipped by their length;
//! - raises vector 2 once a pass when it completed or answered something and `ctx_wait` is set;
//! - polls while work comes, then spins `GUESTHOUSE_KOSM_SPIN_US` (default 200 µs), then sleeps on
//!   the doorbell: `helper_sleeping = 1`, full barrier, a last look at every head, `poll`. A wake by
//!   the poll's timeout (1 s) that finds a head moved at once is a lost doorbell, and is counted.
//!
//! Each second with work, and every ten seconds without, it says on standard error what it did:
//! commits, wrong ones (a commit number that is not the last + 1), interrupts raised, sleeps,
//! doorbell wakes, lost doorbells, and the thread's CPU time.

use super::Raise;
use super::memory::Window;
use super::transport::Setup;
use crate::guest_memory::GuestMemory;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

// kosm_protocol.h, as offsets; the stub speaks 1.2, which has all it does.
const MAGIC: u32 = 0x3152_4b4b;
const VERSION: u32 = 1 << 16 | 2;
const HOST_PAGE: u64 = 16384;
const MAX_CONTEXTS: usize = 256;
const MAX_QUEUES: u32 = 16;
const HELPER_READY: u32 = 1;
// device page
const DP_MAGIC: usize = 0;
const DP_VERSION: usize = 4;
const DP_EPOCH: usize = 8;
const DP_STATE: usize = 12;
const DP_SLEEPING: usize = 128;
const DP_CLOCK_SEQ: usize = 384;
const DP_HOST_COUNTER: usize = 392;
const DP_GPU_TS: usize = 400;
const DP_COUNTER_OFFSET: usize = 408;
const DP_COUNTER_FREQUENCY: usize = 416;
const DP_CAPS: usize = 512;
const CAPS_TIMESTAMP_FREQUENCY: usize = 120;
const CAPS_APPLE_FAMILY: usize = 128;
const CAPS_BUFFER_ALIGN: usize = 164;
const CAPS_REGION_ALIGN: usize = 168;
const CAPS_MAX_REGION_SIZE: usize = 172;
// kernel block
const KB_KRING_OFFSET: usize = 8;
const KB_KRING_SIZE: usize = 12;
const KB_KRING_HEAD: usize = 128;
const KB_KRING_TAIL: usize = 256;
const KB_CTX_WAIT: usize = 384;
const KB_CTX: usize = 1408;
const KB_CTX_BYTES: usize = 256;
const KB_BYTES: usize = KB_CTX + MAX_CONTEXTS * KB_CTX_BYTES;
const KC_COMPLETED: usize = 0;
const KC_VALUES_SEQ: usize = 136;
const KC_FREE_DONE: usize = 152;
const KC_CLOSED: usize = 164;
// context header
const CH_RING_HEAD: usize = 128;
const CH_RING_TAIL: usize = 256;
const CH_CONSUMED: usize = 264;
const CH_STATE: usize = 272;
const CH_ERROR: usize = 276;
const CH_ERROR_POS: usize = 280;
const CH_ERROR_OP: usize = 288;
const CH_COMPLETED: usize = 384;
const CH_VALUES_SEQ: usize = 520;
const CH_BYTES: u32 = 640;
const STATE_REFUSED: u32 = 1;
const ERR_OP: u32 = 1;
const ERR_RING: u32 = 6;
// ops
const OP_PAD: u32 = 0x00;
const OP_COMMIT: u32 = 0x11;
const OP_K_CTX_OPEN: u32 = 0x30;
const OP_K_CTX_CLOSE: u32 = 0x31;
const OP_K_REGION_NEW: u32 = 0x32;
const OP_K_REGION_FREE: u32 = 0x33;
const REGION_GUEST: u32 = 1;
const REGION_SLOT: usize = 32;
/// The longest record, in bytes.
const MOST_RECORD: usize = 255 * 4;

/// How long a sleep on the doorbell lasts before the thread looks anyway.
const POLL_MS: i32 = 1000;

/// What the thread did, for its lines.
#[derive(Default, Clone, Copy)]
struct Counts {
    commits: u64,
    wrong: u64,
    records: u64,
    raises: u64,
    sleeps: u64,
    doorbells: u64,
    lost: u64,
    kernel: u64,
}

/// A running stub; dropping it stops its thread.
pub struct Running {
    stop: Arc<AtomicBool>,
    clock: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl Running {
    pub fn clock(&self, offset: u64) {
        self.clock.store(offset, Ordering::Relaxed);
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Context {
    block: Window,
    index: usize,
    open_serial: u32,
    queues: u32,
    ring_offset: usize,
    ring_size: u64,
    regions_offset: usize,
    regions_count: u32,
    tail: u64,
    last: [u64; MAX_QUEUES as usize],
    refused: bool,
}

struct Stub {
    memory: GuestMemory,
    device: Window,
    kernel: Window,
    kring_offset: usize,
    kring_size: u64,
    kring_tail: u64,
    contexts: Vec<Option<Context>>,
    raise: Raise,
    counts: Counts,
    /// Something was completed or answered in this pass: look at ctx_wait.
    told: [bool; MAX_CONTEXTS],
}

#[allow(deprecated)]
fn mach_now() -> u64 {
    // SAFETY: a plain call with no arguments.
    unsafe { libc::mach_absolute_time() }
}

fn thread_cpu() -> Duration {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: the pointer is to a timespec that lives through the call.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &raw mut time) };
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

/// Starts the stub on the guest's pages; the doorbell may be missing (then it polls only).
pub fn start(
    memory: &GuestMemory,
    setup: Setup,
    doorbell: Option<OwnedFd>,
    raise: Raise,
    counter_offset: u64,
) -> Result<Running, String> {
    if setup.kernel_block_bytes < KB_BYTES as u64 || setup.kernel_block_bytes > 1 << 20 {
        return Err(format!("a kernel block of {:#x} bytes", setup.kernel_block_bytes));
    }
    let device =
        Window::new(memory, setup.device_page, HOST_PAGE).ok_or("the device page is no guest memory")?;
    let kernel = Window::new(memory, setup.kernel_block, setup.kernel_block_bytes)
        .ok_or("the kernel block is no guest memory")?;
    let word = |offset| kernel.word(offset).map(|word| word.load(Ordering::Acquire)).unwrap_or(0);
    let (kring_offset, kring_size) = (word(KB_KRING_OFFSET) as usize, u64::from(word(KB_KRING_SIZE)));
    if !kring_size.is_power_of_two()
        || kring_offset < KB_BYTES
        || kring_offset % 128 != 0
        || kring_offset as u64 + kring_size > setup.kernel_block_bytes
    {
        return Err(format!("a kernel ring of {kring_size:#x} bytes at {kring_offset:#x}"));
    }
    let kring_tail = kernel.word64(KB_KRING_TAIL).ok_or("no tail")?.load(Ordering::Acquire);

    // The device page: caps first, magic last.
    let put32 =
        |offset: usize, value: u32| device.word(offset).map(|word| word.store(value, Ordering::Relaxed));
    let put64 =
        |offset: usize, value: u64| device.word64(offset).map(|word| word.store(value, Ordering::Relaxed));
    device.write(DP_CAPS, b"kosm stub\0");
    put64(DP_CAPS + CAPS_TIMESTAMP_FREQUENCY, 24_000_000);
    put32(DP_CAPS + CAPS_APPLE_FAMILY, 9);
    put32(DP_CAPS + CAPS_BUFFER_ALIGN, 256);
    put32(DP_CAPS + CAPS_REGION_ALIGN, HOST_PAGE as u32);
    put32(DP_CAPS + CAPS_MAX_REGION_SIZE, (4u64 * 1024 * 1024 * 1024 - HOST_PAGE) as u32);
    let epoch = device.word(DP_EPOCH).map_or(0, |word| word.load(Ordering::Relaxed)).wrapping_add(1);
    put32(DP_EPOCH, epoch);
    put32(DP_VERSION, VERSION);
    put32(DP_STATE, HELPER_READY);
    put32(DP_SLEEPING, 0);
    let stub = Stub {
        memory: memory.clone(),
        device: device.clone(),
        kernel,
        kring_offset,
        kring_size,
        kring_tail,
        contexts: (0..MAX_CONTEXTS).map(|_| None).collect(),
        raise,
        counts: Counts::default(),
        told: [false; MAX_CONTEXTS],
    };
    let clock = Arc::new(AtomicU64::new(counter_offset));
    stub.write_clock(clock.load(Ordering::Relaxed));
    device.word(DP_MAGIC).ok_or("no magic")?.store(MAGIC, Ordering::Release);

    let stop = Arc::new(AtomicBool::new(false));
    let spin = Duration::from_micros(
        guesthouse_helper_mac::environment::text("GUESTHOUSE_KOSM_SPIN_US")
            .and_then(|value| value.parse().ok())
            .unwrap_or(200),
    );
    let (stopping, clocking) = (Arc::clone(&stop), Arc::clone(&clock));
    let thread = std::thread::Builder::new()
        .name("kosm-ring".to_owned())
        .spawn(move || stub.run(&stopping, &clocking, counter_offset, doorbell, spin))
        .map_err(|error| error.to_string())?;
    Ok(Running { stop, clock, thread: Some(thread) })
}

impl Stub {
    fn write_clock(&self, offset: u64) {
        let Some(seq) = self.device.word(DP_CLOCK_SEQ) else { return };
        let next = seq.load(Ordering::Relaxed) | 1;
        seq.store(next, Ordering::Relaxed);
        fence(Ordering::Release);
        let now = mach_now();
        for (offset_at, value) in [
            (DP_HOST_COUNTER, now),
            (DP_GPU_TS, now),
            (DP_COUNTER_OFFSET, offset),
            (DP_COUNTER_FREQUENCY, 24_000_000),
        ] {
            if let Some(word) = self.device.word64(offset_at) {
                word.store(value, Ordering::Relaxed);
            }
        }
        seq.store(next.wrapping_add(1), Ordering::Release);
    }

    fn kb32(&self, offset: usize) -> Option<&std::sync::atomic::AtomicU32> {
        self.kernel.word(offset)
    }

    fn kb64(&self, offset: usize) -> Option<&AtomicU64> {
        self.kernel.word64(offset)
    }

    fn kctx(&self, index: usize, offset: usize) -> usize {
        KB_CTX + index * KB_CTX_BYTES + offset
    }

    /// Copies a record out of a ring: its header word and the rest, at most MOST_RECORD bytes.
    fn record(
        window: &Window,
        at: usize,
        room: usize,
        out: &mut [u8; MOST_RECORD],
    ) -> Option<(u32, u32, usize)> {
        let mut head = [0u8; 4];
        if !window.read(at, &mut head) {
            return None;
        }
        let header = u32::from_le_bytes(head);
        let (op, words, arg) = (header & 0xff, header >> 8 & 0xff, header >> 16);
        let bytes = words as usize * 4;
        if op == OP_PAD && words == 0 {
            return Some((OP_PAD, arg, 0));
        }
        if words == 0 || bytes > room || !window.read(at, &mut out[..bytes]) {
            return None;
        }
        Some((op, arg, bytes))
    }

    fn drain_kernel(&mut self) -> bool {
        let Some(head) = self.kb64(KB_KRING_HEAD).map(|word| word.load(Ordering::Acquire)) else {
            return false;
        };
        if head == self.kring_tail {
            return false;
        }
        if head < self.kring_tail || head - self.kring_tail > self.kring_size {
            eprintln!(
                "pvg-host: kosm stub: the kernel ring's head {head} is out of place (tail {})",
                self.kring_tail
            );
            self.kring_tail = head;
        }
        let mut out = [0u8; MOST_RECORD];
        while self.kring_tail < head {
            let index = (self.kring_tail & (self.kring_size - 1)) as usize;
            let room = (self.kring_size as usize - index).min((head - self.kring_tail) as usize);
            let Some((op, arg, bytes)) =
                Self::record(&self.kernel, self.kring_offset + index, room, &mut out)
            else {
                eprintln!("pvg-host: kosm stub: a bad kernel record at {}", self.kring_tail);
                self.kring_tail = head;
                break;
            };
            if op == OP_PAD {
                self.kring_tail += (self.kring_size as usize - index) as u64;
                continue;
            }
            self.kernel_record(op, arg as usize, &out[..bytes]);
            self.kring_tail += bytes as u64;
            self.counts.kernel += 1;
        }
        if let Some(tail) = self.kb64(KB_KRING_TAIL) {
            tail.store(self.kring_tail, Ordering::Release);
        }
        true
    }

    fn kernel_record(&mut self, op: u32, index: usize, record: &[u8]) {
        let word =
            |at: usize| record.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().expect("four")));
        let word64 = |at: usize| u64::from(word(at)) | u64::from(word(at + 4)) << 32;
        if index >= MAX_CONTEXTS {
            eprintln!("pvg-host: kosm stub: kernel record {op:#x} for context {index}");
            return;
        }
        match op {
            OP_K_CTX_OPEN if record.len() >= 80 => {
                let (gpa, size) = (word64(8), word(16));
                let Some(block) = Window::new(&self.memory, gpa, u64::from(size)) else {
                    eprintln!("pvg-host: kosm stub: context {index}'s block at {gpa:#x} is no guest memory");
                    return;
                };
                let (ring_offset, ring_size) = (word(32), word(36));
                let (regions_offset, regions_count) = (word(64), word(68));
                let inside = |offset: u32, bytes: u64| {
                    offset >= CH_BYTES
                        && u64::from(offset) + bytes <= u64::from(size)
                        && offset.is_multiple_of(128)
                };
                if !ring_size.is_power_of_two()
                    || !inside(ring_offset, u64::from(ring_size))
                    || !inside(regions_offset, u64::from(regions_count) * REGION_SLOT as u64)
                    || word(28) == 0
                    || word(28) > MAX_QUEUES
                    || word(72) != REGION_GUEST
                    || word(76) != 0
                {
                    eprintln!("pvg-host: kosm stub: context {index}'s layout is refused");
                    return;
                }
                let tail = block.word64(CH_RING_TAIL).map_or(0, |word| word.load(Ordering::Acquire));
                eprintln!(
                    "pvg-host: kosm stub: context {index} open (pid {}, {size:#x} bytes at {gpa:#x}, ring {ring_size:#x})",
                    word(20)
                );
                self.contexts[index] = Some(Context {
                    block,
                    index,
                    open_serial: word(24),
                    queues: word(28),
                    ring_offset: ring_offset as usize,
                    ring_size: u64::from(ring_size),
                    regions_offset: regions_offset as usize,
                    regions_count,
                    tail,
                    last: [0; MAX_QUEUES as usize],
                    refused: false,
                });
            }
            OP_K_CTX_CLOSE if record.len() >= 8 => {
                let serial = word(4);
                if self.contexts[index].as_ref().is_some_and(|context| context.open_serial == serial) {
                    self.contexts[index] = None;
                }
                if let Some(closed) = self.kb32(self.kctx(index, KC_CLOSED)) {
                    closed.store(serial, Ordering::Release);
                }
                self.told[index] = true;
                eprintln!("pvg-host: kosm stub: context {index} closed");
            }
            OP_K_REGION_NEW if record.len() >= 56 => {
                let Some(context) = self.contexts[index].as_ref() else { return };
                let (region, serial, kind, size, gpa) = (word(4), word(8), word(12), word(20), word64(24));
                if region == 0 || region >= context.regions_count || kind != REGION_GUEST {
                    return;
                }
                let known = Window::new(&self.memory, gpa, u64::from(size)).is_some();
                let slot = context.regions_offset + region as usize * REGION_SLOT;
                let block = &context.block;
                if let (Some(base), Some(bytes), Some(serial_word), Some(status)) =
                    (block.word64(slot), block.word64(slot + 8), block.word(slot + 16), block.word(slot + 20))
                {
                    // A made-up GPU address: region << 32 above 1 TiB.
                    base.store(1 << 40 | u64::from(region) << 32, Ordering::Relaxed);
                    bytes.store(u64::from(size), Ordering::Relaxed);
                    status.store(if known { 0 } else { 3 }, Ordering::Relaxed);
                    serial_word.store(serial, Ordering::Release);
                }
                if let Some(seq) = block.word64(CH_VALUES_SEQ) {
                    seq.fetch_add(1, Ordering::Release);
                }
                if let Some(seq) = self.kb64(self.kctx(index, KC_VALUES_SEQ)) {
                    seq.fetch_add(1, Ordering::Release);
                }
                self.told[index] = true;
            }
            OP_K_REGION_FREE if record.len() >= 16 => {
                // Nothing of Metal's holds it: let go at once, in order.
                if let Some(done) = self.kb64(self.kctx(index, KC_FREE_DONE)) {
                    done.store(u64::from(word(12)), Ordering::Release);
                }
                self.told[index] = true;
            }
            _ => eprintln!("pvg-host: kosm stub: kernel record {op:#x} of {} bytes skipped", record.len()),
        }
    }

    /// Decodes a context up to `head`: COMMITs are completed at once.
    fn decode(&mut self, index: usize, head: u64) -> bool {
        let Some(context) = self.contexts[index].as_mut() else { return false };
        if context.refused || head == context.tail {
            return false;
        }
        let refuse = |context: &mut Context, error: u32, op: u32| {
            context.refused = true;
            let block = &context.block;
            if let Some(word) = block.word(CH_ERROR) {
                word.store(error, Ordering::Relaxed);
            }
            if let Some(word) = block.word64(CH_ERROR_POS) {
                word.store(context.tail, Ordering::Relaxed);
            }
            if let Some(word) = block.word(CH_ERROR_OP) {
                word.store(op, Ordering::Relaxed);
            }
            if let Some(word) = block.word(CH_STATE) {
                word.store(STATE_REFUSED, Ordering::Release);
            }
            eprintln!("pvg-host: kosm stub: context {} refused: error {error}, op {op:#x}", context.index);
        };
        if head < context.tail || head - context.tail > context.ring_size {
            refuse(context, ERR_RING, 0);
            return true;
        }
        let mut out = [0u8; MOST_RECORD];
        let mut completed = false;
        while context.tail < head {
            let at = (context.tail & (context.ring_size - 1)) as usize;
            let room = (context.ring_size as usize - at).min((head - context.tail) as usize);
            let Some((op, arg, bytes)) =
                Self::record(&context.block, context.ring_offset + at, room, &mut out)
            else {
                refuse(context, ERR_OP, 0);
                break;
            };
            if op == OP_PAD {
                context.tail += (context.ring_size as usize - at) as u64;
                continue;
            }
            self.counts.records += 1;
            if op == OP_COMMIT {
                let queue = arg & 0xf;
                let count = (arg >> 4 & 0xf) as usize + 1;
                if bytes < 16 + 8 * count || queue >= context.queues {
                    refuse(context, ERR_OP, op);
                    break;
                }
                let number = u64::from_le_bytes(out[8..16].try_into().expect("eight"));
                let last = &mut context.last[queue as usize];
                if number != *last + 1 {
                    self.counts.wrong += 1;
                }
                *last = number;
                self.counts.commits += 1;
                let place = CH_COMPLETED + 8 * queue as usize;
                if let Some(word) = context.block.word64(place) {
                    word.store(number, Ordering::Release);
                }
                if let Some(word) =
                    self.kernel.word64(KB_CTX + index * KB_CTX_BYTES + KC_COMPLETED + 8 * queue as usize)
                {
                    word.store(number, Ordering::Release);
                }
                completed = true;
            }
            context.tail += bytes as u64;
        }
        let tail = context.tail;
        for at in [CH_RING_TAIL, CH_CONSUMED] {
            if let Some(word) = context.block.word64(at) {
                word.store(tail, Ordering::Release);
            }
        }
        self.told[index] |= completed;
        true
    }

    /// One pass: heads first, then the kernel ring, then the contexts; then the interrupt.
    fn pass(&mut self) -> bool {
        let mut heads = [0u64; MAX_CONTEXTS];
        for (index, context) in self.contexts.iter().enumerate() {
            if let Some(context) = context {
                heads[index] =
                    context.block.word64(CH_RING_HEAD).map_or(0, |word| word.load(Ordering::Acquire));
            }
        }
        let mut work = self.drain_kernel();
        for (index, &head) in heads.iter().enumerate() {
            work |= self.decode(index, head);
        }
        if self.told.iter().any(|&told| told) {
            fence(Ordering::SeqCst);
            let waiting = self.told.iter().enumerate().any(|(index, &told)| {
                told && self
                    .kb32(KB_CTX_WAIT + 4 * index)
                    .is_some_and(|word| word.load(Ordering::Relaxed) != 0)
            });
            self.told = [false; MAX_CONTEXTS];
            if waiting {
                (self.raise)();
                self.counts.raises += 1;
            }
        }
        work
    }

    /// Whether anything waits: the last look before a sleep.
    fn anything_new(&self) -> bool {
        let kernel =
            self.kb64(KB_KRING_HEAD).is_some_and(|head| head.load(Ordering::Acquire) != self.kring_tail);
        kernel
            || self.contexts.iter().flatten().any(|context| {
                !context.refused
                    && context
                        .block
                        .word64(CH_RING_HEAD)
                        .is_some_and(|head| head.load(Ordering::Acquire) != context.tail)
            })
    }

    fn run(
        mut self,
        stop: &AtomicBool,
        clock: &AtomicU64,
        mut clock_seen: u64,
        doorbell: Option<OwnedFd>,
        spin: Duration,
    ) {
        let device = self.device.clone();
        let sleeping = device.word(DP_SLEEPING).expect("the doorbell word is in the device page");
        let mut last_work = Instant::now();
        let (mut said, mut said_cpu, mut said_counts) = (Instant::now(), thread_cpu(), self.counts);
        let mut drain = [0u8; 256];
        while !stop.load(Ordering::Relaxed) {
            if self.pass() {
                last_work = Instant::now();
            } else if last_work.elapsed() < spin || doorbell.is_none() {
                std::hint::spin_loop();
                if doorbell.is_none() && last_work.elapsed() >= spin {
                    std::thread::sleep(Duration::from_micros(50));
                }
            } else {
                sleeping.store(1, Ordering::SeqCst);
                fence(Ordering::SeqCst);
                if self.anything_new() {
                    sleeping.store(0, Ordering::Relaxed);
                    continue;
                }
                let fd = doorbell.as_ref().map_or(-1, |file| file.as_raw_fd());
                let mut waiting = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
                // SAFETY: one pollfd that lives through the call.
                let ready = unsafe { libc::poll(&raw mut waiting, 1, POLL_MS) };
                sleeping.store(0, Ordering::SeqCst);
                self.counts.sleeps += 1;
                if ready > 0 {
                    self.counts.doorbells += 1;
                    // The pipe is QEMU's and not blocking: empty it.
                    // SAFETY: the buffer is this thread's, and its length is given.
                    while unsafe { libc::read(fd, drain.as_mut_ptr().cast(), drain.len()) } > 0 {}
                } else if self.anything_new() {
                    // Published while this thread slept, and no doorbell came.
                    self.counts.lost += 1;
                }
                last_work = Instant::now();
            }
            let offset = clock.load(Ordering::Relaxed);
            if offset != clock_seen {
                clock_seen = offset;
                self.write_clock(offset);
            }
            let busy = self.counts.commits != said_counts.commits || self.counts.kernel != said_counts.kernel;
            let every = if busy { Duration::from_secs(1) } else { Duration::from_secs(10) };
            if said.elapsed() >= every {
                let (now, cpu) = (said.elapsed(), thread_cpu());
                let c = self.counts;
                let d = |a: u64, b: u64| a - b;
                eprintln!(
                    "pvg-host: kosm stub: {:.3} s: {} commits ({} wrong, {} total), {} records, {} kernel, {} raises, {} sleeps, {} doorbell wakes, {} lost, cpu {:.3} ms",
                    now.as_secs_f64(),
                    d(c.commits, said_counts.commits),
                    c.wrong,
                    c.commits,
                    d(c.records, said_counts.records),
                    d(c.kernel, said_counts.kernel),
                    d(c.raises, said_counts.raises),
                    d(c.sleeps, said_counts.sleeps),
                    d(c.doorbells, said_counts.doorbells),
                    c.lost,
                    (cpu - said_cpu).as_secs_f64() * 1000.0
                );
                (said, said_cpu, said_counts) = (Instant::now(), cpu, c);
            }
        }
    }
}
