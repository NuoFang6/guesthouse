// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What a pause does with the machine's disks, on every host.

use std::io;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use guesthouse_basics::awake::Awake;

use crate::pci::xhci::StickImage;
use crate::pci::{AhciPci, NvmePci};
use crate::storage::patience::Aside;
use crate::virtio::VirtioBlkDevice;

type Flush = Box<dyn FnOnce() -> io::Result<()> + Send>;

/// Waits for the writes the guest has asked for and flushes the disks, with the vCPUs stopped. Returns what
/// could not be flushed within `patience`, and why. Each disk has a thread of its own, so one that never
/// answers costs the others nothing. Nobody has to wait for that thread: all it does with guest memory is to read a
/// driver's doorbells, in memory that its disk keeps, and a later pause and the end of the machine flush for
/// themselves.
pub(in crate::machine) fn flush_disks<'a>(
    patience: Duration,
    nvme: impl Iterator<Item = &'a Arc<NvmePci>>,
    virtio: &[Arc<VirtioBlkDevice>],
    sata: &[Arc<AhciPci>],
    stick: Option<&Arc<StickImage>>,
) -> Vec<String> {
    let mut flushes: Vec<(String, Flush)> = Vec::new();
    for (index, disk) in nvme.enumerate() {
        let disk = Arc::clone(disk);
        flushes.push((format!("NVMe {index}"), Box::new(move || disk.sync(patience))));
    }
    for (index, disk) in virtio.iter().enumerate() {
        let disk = Arc::clone(disk);
        flushes.push((format!("virtio-blk {index}"), Box::new(move || disk.flush_sync(patience))));
    }
    for (index, disk) in sata.iter().enumerate() {
        let disk = Arc::clone(disk);
        flushes.push((format!("SATA disk {index}"), Box::new(move || disk.sync_disk(patience))));
    }

    if let Some(stick) = stick.cloned() {
        flushes.push(("USB stick".into(), Box::new(move || stick.sync())));
    }

    // What finds no thread is flushed here, which may take a while.
    let mut awake = Awake::default();
    awake.look(Instant::now());
    let aside = Aside::default();
    let mut answers = Vec::new();
    for (name, flush) in flushes {
        let answer = Arc::new(OnceLock::new());
        answers.push((name, Arc::clone(&answer)));
        aside.run("pause-flush", Duration::ZERO, move || {
            let _ = answer.set(flush());
        });
    }
    aside.wait(patience.saturating_sub(awake.look(Instant::now())));
    let failed = |(name, answer): &(String, Arc<OnceLock<io::Result<()>>>)| match answer.get() {
        Some(Ok(())) => None,
        Some(Err(e)) => Some(format!("flush {name} failed: {e}")),
        None => Some(format!("flush {name} failed: the disk has not answered")),
    };
    answers.iter().filter_map(failed).collect()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::storage::held_disk::{HeldDisk, until};
    use crate::virtio::blk::tests_waits::blk_with_a_write_under_way;

    #[test]
    fn a_pause_gives_up_on_all_dead_disks_in_the_time_of_one_and_flushes_the_others() {
        const PATIENCE: Duration = Duration::from_secs(1);
        let disks: [Arc<HeldDisk>; 3] = std::array::from_fn(|_| Arc::default());
        let holds = [disks[0].hold(), disks[1].hold()];
        let virtio = disks.each_ref().map(blk_with_a_write_under_way);
        // Goes before the devices, which wait for their disks.
        let _holds = holds;
        let asked = Instant::now();
        let errors = flush_disks(PATIENCE, std::iter::empty(), &virtio, &[], None);
        assert!(asked.elapsed() < 2 * PATIENCE, "{:?}", asked.elapsed());
        assert_eq!(errors.len(), 2, "{errors:?}");
        for (index, error) in errors.iter().enumerate() {
            assert!(error.starts_with(&format!("flush virtio-blk {index} failed: ")), "{error}");
        }
        assert_eq!(*disks[2].flushes.lock().unwrap(), [1]);
    }
    #[test]
    fn a_pause_gives_up_on_a_disk_that_does_not_end_its_flush_and_the_next_one_flushes_again() {
        const PATIENCE: Duration = Duration::from_millis(500);
        let disks: [Arc<HeldDisk>; 2] = std::array::from_fn(|_| Arc::default());
        let virtio = disks.each_ref().map(blk_with_a_write_under_way);
        until("the writes do not end", || disks.iter().all(|disk| disk.written.load(Ordering::Acquire) == 1));
        let hold = disks[0].hold_flushes();
        // The guest goes on in between, as far as the disk lets it.
        for _ in 0..2 {
            let asked = Instant::now();
            let errors = flush_disks(PATIENCE, std::iter::empty(), &virtio, &[], None);
            assert!(asked.elapsed() < 4 * PATIENCE, "{:?}", asked.elapsed());
            assert_eq!(errors, ["flush virtio-blk 0 failed: the disk has not answered"]);
        }
        assert_eq!(*disks[1].flushes.lock().unwrap(), [1, 1]);
        std::thread::scope(|scope| {
            // However long, as on a Mac.
            let pause = scope.spawn(|| flush_disks(Duration::MAX, std::iter::empty(), &virtio, &[], None));
            until("it is not asked again", || disks[0].flushes.lock().unwrap().len() == 3);
            let early = pause.is_finished();
            drop(hold);
            assert!(!early, "it says that it is flushed, and it is not");
            assert!(pause.join().unwrap().is_empty());
        });
    }
}
