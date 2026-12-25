//! The lines with a stand-in at the VMM's ends of the pipes.

use super::*;
use guesthouse_folders::link::Frame;

const SOON: Duration = Duration::from_secs(20);

/// Lines to a VMM that is there, and its ends.
fn with_vmm(count: usize) -> (Arc<Lines>, Vec<Ends>) {
    let (ours, theirs) = (0..count).map(|_| pair().unwrap()).unzip();
    let lines = Arc::<Lines>::default();
    lines.are_now(ours).unwrap();
    (lines, theirs)
}

/// What the VMM hears next, but for the calls that are said again.
fn hears(ends: &Ends, last: &mut u32) -> (Kind, u32, Vec<u8>) {
    let mut data = Vec::new();
    loop {
        let Frame { kind, connection } = link::read(&ends.from, &mut data).unwrap().unwrap();
        if kind != Kind::Open || connection != *last {
            *last = connection;
            return (kind, connection, data);
        }
    }
}

fn until(what: &str, is_so: impl Fn() -> bool) {
    let end = Instant::now() + SOON;
    while !is_so() {
        assert!(Instant::now() < end, "{what}");
        thread::sleep(Duration::from_millis(1));
    }
}

fn dialled(lines: &Arc<Lines>, vmm: &Ends, last: &mut u32) -> (Box<dyn GuestSocket>, u32) {
    let dials = {
        let lines = Arc::clone(lines);
        thread::spawn(move || lines.dial().map_err(|error| error.to_string()))
    };
    let (kind, number, _) = hears(vmm, last);
    assert_eq!(kind, Kind::Open);
    link::write(&vmm.to, Kind::Open, number, &[]).unwrap();
    (dials.join().unwrap().unwrap(), number)
}

#[test]
fn a_connection_goes_both_ways_and_ends_from_either_side() {
    let (lines, ends) = with_vmm(1);
    let (vmm, mut last) = (&ends[0], 0);
    for by_the_guest in [false, true, false] {
        let (mut call, number) = dialled(&lines, vmm, &mut last);
        call.write_all(b"hello").unwrap();
        assert_eq!(hears(vmm, &mut last), (Kind::Data, number, b"hello".to_vec()));
        link::write(&vmm.to, Kind::Data, number, b"and back").unwrap();
        let mut heard = [0; 8];
        call.read_exact(&mut heard).unwrap();
        assert_eq!(&heard, b"and back");
        assert!(lines.dial().err().unwrap().to_string().contains("as many as"));
        let mut other = call.try_clone().unwrap();
        if by_the_guest {
            // The last that it wrote is still read.
            link::write(&vmm.to, Kind::Data, number, b"bye").unwrap();
            link::write(&vmm.to, Kind::Close, number, &[]).unwrap();
            let mut rest = Vec::new();
            call.read_to_end(&mut rest).unwrap();
            assert_eq!(rest, b"bye");
            call.close();
        } else {
            let reads = thread::spawn(move || other.read(&mut [0; 1]).unwrap());
            call.close();
            assert_eq!(reads.join().unwrap(), 0);
            assert_eq!(hears(vmm, &mut last), (Kind::Close, number, vec![]));
            // Not before the VMM is through with it.
            assert!(lines.dial().is_err());
            link::write(&vmm.to, Kind::Close, number, &[]).unwrap();
        }
        assert!(call.write(b"late").is_err());
        until("the line isn't free", || lines.lock()[0].lock().now == Now::Free);
    }
}

