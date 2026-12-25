// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Windows' own count of what the programs' processes have. Each is looked at again and again, and its numbers are held
//! against its account. When all together stay over the accounts and the room beside them, the one with the most is
//! ended.
//!
//! Windows' numbers are never quite the accounts': its driver keeps something for each context, and memory that two
//! programs share counts for both. So there is room between them, and the log says it when a program is ended for
//! it.
//!
//! They follow with a delay. A program gives its memory back, and Windows frees it once the card is through with it
//! and one of its own threads gets a turn, which takes seconds on a busy PC. So it takes more than a few looks.

use std::collections::BTreeMap;
use std::io;
use std::os::windows::io::{AsRawHandle, BorrowedHandle};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use guesthouse_gpupv::ProgramId;
use windows_sys::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows_sys::Win32::System::Threading::GetProcessHandleCount;

/// What each has beside its account that isn't counted. Our own part of it is a few megabytes.
const FREE: u64 = 32 << 20;
/// For so many programs at most. A desktop has fewer, and 256 can run.
const FREE_FOR: u64 = 64;
/// So much of what programs have open is taken for others', on any card.
const OPENED: u64 = 2 << 30;
/// Handles of Windows' for one process. It has some for each wait, of which it has 16,384 at most. It closes them
/// itself, so here nothing is late.
const MOST_HANDLES: u64 = 0x1_0000;

/// What is counted: memory for the card, the PC's memory, handles, and sections of the PC's memory.
const KINDS: usize = 4;
const CARD: usize = 0;
const HANDLES: usize = 2;
const SECTIONS: usize = 3;
/// The room for all programs together beside their accounts. The driver puts part of a program's graphics memory on
/// its process in the PC's memory too, so there is room for that, in sections as well.
const MOST: [u64; KINDS] = [2 << 30, 4 << 30, 0x4_0000, 4 << 30];
const WHY: [&str; KINDS] = [
    "it has more memory for the card than its account says",
    "it has too much of the PC's memory",
    "it has too many handles",
    "it has too much of the PC's memory in sections",
];

/// What lies between two looks counts for no more than this, as the PC may have slept, or had too much to do to look.
const BETWEEN_LOOKS: Duration = Duration::from_secs(1);
/// So many seconds without too much make up for one with it.
const MAKES_UP: u32 = 8;
/// What a program has had lately is an average, and this part of the patience is how fast it follows. So by the time
/// that somebody has to go, it's known of all who has the most, but of nobody who has much for a moment.
const FOLLOWS: u32 = 3;

/// What Windows says of a process.
#[derive(Debug, Clone, Copy, Default)]
pub struct Seen {
    /// Bytes of memory for the card.
    pub card: u64,
    /// Bytes of its own that Windows would have to find room for in the PC's memory or its paging file.
    pub pc: u64,
    pub handles: u64,
    /// The same of sections, which other processes can have too. They are counted apart from `pc`. Windows counts
    /// all of one for each process that has a handle to it or sees it, whether it's mapped or not.
    pub sections: u64,
}

/// What the accounts say of it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Known {
    /// Bytes of memory for the card.
    pub card: u64,
    /// And of what it has open of others'.
    pub opened: u64,
}

#[derive(Default)]
struct Its {
    /// By how much it has had more than its account says, on average and lately.
    lately: [f64; KINDS],
    /// How much of that it has now too. Who has much for a moment has next to nothing here.
    steady: [u64; KINDS],
    /// Bytes that it has open of others'.
    opened: u64,
    looked: Option<Instant>,
    /// It was told to go.
    goes: bool,
}

#[derive(Default)]
struct Table {
    each: BTreeMap<ProgramId, Its>,
    /// How much memory for the card the guest may have.
    most: u64,
    /// For how long all together have had too much.
    over: [Duration; KINDS],
    looked: Option<Instant>,
}

/// How long ago the last look was, as far as that counts.
fn since(looked: &mut Option<Instant>, now: Instant) -> Duration {
    let last = looked.replace(now).unwrap_or(now);
    now.saturating_duration_since(last).min(BETWEEN_LOOKS)
}

