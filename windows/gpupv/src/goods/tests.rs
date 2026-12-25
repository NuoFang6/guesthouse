use std::sync::atomic::{AtomicU64, Ordering};

use guesthouse_messages::notice::Notice;

use super::*;

const AT_ONCE: u64 = Goods::Memory.at_once();

/// A VMM that has so much left for this program, and counts the questions.
#[derive(Default)]
struct Vmm {
    left: AtomicU64,
    asked: AtomicU64,
}

impl Link for Vmm {
    fn take(&self, goods: Goods, amount: u64) -> Option<u64> {
        self.asked.fetch_add(1, Ordering::Relaxed);
        let left = self.left.load(Ordering::Relaxed);
        let given = amount.next_multiple_of(goods.at_once()).min(left);
        (given >= amount).then(|| {
            self.left.fetch_sub(given, Ordering::Relaxed);
            given
        })
    }

    fn left(&self, _goods: Goods) -> u64 {
        self.left.load(Ordering::Relaxed)
    }

    fn give_back(&self, _goods: Goods, amount: u64) {
        self.left.fetch_add(amount, Ordering::Relaxed);
    }

    fn show(&self, _address: usize, _bytes: u64, _writable: bool) -> Option<u64> {
        None
    }

    fn hide(&self, _at: u64) {}

    fn notice(&self, _notice: Notice) {}

    fn rang(&self, _object: u32) {}

    fn let_go(&self, _number: u32) {}

    fn unmade(&self, _resource: u64) {}

    fn held(&self, _record: &[u8]) {}

    fn work_failed(&self) {}
    fn gave_up(&self) {}

    fn stuck(&self, _why: &str) {}

    fn tell(&self, _bytes: &[u8]) {}
}

#[test]
fn small_things_dont_ask_each_time_and_nothing_is_lost() {
    let vmm = Arc::new(Vmm::default());
    vmm.left.store(3 * AT_ONCE, Ordering::Relaxed);
    let purse = Purse::new(Arc::clone(&vmm) as _);
    let small: Vec<Taken> = (0..64).map(|_| purse.take(Goods::Memory, AT_ONCE / 64).unwrap()).collect();
    assert_eq!((vmm.asked.load(Ordering::Relaxed), vmm.left.load(Ordering::Relaxed)), (1, 2 * AT_ONCE));
    let large = purse.take(Goods::Memory, 2 * AT_ONCE).unwrap();
    assert_eq!(purse.reach(Goods::Memory), 3 * AT_ONCE);
    assert!(!purse.has_left(Goods::Memory));
    assert!(purse.take(Goods::Memory, 1).is_none());
    // What this process has itself is used before more is asked for.
    drop(small);
    assert!(purse.has_left(Goods::Memory));
    assert!(purse.take(Goods::Memory, AT_ONCE).is_some());
    assert!(purse.take(Goods::Memory, AT_ONCE + 1).is_none());
    drop(large);
    // It keeps a little for the next one.
    assert_eq!(purse.used(Goods::Memory), 0);
    assert_eq!(vmm.left.load(Ordering::Relaxed), 2 * AT_ONCE);
    assert!(purse.take(Goods::Memory, u64::MAX).is_none());
}
