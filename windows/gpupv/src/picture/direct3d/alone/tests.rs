//! The step without a guest, on Windows' own program in the place of a card.

use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

fn alone(size: (u32, u32)) -> Alone {
    Alone::new(start(Screen::Warp).unwrap(), size).unwrap()
}

#[test]
fn a_small_one_and_then_a_desktop_a_hundred_times() {
    for (size, count) in [((64, 64), 1), ((1024, 768), 100)] {
        let mut alone = alone(size);
        let took: Vec<Duration> = (0..count).map(|_| alone.copy().unwrap()).collect();
        let (first, longest) = (took[0], took.iter().skip(1).max());
        eprintln!("{size:?}: the first took {first:?}, and the longest of the others {longest:?}");
    }
}

#[test]
fn the_largest_desktops_too() {
    for size in [(3840, 2160), (7680, 4320), (1366, 768), (1, 1)] {
        let mut alone = alone(size);
        for _ in 0..3 {
            let took = alone.copy().unwrap();
            eprintln!("{size:?} took {took:?}");
        }
    }
    assert!(Alone::new(start(Screen::Warp).unwrap(), (7681, 4320)).is_err_and(|e| e.contains("too large")));
    assert!(Alone::new(start(Screen::Warp).unwrap(), (0, 64)).is_err());
}

#[test]
fn a_wrong_byte_anywhere_is_found() {
    let mut alone = alone((64, 64));
    alone.copy().unwrap();
    let last = alone.wanted.len() - 1;
    // Before and behind the picture, and in it.
    for at in [0, last, 0x1000 + 77] {
        alone.memory()[at] ^= 1;
        assert!(alone.look().unwrap_err().contains(&format!("{at:#x}")));
        alone.memory()[at] ^= 1;
        alone.look().unwrap();
    }
}

#[test]
fn a_fence_that_never_comes_ends_it_for_good() {
    let is_endless = Arc::new(AtomicBool::new(false));
    let asks = Arc::clone(&is_endless);
    let holds: Holds = Arc::new(move || match asks.load(Ordering::Relaxed) {
        true => ScreensCopies::Endless,
        false => ScreensCopies::Made,
    });
    let mut alone = Alone::with(start(Screen::Warp).unwrap(), (64, 64), holds).unwrap();
    alone.copy().unwrap();
    is_endless.store(true, Ordering::Relaxed);
    let begun = Instant::now();
    assert!(alone.copy().unwrap_err().contains("the copy failed"));
    let took = begun.elapsed();
    assert!(took >= crate::copier::PATIENCE && took < 2 * PATIENCE, "{took:?}");
    assert!(alone.memory().iter().all(|&byte| byte == GUARD), "nothing was written");
    // Also when the card would be fine again.
    is_endless.store(false, Ordering::Relaxed);
    for _ in 0..3 {
        let begun = Instant::now();
        assert!(alone.copy().unwrap_err().contains("no copy was begun"));
        assert!(begun.elapsed() < PATIENCE);
    }
}

/// The surface is gone, and its handle is to something else.
#[test]
fn a_surface_that_is_gone_ends_it_too() {
    let mut alone = alone((64, 64));
    let gpu = Arc::get_mut(&mut alone.gpu);
    assert!(gpu.is_none(), "the copies have it too");
    let gone = Nobody {
        vendor: Vendor::Amd,
        card: warp().unwrap(),
        drawn: section(0x1000).unwrap(),
        memory: alone.gpu.memory.try_clone().unwrap(),
        bytes: alone.gpu.bytes,
        copier: Arc::clone(&alone.gpu.copier),
    };
    let gpu = Arc::new(gone);
    let log = Arc::new(Log::new(Arc::clone(&gpu) as _));
    alone.copies = Copies::new(Arc::clone(&gpu) as _, log, Arc::default()).unwrap();
    alone.gpu = gpu;
    assert!(alone.copy().unwrap_err().contains("the copy failed"));
    assert!(alone.copy().unwrap_err().contains("no copy was begun"));
    assert!(alone.memory().iter().all(|&byte| byte == GUARD));
}
