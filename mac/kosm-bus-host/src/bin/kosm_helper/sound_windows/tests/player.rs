// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! When the player ends, and how much it reads. That it does so in its jail is tried in `tests/`.

use super::super::player::{Allowance, listen, play};
use super::*;
use kosm_bus_host::sound_player::End;

/// A speaker that is there for as long as the test says, and takes its samples at once.
struct Speakers {
    signals: Arc<Signals>,
    is_there: Arc<AtomicBool>,
    heard: Arc<Mutex<Vec<u8>>>,
}

impl Stream for Speakers {
    fn rest(&mut self) -> bool {
        true
    }

    fn go_on(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn exchange(&mut self, with: &mut dyn FnMut(&mut [u8])) -> Result<(), String> {
        if !self.is_there.load(Ordering::SeqCst) {
            return Err("it is gone".into());
        }
        let mut samples = [0; PERIOD_FRAMES * FRAME_BYTES];
        with(&mut samples);
        self.heard.lock().unwrap().extend_from_slice(&samples);
        thread::sleep(Duration::from_millis(1));
        self.signals.ready.set();
        Ok(())
    }
}

struct Playing {
    ring: Arc<Ring>,
    signals: Arc<Signals>,
    is_there: Arc<AtomicBool>,
    heard: Arc<Mutex<Vec<u8>>>,
    running: JoinHandle<End>,
}

fn playing(lingers: Duration, stays: Duration) -> Playing {
    let (ring, signals) = (Arc::new(Ring::new()), Arc::new(Signals::new(lingers).unwrap()));
    let (is_there, heard) = (Arc::new(AtomicBool::new(true)), Arc::<Mutex<Vec<u8>>>::default());
    let stream = Speakers {
        signals: Arc::clone(&signals),
        is_there: Arc::clone(&is_there),
        heard: Arc::clone(&heard),
    };
    let running = {
        let (ring, signals) = (Arc::clone(&ring), Arc::clone(&signals));
        thread::spawn(move || play(stream, ring, &signals, stays))
    };
    Playing { ring, signals, is_there, heard, running }
}

const LONG: Duration = Duration::from_secs(60);
const SHORT: Duration = Duration::from_millis(50);

#[test]
fn a_player_ends_with_its_speaker_with_the_machine_and_after_a_long_silence() {
    let is = playing(LONG, LONG);
    is.ring.write(&[9; 4 * RATE / 10 * FRAME_BYTES / 4]);
    let until = Instant::now() + LONG;
    while !is.heard.lock().unwrap().contains(&9) {
        assert!(Instant::now() < until, "nothing is heard");
        thread::sleep(Duration::from_millis(1));
    }
    is.is_there.store(false, Ordering::SeqCst);
    assert_eq!(is.running.join().unwrap(), End::NoLongerThere);

    let is = playing(LONG, LONG);
    is.signals.end();
    assert_eq!(is.running.join().unwrap(), End::Machine);

    let started = Instant::now();
    assert_eq!(playing(SHORT, SHORT).running.join().unwrap(), End::Silence);
    assert!((SHORT * 2..LONG).contains(&started.elapsed()), "{:?}", started.elapsed());
}

#[test]
fn what_a_guest_plays_is_read_at_once_and_what_is_far_more_is_not() {
    let started = Instant::now();
    // Ten seconds of what guests send, down to a third of a millisecond at a time.
    for size in [LONGEST_PACKET, 1920, 64] {
        let mut allowance = Allowance::new(started);
        for at in 0..10 * RATE * FRAME_BYTES / size {
            let now = started + Duration::from_micros((at * size * 1_000_000 / (RATE * FRAME_BYTES)) as u64);
            assert_eq!(allowance.take(size, now), Duration::ZERO, "{size}, {at}");
        }
    }
    // As much as there is to read, for ten seconds: no more than four times that, and what comes at once.
    for size in [LONGEST_PACKET, 1] {
        let (mut allowance, mut now, mut read) = (Allowance::new(started), started, 0);
        while now < started + Duration::from_secs(10) {
            now += allowance.take(size, now) + Duration::from_nanos(100);
            read += size;
        }
        assert!(read <= 41 * RATE * FRAME_BYTES, "{size}: {read}");
    }
}

#[test]
fn only_whole_frames_of_sound_are_played_and_a_longer_packet_is_the_end() {
    let (served, vmm) = pipe("listen");
    let (ring, signals) = (Arc::new(Ring::new()), Arc::new(Signals::new(LONG).unwrap()));
    let odd: [&[u8]; 6] =
        [&[0; HEADER], &[PLAY], &[PLAY, 0, 0, 0], &[PLAY, 0, 0, 0, 1, 2, 3], &[RECORD, 0, 0, 0], &[77; 500]];
    for packet in odd {
        assert!(vmm.send(packet).unwrap());
    }
    let listening = {
        let (ring, signals) = (Arc::clone(&ring), Arc::clone(&signals));
        thread::spawn(move || listen(&served, &ring, &signals))
    };
    let until = Instant::now() + LONG;
    vmm.send(&[PLAY, 0, 0, 0, 1, 2, 3, 4, 5]).unwrap();
    while ring.waiting() == 0 {
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(1));
    }
    let mut samples = [0; 2 * FRAME_BYTES];
    assert_eq!((ring.read(&mut samples), samples), (1, [1, 2, 3, 4, 0, 0, 0, 0]));
    vmm.send(&[PLAY; LONGEST_PACKET + 1]).unwrap();
    assert!(listening.join().unwrap().unwrap_err().contains("can't be read"));
}