#[test]
fn a_guest_that_does_not_answer_is_given_up_on() {
    let (lines, ends) = with_vmm(1);
    let (vmm, mut last) = (&ends[0], 0);
    let line = Arc::clone(&lines.lock()[0]);
    let number = line.take().unwrap();
    let error = line.call(number, Duration::from_millis(250)).unwrap_err();
    assert!(error.to_string().contains("doesn't answer"), "{error}");
    assert_eq!(hears(vmm, &mut last), (Kind::Open, number, vec![]));
    assert_eq!(hears(vmm, &mut last), (Kind::Close, number, vec![]));
    // It took it just then, which is nothing to the next.
    link::write(&vmm.to, Kind::Open, number, &[]).unwrap();
    link::write(&vmm.to, Kind::Data, number, b"late").unwrap();
    link::write(&vmm.to, Kind::Close, number, &[]).unwrap();
    let (mut call, next) = dialled(&lines, vmm, &mut last);
    assert_eq!(next, number + 1);
    link::write(&vmm.to, Kind::Data, next, b"new").unwrap();
    let mut heard = [0; 3];
    call.read_exact(&mut heard).unwrap();
    assert_eq!(&heard, b"new");
}

/// However much the guest writes, it waits when nobody reads it, and nothing of it is lost.
#[test]
fn a_guest_that_writes_more_than_is_read_waits() {
    let (lines, mut ends) = with_vmm(1);
    let (mut call, number) = dialled(&lines, &ends[0], &mut 0);
    let line = Arc::clone(&lines.lock()[0]);
    let vmm = ends.remove(0);
    let part = [7; link::MOST];
    let writes = thread::spawn(move || {
        for _ in 0..64 {
            link::write(&vmm.to, Kind::Data, number, &part).unwrap();
        }
        link::write(&vmm.to, Kind::Close, number, &[]).unwrap();
        vmm
    });
    until("it isn't full", || line.lock().kept.len() + part.len() > MOST_KEPT);
    thread::sleep(Duration::from_millis(50));
    assert!(line.lock().kept.len() <= MOST_KEPT && !writes.is_finished());
    let mut read = Vec::new();
    call.read_to_end(&mut read).unwrap();
    assert!(read.len() == 64 * part.len() && read.iter().all(|byte| *byte == 7));
    drop(writes.join().unwrap());
}

/// The other line goes on meanwhile.
#[test]
fn a_line_is_free_again_once_the_guest_has_ended_its_connection() {
    let (lines, mut ends) = with_vmm(2);
    let line = Arc::clone(&lines.lock()[0]);
    let (mut call, number) = dialled(&lines, &ends[0], &mut 0);
    let mut other = call.try_clone().unwrap();
    let writes = thread::spawn(move || other.write_all(&[7; 1 << 20]).map_err(|error| error.kind()));
    let (_second, _) = dialled(&lines, &ends[1], &mut 0);
    assert!(lines.dial().err().unwrap().to_string().contains("as many as"));
    assert!(!writes.is_finished());
    let Ends { from, to } = ends.remove(0);
    link::write(&to, Kind::Close, number, &[]).unwrap();
    assert_eq!(call.read(&mut [0; 1]).unwrap(), 0);
    // The VMM passes over what is for a connection that has ended.
    thread::spawn(move || while let Ok(Some(_)) = link::read(&from, &mut Vec::new()) {});
    assert_eq!(writes.join().unwrap(), Err(ErrorKind::BrokenPipe));
    call.close();
    assert!(line.lock().now == Now::Free);
}

#[test]
fn all_of_it_ends_with_the_vmm_and_the_next_one_has_lines_of_its_own() {
    let (lines, ends) = with_vmm(2);
    let (mut call, _) = dialled(&lines, &ends[0], &mut 0);
    let waits = {
        let lines = Arc::clone(&lines);
        thread::spawn(move || lines.dial().err().unwrap().to_string())
    };
    assert_eq!(hears(&ends[1], &mut 0).0, Kind::Open);
    drop(ends);
    assert_eq!(call.read(&mut [0; 1]).unwrap(), 0);
    let why = waits.join().unwrap();
    assert!(why.contains("has stopped"), "{why}");
    let why = lines.dial().err().unwrap().to_string();
    assert!(why.contains("isn't running"), "{why}");
    let (ours, theirs) = pair().unwrap();
    lines.are_now(vec![ours]).unwrap();
    dialled(&lines, &theirs, &mut 0);
    call.close();
}
