//! What the guest writes, from the file that the VMM keeps to a size.

use super::*;
use crate::windows::native_vmm::console::left_out_at;

/// The VMM's own log, which keeps its start when it's full, and goes on behind that.
#[test]
fn what_the_guest_writes_once_its_log_was_cut_is_shown_too() {
    use guesthouse_vmm::devices::capped_log::CappedLog;
    use std::io::Write;

    let folder = Folder::new("cut");
    let path = folder.path("console.log");
    const MOST: u64 = 4096;
    let mut log = CappedLog::start(&path, MOST).unwrap();
    let over = Arc::new(AtomicBool::new(false));
    let following = Following { file: fs::File::open(&path).unwrap(), over: Arc::clone(&over) };
    let watched = Watched::default();
    let sink = Arc::clone(&watched.kept);
    let reads = thread::spawn(move || {
        read_guest(following, false, &mut |_: &str| (), sink.as_ref(), &GuestCtl::new())
    });
    let line = |number: usize| format!("line {number:04}");
    let (mut cuts, mut size) = (0, 0);
    for number in 0..800 {
        let next = format!("{}\n", line(number));
        // What isn't read by the time of a cut is gone with it, so that is waited for.
        let is_cut = size + next.len() as u64 > MOST;
        if number > 0 && (is_cut || number % 50 == 0) {
            let last = Event::Guest(line(number - 1));
            until("a line is never shown", || watched.said(&last));
        }
        log.write_all(next.as_bytes()).unwrap();
        size = fs::metadata(&path).unwrap().len();
        cuts += usize::from(is_cut);
    }
    let last = Event::Guest(line(799));
    until("the last line is never shown", || watched.said(&last));
    over.store(true, Ordering::SeqCst);
    reads.join().unwrap();
    assert!(cuts > 1, "it was cut {cuts} times");
    let said = watched.log();
    let shown: Vec<String> = said
        .into_iter()
        .filter_map(|event| if let Event::Guest(said) = event { Some(said) } else { None })
        .filter(|said| said.starts_with("line "))
        .collect();
    assert_eq!(shown, (0..800).map(line).collect::<Vec<_>>(), "each once, in order");
}

/// Three parts long, and the words lie across the end of one.
#[test]
fn the_words_are_found_wherever_they_are() {
    let folder = Folder::new("words");
    let path = folder.path("console.log");
    let words =
        b"\n[Guesthouse: this log reached its size, so what came between here and its start was left out.]\n";
    for at in [0, 5, (1 << 20) - 40, (1 << 20) - 1, 1 << 20, (2 << 20) + 7] {
        let mut log = vec![b'x'; at];
        log.extend(words);
        log.extend(b"goes on");
        fs::write(&path, &log).unwrap();
        assert_eq!(left_out_at(&mut fs::File::open(&path).unwrap()).unwrap(), Some(at as u64));
    }
    fs::write(&path, &words[..words.len() - 2]).unwrap();
    assert_eq!(left_out_at(&mut fs::File::open(&path).unwrap()).unwrap(), None);
}
