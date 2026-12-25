//! What NVIDIA's data for a context names of its program's.

use guesthouse_messages::queue::CreateContext;

use super::*;
use crate::kernel::Call;

const PRIVATE: usize = CreateContext::PRIVATE;
/// The guest's own numbers in [`nvidias_context`], which mean nothing here.
const GUESTS: [(usize, u64); 4] = [(0xC40, 0x1A2C), (0xC48, 0x7_0004), (0xC50, 0x7_0008), (0xC58, 0x7_000C)];

/// Data in the form that Direct3D's contexts have, or in the other one that is known.
pub fn nvidias_context(version: u32, bytes: usize) -> Vec<u8> {
    let mut data = vec![0; bytes];
    data[..4].copy_from_slice(b"ADVN");
    set_u32(&mut data, 4, version);
    set_u32(&mut data, 8, bytes as u32);
    if version == 0x10000 && bytes == 3204 {
        for (at, number) in GUESTS {
            data[at..at + 8].copy_from_slice(&number.to_le_bytes());
        }
    }
    if version == 0x10004 && bytes == 3573 {
        data[0xDC4..0xDD8].fill(0xFF);
    }
    data
}

fn made(guest: &mut Guest, device: u32, data: &[u8]) -> (u32, Vec<u8>) {
    let answer = guest.ask(&create_context(device, data));
    (u32_at(&answer, HEADER_SIZE).unwrap(), answer[PRIVATE..][..data.len()].to_vec())
}

/// The stand-in calls it wrong if it gets a number that isn't this process' own.
#[test]
fn the_driver_gets_ours_and_the_guest_its_own_back() {
    let mut guest = Guest::new(Vendor::Nvidia);
    let device = guest.device();
    let data = nvidias_context(0x10000, 3204);
    for _ in 0..3 {
        let (context, mut answer) = made(&mut guest, device, &data);
        assert_ne!(context, 0);
        // The driver's own word gets to the guest.
        assert_eq!(u32_at(&answer, 0x20), Ok(0x600D));
        set_u32(&mut answer, 0x20, 0);
        assert!(answer == data, "something else than the driver's word has changed");
    }
    // One that names no event has none here either.
    let mut none = data;
    none[0xC50..0xC58].fill(0);
    let (context, answer) = made(&mut guest, device, &none);
    assert_ne!(context, 0);
    assert_eq!((&answer[0xC40..0xC60], guest.standin.events()), (&none[0xC40..0xC60], 2));
    let gone = Message::new(Command::DestroyContext).u32(0, context);
    assert_eq!(guest.status(&gone), Status::SUCCESS);
    guest.finish();
}

#[test]
fn a_form_without_names_and_no_data_go_as_they_are() {
    let mut guest = Guest::new(Vendor::Nvidia);
    let device = guest.device();
    for data in [nvidias_context(0x10004, 3573), Vec::new()] {
        assert_ne!(made(&mut guest, device, &data).0, 0);
    }
    guest.finish();
}

#[test]
fn a_form_that_isnt_known_never_gets_to_the_driver() {
    let mut guest = Guest::new(Vendor::Nvidia);
    let device = guest.device();
    let good = nvidias_context(0x10000, 3204);
    let changed = |at: usize, value: u32| {
        let mut data = good.clone();
        set_u32(&mut data, at, value);
        data
    };
    let filled = |at: usize| {
        let mut data = nvidias_context(0x10004, 3573);
        data[at] = 4;
        data
    };
    let refused = [
        changed(0, 0),
        changed(4, 0x10001),
        changed(4, 0x10004),
        changed(8, 3200),
        nvidias_context(0x10000, 3200),
        nvidias_context(0x10000, 3208),
        nvidias_context(0x10000, 3573),
        nvidias_context(0x10004, 3204),
        good[..8].to_vec(),
        context_data(),
        // The first and the last that are to be empty, and one between.
        filled(0xDC4),
        filled(0xDD0),
        filled(0xDD7),
    ];
    for data in refused {
        let (context, answer) = made(&mut guest, device, &data);
        assert!(context == 0 && answer == data, "{} bytes", data.len());
    }
    assert!(!guest.standin.calls().contains(&Call::CreateContext));
    guest.finish();
}