impl Table {
    /// What may be others' of so much that programs have open. It's there once, but Windows may count it for each. It
    /// has a limit: a quarter of what the guest may have, or a little more where that isn't much.
    fn others(&self, kind: usize, opened: u64) -> u64 {
        if kind != CARD && kind != SECTIONS {
            return 0;
        }
        opened.min((self.most / 4).max(OPENED.min(self.most / 2)))
    }

    /// What all may have beside their accounts before it counts. Who has less doesn't leave the rest to others.
    fn free(&self, kind: usize) -> u64 {
        if kind == HANDLES {
            return 0;
        }
        self.each.values().map(|its| its.steady[kind].min(FREE)).sum::<u64>().min(FREE_FOR * FREE)
    }

    fn is_over(&self, kind: usize) -> bool {
        let sum = |of: &dyn Fn(&Its) -> u64| self.each.values().map(of).fold(0, u64::saturating_add);
        let others = self.others(kind, sum(&|its| its.opened));
        sum(&|its| its.steady[kind]).saturating_sub(others).saturating_sub(self.free(kind)) > MOST[kind]
    }

    /// Whether nobody has more, without what may be others'. That comes next, and of two alike it's the one with the
    /// lower number.
    fn is_first(&self, program: ProgramId, kind: usize) -> bool {
        let has =
            |its: &Its| (its.steady[kind].saturating_sub(self.others(kind, its.opened)), its.steady[kind]);
        let first = self.each.iter().rev().max_by_key(|(_, its)| has(its));
        first.is_some_and(|(&first, _)| first == program)
    }
}

pub struct Outside {
    /// For how long all may have too much.
    patience: Duration,
    table: Mutex<Table>,
}

impl Outside {
    pub fn new(patience: Duration) -> Self {
        Self { patience, table: Mutex::default() }
    }

    fn table(&self) -> MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Notes what a program has now, and says why it has to go if it does. `most` is how much memory for the card
    /// the guest may have.
    pub fn note(
        &self,
        program: ProgramId,
        seen: Seen,
        known: Known,
        most: u64,
        now: Instant,
    ) -> Option<String> {
        let mut table = self.table();
        table.most = most;
        let passed = since(&mut table.looked, now);
        let its = table.each.entry(program).or_default();
        its.opened = known.opened;
        let share = since(&mut its.looked, now).div_duration_f64(self.patience / FOLLOWS).min(1.0);
        let on_the_pc = known.card.saturating_add(known.card / 4);
        let more = [
            seen.card.saturating_sub(known.card),
            seen.pc.saturating_sub(on_the_pc),
            seen.handles,
            seen.sections.saturating_sub(on_the_pc),
        ];
        for (kind, more) in more.into_iter().enumerate() {
            its.lately[kind] += (more as f64 - its.lately[kind]) * share;
            its.steady[kind] = more.min(its.lately[kind] as u64);
        }
        let mut why = (seen.handles > MOST_HANDLES).then_some(WHY[HANDLES]);
        for kind in 0..KINDS {
            let is_over = table.is_over(kind);
            let over = &mut table.over[kind];
            *over = if is_over {
                (*over + passed).min(self.patience)
            } else {
                over.saturating_sub(passed / MAKES_UP)
            };
            if is_over && *over == self.patience && table.is_first(program, kind) {
                why = why.or(Some(WHY[kind]));
            }
        }
        let why = why?;
        table.each.entry(program).or_default().goes = true;
        Some(format!("{why}: {seen:?}, and the accounts say {known:?}"))
    }

    /// Nothing of the program is left. If it had to go and that was enough, the time starts again: what somebody else
    /// has too much of next has nothing to do with it.
    pub fn gone(&self, program: ProgramId) {
        let mut table = self.table();
        if table.each.remove(&program).is_some_and(|its| its.goes) {
            for kind in 0..KINDS {
                if !table.is_over(kind) {
                    table.over[kind] = Duration::ZERO;
                }
            }
        }
    }
}

