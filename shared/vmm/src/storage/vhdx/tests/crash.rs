// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The power goes after each single write to the file. Of what was not yet on the disk some is there and some
//! isn't, sector by sector or a whole write at a time, and in no order, as a drive may do it.

use super::*;

const SECTOR: usize = 512;

/// What the guest did, and between which events of the file.
pub(super) enum Step {
    /// These bytes were there after it.
    Changed { began: usize, at: usize, now: Vec<u8> },
    /// Everything before it is saved.
    Flushed { ended: usize },
}

/// A run on a file, up to its end.
pub(super) struct Run {
    pub(super) start: Image,
    pub(super) events: Vec<Event>,
    pub(super) steps: Vec<Step>,
    pub(super) contents: Vec<u8>,
}

/// Does `count` small random things to a disk, and closes it.
pub(super) fn run(
    start: Image,
    contents: Vec<u8>,
    below: Option<&Arc<VhdxBackend>>,
    seed: u64,
    count: usize,
) -> Run {
    let file = Arc::new(Fake::new(start.clone()));
    let disk = open(&file, below).unwrap();
    let mut random = Random(seed);
    let mut model = contents.clone();
    let mut steps = Vec::new();
    for _ in 0..count {
        let began = file.event_count();
        let len = (random.below(24) + 1) * SECTOR;
        let (mut at, mut len) = (random.below((model.len() - len) / SECTOR) * SECTOR, len);
        match random.below(12) {
            0..6 => {
                let data = random.bytes(len);
                write(&disk, at, &data).unwrap();
                model[at..at + len].copy_from_slice(&data);
            }
            6..9 => {
                disk.flush().unwrap();
                steps.push(Step::Flushed { ended: file.event_count() });
                continue;
            }
            kind => {
                (at, len) = (at / M * M, M.min(model.len() - at / M * M));
                match kind {
                    9 => disk.discard(at as u64, len as u64).unwrap(),
                    _ => disk.write_zeroes(at as u64, len as u64, kind == 10).unwrap(),
                }
                model[at..at + len].copy_from_slice(&read(&disk, at, len));
            }
        }
        steps.push(Step::Changed { began, at, now: model[at..at + len].to_vec() });
    }
    drop(disk);
    Run { start, events: file.events(), steps, contents }
}

/// The drive a file is on, and what of the file has reached it.
pub(super) struct Drive<'a> {
    events: &'a [Event],
    /// Up to here it is known.
    done: usize,
    image: Image,
    /// Which writes a sync that failed has lost.
    lost: Random,
}

impl<'a> Drive<'a> {
    pub(super) fn new(start: Image, events: &'a [Event]) -> Self {
        Self { events, done: 0, image: start, lost: Random(events.len() as u64) }
    }

    /// What is there if the power goes after `count` events, no fewer than the last time: all up to the last
    /// sync, and of what follows each sector if `keep` says so, which is told its number in its write.
    pub(super) fn cut(&mut self, count: usize, keep: impl FnMut(usize) -> bool) -> Image {
        let events = self.events;
        let safe = events[..count].iter().rposition(|event| matches!(event, Event::Sync)).unwrap_or(0);
        for index in self.done..=safe {
            let image = std::mem::take(&mut self.image);
            self.image = match &events.get(index) {
                Some(Event::Sync) => put(image, &events[self.done..index], |_| true),
                Some(Event::Lost) => {
                    let mut there = false;
                    put(image, &events[self.done..index], |part| {
                        if part == 0 {
                            there = self.lost.below(3) == 0;
                        }
                        there
                    })
                }
                _ => {
                    self.image = image;
                    continue;
                }
            };
            self.done = index + 1;
        }
        put(self.image.clone(), &events[self.done.min(count)..count], keep)
    }
}

fn put(mut image: Image, events: &[Event], mut keep: impl FnMut(usize) -> bool) -> Image {
    for event in events {
        match event {
            Event::Write(at, data) => {
                for (part, sector) in data.chunks(SECTOR).enumerate() {
                    let at = at + (part * SECTOR) as u64;
                    // What is behind the end of the file is lost with its length.
                    if keep(part) && at < image.len {
                        image.write(at, sector);
                    }
                }
            }
            Event::Length(len) if keep(0) => image.len = *len,
            _ => {}
        }
    }
    image
}

impl Run {
    /// Each sector is as it was at the last flush that had ended, or as something later made it.
    fn check(&self, found: &[u8], count: usize, what: &str) {
        let mut saved = self.contents.clone();
        let flushed =
            self.steps.iter().rposition(|step| matches!(step, Step::Flushed { ended } if *ended <= count));
        let (before, after) = self.steps.split_at(flushed.unwrap_or(0));
        for step in before {
            if let Step::Changed { at, now, .. } = step {
                saved[*at..*at + now.len()].copy_from_slice(now);
            }
        }
        for (index, (found, saved)) in found.chunks(SECTOR).zip(saved.chunks(SECTOR)).enumerate() {
            if found == saved {
                continue;
            }
            let place = index * SECTOR;
            let later = after.iter().any(|step| match step {
                Step::Changed { began, at, now }
                    if *began < count && (*at..*at + now.len()).contains(&place) =>
                {
                    &now[place - at..][..SECTOR] == found
                }
                _ => false,
            });
            assert!(later, "{what}: the sector at {place:#x} is nothing that was ever there");
        }
    }

