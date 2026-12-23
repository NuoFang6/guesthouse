// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use std::io::{Read, Seek, SeekFrom, Write};

use super::*;
use crate::os::{AsRawObject, EventPoller, punch_hole_file};

const SOON: Option<Duration> = Some(Duration::from_secs(5));

#[test]
fn a_poller_tells_which_events_are_signaled_until_they_are_taken() {
    let poller = EventPoller::new().unwrap();
    let events: Vec<_> = (0..MAX_POLLED_EVENTS).map(|_| new_notify_event().unwrap()).collect();
    for (token, event) in events.iter().enumerate() {
        poller.register(event.as_raw_object(), token as u64, true, false).unwrap();
    }
    let one_more = new_notify_event().unwrap();
    assert!(poller.register(one_more.as_raw_object(), 99, true, false).is_err(), "there is no room");

    let mut seen = [PollEvent::default(); MAX_POLLED_EVENTS];
    let wanted = [3, 40, MAX_POLLED_EVENTS - 1];
    for at in wanted {
        signal_event(events[at].as_raw_object()).unwrap();
        signal_event(events[at].as_raw_object()).unwrap();
    }
    for _ in 0..2 {
        let count = poller.wait(&mut seen, SOON).unwrap();
        let mut tokens: Vec<_> = seen[..count].iter().map(|event| event.token as usize).collect();
        tokens.sort_unstable();
        assert_eq!(tokens, wanted);
        assert!(seen[..count].iter().all(|event| event.readable && !event.writable));
    }
    for at in wanted {
        assert!(take_event(events[at].as_raw_object()));
        assert!(!take_event(events[at].as_raw_object()), "twice signaled is once taken");
    }
    assert_eq!(poller.wait(&mut seen, Some(Duration::ZERO)).unwrap(), 0);
}

#[test]
fn a_wait_under_way_hears_of_an_event_that_comes_later() {
    let poller = Arc::new(EventPoller::new().unwrap());
    let waiting = Arc::clone(&poller);
    let waiter = std::thread::spawn(move || {
        let mut seen = [PollEvent::default(); 4];
        let count = waiting.wait(&mut seen, SOON).unwrap();
        seen[..count].iter().map(|event| event.token).collect::<Vec<_>>()
    });
    std::thread::sleep(Duration::from_millis(50));
    let event = new_notify_event().unwrap();
    signal_event(event.as_raw_object()).unwrap();
    poller.register(event.as_raw_object(), 8, true, false).unwrap();
    // The poller has a handle of its own.
    drop(event);
    assert_eq!(waiter.join().unwrap(), [8]);
}

#[test]
fn an_event_that_got_a_closed_ones_number_is_waited_on() {
    let poller = EventPoller::new().unwrap();
    // Windows gives a number out again soon, but another test may be quicker to take it.
    for _ in 0..1000 {
        let closed = new_notify_event().unwrap();
        let raw = closed.as_raw_object();
        poller.register(raw, 1, true, false).unwrap();
        drop(closed);
        let event = new_notify_event().unwrap();
        if event.as_raw_object() != raw {
            poller.deregister(raw).unwrap();
            continue;
        }
        poller.modify(raw, 2, true, false).unwrap();
        signal_event(raw).unwrap();
        let mut seen = [PollEvent::default(); 2];
        assert_eq!(poller.wait(&mut seen, SOON).unwrap(), 1);
        assert_eq!(seen[0].token, 2);
        return;
    }
    panic!("no number was given out twice");
}

#[test]
fn a_hole_takes_no_space() {
    const M: usize = 1 << 20;
    let allocated = |file: &File| {
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_STANDARD_INFO, FileStandardInfo, GetFileInformationByHandleEx,
        };
        // SAFETY: plain numbers, filled in by the call that is given their size.
        unsafe {
            let mut info: FILE_STANDARD_INFO = core::mem::zeroed();
            let size = size_of_val(&info) as u32;
            let place = (&raw mut info).cast();
            assert_ne!(
                GetFileInformationByHandleEx(file.as_raw_handle().cast(), FileStandardInfo, place, size),
                0
            );
            info.AllocationSize as usize
        }
    };

    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&vec![0xaa; 4 * M]).unwrap();
    assert!(allocated(&file) >= 4 * M);
    assert!(punch_hole_file(file.as_raw_object(), M as u64, 2 * M as u64).unwrap());
    assert!(allocated(&file) <= 3 * M, "{}", allocated(&file));

    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(0)).unwrap();
    file.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes.len(), 4 * M);
    assert!(bytes[M..3 * M].iter().all(|&byte| byte == 0));
    assert!(bytes[..M].iter().chain(&bytes[3 * M..]).all(|&byte| byte == 0xaa));
}

#[test]
fn a_thread_that_works_is_seen_to() {
    let before = current_thread_cpu_ns();
    let end = Instant::now() + Duration::from_millis(100);
    while Instant::now() < end {
        std::hint::spin_loop();
    }
    assert!(current_thread_cpu_ns() > before);
    // No place on Earth is further from UTC.
    assert!(local_time_offset_secs().abs() <= 14 * 3600);
}