/// What a process has, but for the card's memory.
pub fn of_process(process: BorrowedHandle<'_>) -> io::Result<Seen> {
    let process = process.as_raw_handle().cast();
    let mut memory = PROCESS_MEMORY_COUNTERS_EX2::default();
    // Before Windows 11 22H2 it knows only the shorter block, and doesn't say how much a process has in sections.
    let sizes = [size_of::<PROCESS_MEMORY_COUNTERS_EX2>(), size_of::<PROCESS_MEMORY_COUNTERS_EX>()];
    let is_read = sizes.into_iter().any(|size| {
        memory.cb = size as u32;
        let block = (&raw mut memory).cast::<PROCESS_MEMORY_COUNTERS>();
        // SAFETY: the handle is open, and the block is at least of the length that it says. It starts as the shorter
        // ones do.
        unsafe { K32GetProcessMemoryInfo(process, block, size as u32) != 0 }
    });
    let mut handles = 0;
    // SAFETY: the handle is open, and there is a place for the number.
    if !is_read || unsafe { GetProcessHandleCount(process, &raw mut handles) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Seen {
        card: 0,
        pc: memory.PrivateUsage as u64,
        handles: handles.into(),
        sections: memory.SharedCommitUsage,
    })
}

#[cfg(test)]
mod tests {
    use std::os::windows::io::{AsHandle, FromRawHandle, OwnedHandle};
    use std::sync::Arc;