    /// Cuts the power after every event, and once more while the file is put right.
    fn cut_everywhere(&self, below: Option<&Arc<VhdxBackend>>, from: usize) {
        let mut random = Random(self.events.len() as u64);
        let mut drive = Drive::new(self.start.clone(), &self.events);
        for count in from..=self.events.len() {
            for way in 0..4 {
                let mut whole = false;
                let what = format!("cut after {count} of {}, way {way}", self.events.len());
                let image = drive.cut(count, |part| match way {
                    0 => true,
                    1 => false,
                    2 => random.below(3) != 0,
                    // A log entry can be there without the data that was written before it.
                    _ => {
                        if part == 0 {
                            whole = random.below(2) == 0;
                        }
                        whole
                    }
                });
                let file = Arc::new(Fake::new(image.clone()));
                let options = options(BlockFlushMode::None, true);
                let disk = open_with(&file, below, options).unwrap_or_else(|e| panic!("{what}: {e}"));
                let found = read(&disk, 0, self.contents.len());
                drop(disk);
                assert_eq!(file.event_count(), 0, "only read");
                self.check(&found, count, &what);
                if way >= 2 && random.below(2) == 0 {
                    continue;
                }

                let disk = open(&file, below).unwrap_or_else(|e| panic!("{what}: {e}"));
                drop(disk);
                let events = file.events();
                if events.is_empty() {
                    continue;
                }
                let count = random.below(events.len() + 1);
                let again = Drive::new(image, &events).cut(count, |_| random.below(2) == 0);
                let file = Arc::new(Fake::new(again));
                let disk = open(&file, below).unwrap_or_else(|e| panic!("{what}, and again: {e}"));
                assert_same(&read(&disk, 0, found.len()), &found, &what);
                // It can be written to as before.
                write(&disk, 0, &[0x33; SECTOR]).unwrap();
                disk.flush().unwrap();
                assert_same(&read(&disk, 0, SECTOR), &[0x33; SECTOR], &what);
            }
        }
    }
}

#[test]
fn a_power_cut_after_any_write_leaves_a_disk_with_all_that_was_flushed() {
    let maker = Maker::dynamic(3 * M, M, 512);
    run(Image::of(&maker.build()), vec![0; maker.disk], None, 1, 45).cut_everywhere(None, 0);
}

#[test]
fn a_power_cut_does_no_harm_to_a_disk_made_on_another() {
    let (maker, wanted, below, below_file) = on_every_state(512);
    run(Image::of(&maker.build()), wanted, Some(&below), 2, 25).cut_everywhere(Some(&below), 0);
    assert_eq!(below_file.event_count(), 0);
}

#[test]
fn a_power_cut_does_no_harm_once_the_log_has_gone_round() {
    let maker = Maker::dynamic(3 * M, M, 512);
    let file = Arc::new(Fake::new(Image::of(&maker.build())));
    let disk = open(&file, None).unwrap();
    let mut steps = Vec::new();
    // An entry with one page takes two of the log's 256, so the 129th is the first to start over.
    for round in 0..132 {
        let began = file.event_count();
        if round % 2 == 0 {
            write(&disk, M, &[round as u8 + 1; SECTOR]).unwrap();
        } else {
            disk.write_zeroes(M as u64, M as u64, true).unwrap();
        }
        steps.push(Step::Changed { began, at: M, now: read(&disk, M, M) });
        disk.flush().unwrap();
        steps.push(Step::Flushed { ended: file.event_count() });
    }
    drop(disk);
    let events = file.events();
    // Nothing before an entry may be done after it, and nothing after it before.
    let entry = |event: &Event| matches!(event, Event::Write(_, data) if data.starts_with(b"loge"));
    for three in events.windows(3).filter(|three| entry(&three[1])) {
        assert!(matches!(three, [Event::Sync, _, Event::Sync]));
    }
    let places: Vec<u64> = events
        .iter()
        .filter_map(|event| match event {
            Event::Write(at, data) if data.starts_with(b"loge") => Some(*at),
            _ => None,
        })
        .collect();
    assert!(places.len() == 132 && places[128] == maker::LOG as u64, "{places:?}");
    let run = Run { start: Image::of(&maker.build()), events, steps, contents: vec![0; maker.disk] };
    run.cut_everywhere(None, run.events.len() - 60);
}
