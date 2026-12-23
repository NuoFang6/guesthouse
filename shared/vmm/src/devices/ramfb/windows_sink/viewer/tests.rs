// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use std::io::Read;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::CompareObjectHandles;

use super::*;
use crate::os::pipe_tests::{Client, new_name};
use crate::os::{new_notify_event, serve_unbuffered_pipe};

/// How much of what it is told a viewer has read when it is sent away.
#[derive(Clone, Copy, Debug)]
enum Reads {
    Nothing,
    /// All but the last byte of the ring.
    Most,
    /// All of the ring, and what comes after it has not been written yet, or is not read.
    Ring {
        then_flush: bool,
    },
}

#[test]
fn handles_are_the_viewers_from_when_it_has_read_of_them() {
    for reads in
        [Reads::Nothing, Reads::Most, Reads::Ring { then_flush: false }, Reads::Ring { then_flush: true }]
    {
        let name = new_name();
        let mut end = serve_unbuffered_pipe(&name, 1).unwrap().remove(0);
        // This process is its own viewer.
        let mut client = Client::connect(&name);
        let started = Instant::now();
        while !end.accept().unwrap() {
            assert!(started.elapsed() < Duration::from_secs(30));
            thread::sleep(Duration::from_millis(1));
        }
        let mut viewer = Viewer::new(0, Some(end.client_process().unwrap()));
        // Events are as good as textures here.
        let objects: Vec<OwnedHandle> = (0..RING_SLOTS).map(|_| new_notify_event().unwrap()).collect();
        let raw: Vec<_> = objects.iter().map(|object| object.as_raw_handle() as RawObject).collect();
        viewer.give_ring(1, (640, 480, 0), &raw).unwrap();
        viewer.say(&Packet::NoPicture);
        let given = viewer.untold();
        assert_eq!(given.len(), RING_SLOTS);
        // SAFETY: Windows checks both. A number that something else has by now is not the same object.
        let is_there = |object: &OwnedHandle, given: u64| unsafe {
            CompareObjectHandles(object.as_raw_handle(), given as _) != 0
        };
        let there = || objects.iter().zip(&given).filter(|&(object, &given)| is_there(object, given)).count();
        assert_eq!(there(), RING_SLOTS);

        viewer.flush(&mut end).unwrap();
        let ring = viewer.unread[0].bytes.len();
        let read = match reads {
            Reads::Nothing => 0,
            Reads::Most => ring - 1,
            Reads::Ring { .. } => ring,
        };
        client.pipe.read_exact(&mut vec![0; read]).unwrap();
        if matches!(reads, Reads::Ring { then_flush: true }) {
            viewer.flush(&mut end).unwrap();
            assert_eq!(viewer.unread.len(), 1);
        }
        let all_read = end.hang_up();
        viewer.has_gone(all_read);
        let left = if matches!(reads, Reads::Ring { .. }) { RING_SLOTS } else { 0 };
        assert_eq!(there(), left, "{reads:?}");
        if left > 0 {
            // SAFETY: put here for this process, and nobody else's.
            given.iter().for_each(|&given| drop(unsafe { OwnedHandle::from_raw_handle(given as _) }));
        }
    }
}