    use guesthouse_gpupv::Luid;
    use guesthouse_gpupv::counts::Counts;
    use guesthouse_gpupv::driver::Driver;
    use guesthouse_gpupv::kernel::Windows;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::{IDXGIAdapter1, IDXGIFactory4};
    use windows::core::Interface;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcessId, OpenProcess, PROCESS_QUERY_INFORMATION,
    };

    use super::*;
    // Being linked to Direct3D, this program couldn't confine itself in other tests.
    use crate::devices::ramfb::gpu::{new_device, new_factory};
    use crate::mem::GuestMemory;

    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;
    const MOST: u64 = 16 * GIB;
    const PATIENCE: Duration = Duration::from_secs(30);
    const LOOK: Duration = Duration::from_millis(500);
    /// So many looks one may have too much for at least. It's a little more, as it's an average that counts.
    const LOOKS: u32 = 60;
    const NOTHING: Known = Known { card: 0, opened: 0 };

    /// Programs that are looked at, and a clock.
    struct Looks {
        outside: Outside,
        now: Instant,
    }

    impl Looks {
        fn new() -> Self {
            Self { outside: Outside::new(PATIENCE), now: Instant::now() }
        }

        fn note(&self, id: u32, seen: Seen, known: Known) -> Option<String> {
            self.outside.note(ProgramId(id), seen, known, MOST, self.now)
        }

        /// Looks at the same programs again and again, and says in which look which of them had to go.
        fn until_one_goes(&mut self, most: u32, programs: &[(u32, Seen, Known)]) -> Option<(u32, u32)> {
            (1..=most).find_map(|look| {
                self.now += LOOK;
                let goes = |&&(id, seen, known): &&(u32, Seen, Known)| self.note(id, seen, known).is_some();
                programs.iter().find(goes).map(|&(id, ..)| (look, id))
            })
        }
    }

    fn on_the_card(card: u64) -> Seen {
        Seen { card, pc: 20 * MIB, handles: 200, sections: 10 * MIB }
    }

    #[test]
    fn what_real_programs_have_is_left_alone() {
        // A desktop: each has something that the driver made, and nobody has asked for.
        let small = Known { card: 100 * MIB, opened: 0 };
        let mut programs: Vec<_> =
            (1..60).map(|id| (id, Seen { pc: 150 * MIB, ..on_the_card(150 * MIB) }, small)).collect();
        // A game with all that is left, of which the driver has a large part on its process too.
        let game = Known { card: 10 * GIB, opened: 0 };
        programs.push((100, Seen { pc: 11 * GIB, ..on_the_card(10 * GIB + 300 * MIB) }, game));
        // A compositor has every other program's pictures open.
        let compositor = Known { card: 200 * MIB, opened: 3 * GIB };
        programs.push((101, on_the_card(3 * GIB + 300 * MIB), compositor));
        assert_eq!(Looks::new().until_one_goes(5 * LOOKS, &programs), None);
    }

    /// A game gives a level back and takes the next, and Windows is a long way behind. It does so every few minutes.
    #[test]
    fn what_windows_is_late_to_free_is_waited_for() {
        let mut looks = Looks::new();
        let game =
            |seen, known| [(1, Seen { pc: seen, ..on_the_card(seen) }, Known { card: known, opened: 0 })];
        for _ in 0..20 {
            assert_eq!(looks.until_one_goes(200, &game(12 * GIB, 12 * GIB)), None);
            assert_eq!(looks.until_one_goes(20, &game(12 * GIB, 0)), None, "nothing is freed yet");
            assert_eq!(looks.until_one_goes(20, &game(14 * GIB, 6 * GIB)), None, "and there is more already");
            assert_eq!(looks.until_one_goes(160, &game(12 * GIB, 12 * GIB)), None);
        }
    }

    /// The PC slept, or is so busy that nobody looks for ten seconds at a time.
    #[test]
    fn time_in_which_nobody_looked_counts_for_little() {
        let mut looks = Looks::new();
        let mut count = 0;
        while looks.note(1, on_the_card(20 * GIB), NOTHING).is_none() {
            looks.now += Duration::from_secs(10);
            count += 1;
        }
        // Each is worth a second.
        assert!((30..40).contains(&count), "{count}");
    }

    #[test]
    fn the_one_with_the_most_beside_its_account_goes() {
        let mut looks = Looks::new();
        let within = (1, on_the_card(GIB), Known { card: GIB, opened: 0 });
        assert_eq!(looks.until_one_goes(1, &[within]), None);
        // It has given back what it still uses.
        let beyond = (2, on_the_card(3 * GIB), NOTHING);
        let (look, id) = looks.until_one_goes(3 * LOOKS, &[within, beyond]).unwrap();
        assert!(look > LOOKS && id == 2);
        let why = looks.note(2, beyond.1, beyond.2).unwrap();
        assert!(
            why.starts_with("it has more memory for the card than its account says: Seen { card: "),
            "{why}"
        );
        looks.outside.gone(ProgramId(2));
        assert_eq!(looks.until_one_goes(5 * LOOKS, &[within]), None);
        // Many small ones come to the same. One of two alike goes, and the rest is no more too much then.
        let small: Vec<_> = (10..23).map(|id| (id, on_the_card(200 * MIB), NOTHING)).collect();
        assert_eq!(looks.until_one_goes(5 * LOOKS, &small[..12]), None);
        let (_, first) = looks.until_one_goes(10 * LOOKS, &small).unwrap();
        assert_eq!(first, 10);
        assert_eq!(
            small[1..].iter().filter(|&&(id, seen, known)| looks.note(id, seen, known).is_some()).count(),
            0
        );
        looks.outside.gone(ProgramId(first));
        assert_eq!(looks.until_one_goes(5 * LOOKS, &small[1..]), None);
    }

    /// The compositor has more by Windows' count than the one that it's about. If all say that it's others', the one
    /// with the most goes.
    #[test]
    fn a_compositor_doesnt_go_for_another() {
        let compositor = (1, on_the_card(5 * GIB), Known { card: 0, opened: 5 * GIB });
        let beyond = (2, on_the_card(4 * GIB), NOTHING);
        assert_eq!(Looks::new().until_one_goes(9 * LOOKS, &[compositor]), None);
        assert_eq!(Looks::new().until_one_goes(9 * LOOKS, &[compositor, beyond]).unwrap().1, 2);
        let beyond = [2, 3].map(|id| (id, on_the_card(6 * GIB), Known { card: 0, opened: 6 * GIB }));
        assert_eq!(Looks::new().until_one_goes(9 * LOOKS, &[compositor, beyond[0], beyond[1]]).unwrap().1, 2);
    }

    /// The game gives a level back just when the others' time is up. Two of them went on after the first was gone.
    #[test]
    fn who_has_much_for_a_moment_doesnt_go_for_another() {
        let beyond = [2, 3, 4].map(|id| (id, on_the_card(4 * GIB), NOTHING));
        let game = |known| (1, on_the_card(12 * GIB), Known { card: known, opened: 0 });
        let [a, b, c] = beyond;
        let time = Looks::new().until_one_goes(3 * LOOKS, &[game(12 * GIB), a, b, c]).unwrap().0;
        let mut looks = Looks::new();
        assert_eq!(looks.until_one_goes(time - 1, &[game(12 * GIB), a, b, c]), None);
        assert_eq!(looks.until_one_goes(1, &[game(0), a, b, c]), Some((1, 2)));
        looks.outside.gone(ProgramId(2));
        assert_eq!(looks.until_one_goes(1, &[game(0), b, c]), Some((1, 3)), "the rest gets no more time");
        looks.outside.gone(ProgramId(3));
        assert_eq!(looks.until_one_goes(1, &[game(0), c]), Some((1, 4)));
        looks.outside.gone(ProgramId(4));
        assert_eq!(looks.until_one_goes(LOOKS / 2, &[game(0)]), None, "but the game does");
    }

    #[test]
    fn what_was_given_back_for_a_moment_still_counts() {
        let mut looks = Looks::new();
        let mut rounds = 0;
        while looks.until_one_goes(4, &[(1, on_the_card(3 * GIB), NOTHING)]).is_none() {
            assert_eq!(looks.until_one_goes(1, &[(1, on_the_card(0), NOTHING)]), None);
            rounds += 1;
            assert!(rounds < 60);
        }
        // The same if one program ends and another goes on in its place.
        let time = Looks::new().until_one_goes(3 * LOOKS, &[(1, on_the_card(8 * GIB), NOTHING)]).unwrap().0;
        let mut looks = Looks::new();
        assert_eq!(looks.until_one_goes(time - 1, &[(1, on_the_card(8 * GIB), NOTHING)]), None);
        looks.outside.gone(ProgramId(1));
        let (look, _) = looks.until_one_goes(3 * LOOKS, &[(2, on_the_card(8 * GIB), NOTHING)]).unwrap();
        assert!(look < LOOKS / 2, "{look}");
    }

    #[test]
    fn others_memory_counts_up_to_a_limit() {
        let beyond = Known { card: 0, opened: u64::MAX };
        assert_eq!(Looks::new().until_one_goes(5 * LOOKS, &[(1, on_the_card(6 * GIB), beyond)]), None);
        assert!(Looks::new().until_one_goes(5 * LOOKS, &[(1, on_the_card(7 * GIB), beyond)]).is_some());
        // A quarter would be too little for a compositor where the guest may have 4 GiB.
        let believed = |most| Table { most, ..Table::default() }.others(CARD, u64::MAX);
        assert_eq!([2, 4, 8, 16].map(|most| believed(most * GIB)), [1, 2, 2, 4].map(|gib| gib * GIB));
    }

    /// Each has little enough to be left alone, but there are many.
    #[test]
    fn what_each_may_have_beside_its_account_has_an_end_for_all() {
        let crowd: Vec<_> = (1..=256).map(|id| (id, on_the_card(30 * MIB), NOTHING)).collect();
        assert_eq!(Looks::new().until_one_goes(5 * LOOKS, &crowd[..120]), None);
        assert!(Looks::new().until_one_goes(5 * LOOKS, &crowd).is_some());
    }

    #[test]
    fn the_pcs_memory_and_handles_have_an_end_too() {
        let with = |id, pc, handles| (id, Seen { pc, handles, ..Seen::default() }, NOTHING);
        let mut looks = Looks::new();
        assert_eq!(looks.until_one_goes(5 * LOOKS, &[with(1, 4 * GIB, 100)]), None);
        let both = [with(1, 4 * GIB, 100), with(2, 5 * GIB, 100)];
        assert_eq!(
            looks.until_one_goes(5 * LOOKS, &both).unwrap().1,
            2,
            "and not the one that was there first"
        );
        assert!(looks.note(2, both[1].1, NOTHING).unwrap().starts_with("it has too much of the PC's memory"));
        looks.outside.gone(ProgramId(2));

        assert_eq!(looks.until_one_goes(5 * LOOKS, &[with(1, 0, 0x1_0000)]), None);
        // That many are nobody's, however busy the PC is.
        assert!(
            looks.note(1, with(1, 0, 0x1_0001).1, NOTHING).unwrap().starts_with("it has too many handles")
        );
        let mut looks = Looks::new();
        let mut crowd: Vec<_> = (2..7).map(|id| with(id, 0, 0xF000)).collect();
        crowd.push(with(1, 0, 0x1_0000));
        assert_eq!(looks.until_one_goes(5 * LOOKS, &crowd[1..5]), None);
        assert_eq!(looks.until_one_goes(9 * LOOKS, &crowd).unwrap().1, 1, "it has the most");
    }

    #[test]
    fn sections_have_an_end_too() {
        let with = |id, sections, known| (id, Seen { sections, ..Seen::default() }, known);
        assert_eq!(Looks::new().until_one_goes(5 * LOOKS, &[with(1, 4 * GIB, NOTHING)]), None);
        // The driver may have a game's memory in them, and a compositor every other program's pictures.
        let game = with(2, 12 * GIB, Known { card: 10 * GIB, opened: 0 });
        let compositor = with(3, 5 * GIB, Known { card: 0, opened: 4 * GIB });
        assert_eq!(Looks::new().until_one_goes(5 * LOOKS, &[game, compositor]), None);
        let mut looks = Looks::new();
        let beyond = with(1, 5 * GIB, NOTHING);
        assert_eq!(looks.until_one_goes(5 * LOOKS, &[beyond, game, compositor]).unwrap().1, 1);
        let why = looks.note(1, beyond.1, NOTHING).unwrap();
        assert!(why.starts_with("it has too much of the PC's memory in sections"), "{why}");
    }

    /// On Windows' own renderer, which works in software and counts its memory as a card does.
    #[test]
    fn windows_says_what_a_process_has_on_a_card() {
        const PIECE: u64 = 64 << 20;
        let this = this_process();
        // SAFETY: Windows makes each of these and counts who uses it.
        unsafe {
            let factory: IDXGIFactory4 = new_factory().unwrap().cast().unwrap();
            let adapter: IDXGIAdapter1 = factory.EnumWarpAdapter().unwrap();
            let luid = adapter.GetDesc1().unwrap().AdapterLuid;
            let device = new_device(&adapter).unwrap();
            let driver = Driver::new(Arc::new(Windows::load().unwrap()));
            let counts = Counts::on(driver, Luid { low: luid.LowPart, high: luid.HighPart });
            let before = counts.memory_of(this.as_handle()).unwrap();
            let heap = D3D12_HEAP_DESC {
                SizeInBytes: PIECE,
                Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
                ..Default::default()
            };
            let mut made: Option<ID3D12Heap> = None;
            device.CreateHeap(&heap, &mut made).unwrap();
            // Other tests may use the same renderer at the same time.
            assert!(counts.memory_of(this.as_handle()).unwrap() >= PIECE, "{before:#x} before");
            drop(made);
        }
    }

    /// Good for no more than to ask, as that has to do for a look. With `PROCESS_QUERY_LIMITED_INFORMATION` Windows
    /// doesn't say how much of a card's memory a process has.
    fn this_process() -> OwnedHandle {
        // SAFETY: Windows makes a handle for this to own, or none.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_INFORMATION, 0, GetCurrentProcessId());
            assert!(!handle.is_null());
            OwnedHandle::from_raw_handle(handle.cast())
        }
    }

    #[test]
    fn windows_says_what_a_process_has() {
        let this = this_process();
        let before = of_process(this.as_handle()).unwrap();
        let held = vec![1u8; 200 << 20];
        let after = of_process(this.as_handle()).unwrap();
        assert!(after.pc > 150 * MIB && before.handles > 0, "{before:?} {after:?}");
        drop(held);
    }

    /// It's enough to have a section, and nothing need be mapped or written.
    #[test]
    fn windows_says_what_a_process_has_in_sections() {
        let this = this_process();
        let before = of_process(this.as_handle()).unwrap().sections;
        let held = GuestMemory::new_shm(0, 200 << 20).unwrap();
        let after = of_process(this.as_handle()).unwrap().sections;
        assert!(after > 150 * MIB, "{before:#x} {after:#x}");
        drop(held);
    }
}
