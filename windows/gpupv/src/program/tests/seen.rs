//! Messages of a Windows guest that get a no. The program goes on after each.

use super::memory::reserve;
use super::*;
use crate::kernel::Call;
use crate::standin::{FOR_32_BITS, OF_A_SCREEN, OPENGL_32};

/// Whether the card can swap pictures by itself, and at which place it is on the host's bus. Both are about
/// the host. The program goes on with a no.
#[test]
fn questions_about_the_host_come_back_with_a_no() {
    let mut guest = Guest::new(Vendor::Amd);
    let before = guest.standin.questions().len();
    for (kind, size) in [(28, 4), (6, 12)] {
        let data = vec![0xA5; size];
        let ask = Message::new(Command::QueryAdapter).u32(0, kind).u32(4, size as u32).then(&data);
        let answer = guest.ask(&ask);
        assert_eq!((status_at(&answer, 0), &answer[4..]), (Status::NOT_SUPPORTED, data.as_slice()), "{kind}");
    }
    assert_eq!(guest.standin.questions().len(), before);
    assert_ne!(guest.device(), 0);
    guest.finish();
}

/// The guest's card has no screen, whatever this PC's has. Its Windows chooses by these answers how the pictures of
/// its windows are made.
#[test]
fn no_answer_of_this_pcs_about_a_screen_gets_to_a_guest() {
    for (vendor, linux) in [(Vendor::Amd, false), (Vendor::Amd, true), (Vendor::Nvidia, false)] {
        let mut guest = Guest::new(vendor);
        guest.linux = linux;
        let caps: [&[u32]; 2] = match vendor {
            Vendor::Amd => [&[0; 3], &[0]],
            Vendor::Nvidia => [&[400, 200, 0x1DF], &[0x30]],
        };
        let expected = [(5, [0, 31, 0].as_slice()), (17, caps[0]), (19, &[0]), (22, caps[1])];
        let expected = expected.into_iter().chain([(58, caps[0]), (59, caps[1])]);
        for ((kind, guests), (same, this_pcs)) in expected.zip(OF_A_SCREEN) {
            assert_eq!(kind, same);
            assert_ne!(guests, this_pcs, "{kind}: the test can't tell them apart");
            // Nothing the guest wrote comes back either.
            let size = 4 * guests.len();
            let ask = Message::new(Command::QueryAdapter).u32(0, kind as u32).u32(4, size as u32);
            let answer = guest.ask(&ask.then(&vec![0xA5; size]));
            let bytes: Vec<u8> = guests.iter().flat_map(|word| word.to_le_bytes()).collect();
            assert_eq!((status_at(&answer, 0), &answer[4..]), (Status::SUCCESS, &bytes[..]), "{kind}");
            let words =
                |all: &[u32]| all.iter().map(|word| format!("{word:#x}")).collect::<Vec<_>>().join(" ");
            let line = format!(
                "question {kind}, about how a picture gets to the screen: this PC says {} (0x0), and the guest \
                 gets {}",
                words(this_pcs),
                words(guests)
            );
            assert!(lock(&guest.program.session.pen.said).contains(&line), "{line}");
        }
        guest.finish();
    }
}

/// Asks which file the driver is, for this version of Direct3D or for OpenGL. Gives the name and what is after the room
/// for it.
fn drivers_file(guest: &mut Guest, version: Option<u32>) -> Result<(String, Vec<u8>), Status> {
    const ROOM: usize = 520;
    let first = version.map_or(Vec::new(), |version| version.to_le_bytes().to_vec());
    let (kind, after) = if version.is_some() { (1, 0) } else { (2, 8) };
    // What is answered here clears the room. For all others it's Windows that does, and the stand-in leaves it as it was.
    let filling = if guest.program.session.is_32_bit { 0xA5 } else { 0 };
    let data = [first.clone(), vec![filling; ROOM + after]].concat();
    let ask = Message::new(Command::QueryAdapter).u32(0, kind).u32(4, data.len() as u32);
    let answer = guest.ask(&ask.then(&data));
    let status = status_at(&answer, 0);
    let answer = &answer[4..];
    if status != Status::SUCCESS {
        assert_eq!(answer, data, "a no comes with the question alone");
        return Err(status);
    }
    assert_eq!(answer.len(), data.len());
    let (same, answer) = answer.split_at(first.len());
    assert_eq!(same, first);
    let (name, after) = answer.split_at(ROOM);
    let units: Vec<u16> = name.as_chunks::<2>().0.iter().map(|unit| u16::from_le_bytes(*unit)).collect();
    let end = units.iter().position(|unit| *unit == 0).unwrap();
    Ok((String::from_utf16(&units[..end]).unwrap(), after.to_vec()))
}

/// A 32-bit program can't load a file for 64 bits, and this process has 64 whatever the program has.
#[test]
fn a_32_bit_program_hears_of_the_drivers_files_for_32_bits() {
    for vendor in [Vendor::Amd, Vendor::Nvidia] {
        let mut guest = Guest::of_32_bits(vendor);
        for (version, name) in FOR_32_BITS.into_iter().enumerate() {
            let said = drivers_file(&mut guest, Some(version as u32));
            assert_eq!(said, Ok((name.to_owned(), vec![])));
        }
        let (name, version, flags) = OPENGL_32;
        let beside = vec![version, 0, 0, 0, flags, 0, 0, 0];
        assert_eq!(drivers_file(&mut guest, None), Ok((name.to_owned(), beside)));
        guest.finish();
    }
}

/// All others get Windows' own answer, and nothing else is looked up for them.
#[test]
fn a_64_bit_program_hears_of_the_same_files_as_ever() {
    let mut guest = Guest::new(Vendor::Amd);
    let before = guest.standin.questions().len();
    for version in 0..4 {
        assert_eq!(drivers_file(&mut guest, Some(version)).unwrap().0, "standin.dll");
    }
    assert_eq!(drivers_file(&mut guest, None).unwrap().0, "standin-gl.dll");
    let asked: Vec<i32> = guest.standin.questions()[before..].iter().map(|(kind, _)| *kind).collect();
    assert_eq!(asked, [1, 1, 1, 1, 2]);
    guest.finish();
}

/// The version is the guest's word. And a driver may have nothing for 32 bits.
#[test]
fn without_a_file_for_32_bits_the_answer_is_no() {
    let mut guest = Guest::of_32_bits(Vendor::Amd);
    for version in [4, 5, 0x8000_0000, u32::MAX] {
        assert_eq!(drivers_file(&mut guest, Some(version)), Err(Status::NOT_SUPPORTED), "{version}");
    }
    for version in [Some(2), None] {
        guest.standin.fail_next(Call::QueryAdapter, Status::NOT_FOUND);
        assert_eq!(drivers_file(&mut guest, version), Err(Status::NOT_SUPPORTED));
    }
    // The next question is answered as ever.
    assert_eq!(drivers_file(&mut guest, Some(2)).unwrap().0, FOR_32_BITS[2]);
    guest.finish();
}

/// Its kernel asks this once as it starts the card. Without an answer the guest has no card.
#[test]
fn the_guests_kernel_hears_that_the_card_is_one() {
    const HOW_MANY: u32 = 30;
    let mut guest = Guest::new(Vendor::Amd);
    let ask = Message::new(Command::QueryAdapter).u32(0, HOW_MANY).u32(4, 4).then(&[0; 4]);
    let answer = guest.ask(&ask);
    assert_eq!((status_at(&answer, 0), u32_at(&answer, 4)), (Status::SUCCESS, Ok(1)));
    guest.finish();
}

/// Three messages of the guest's kernel that aren't supported.
#[test]
fn unknown_messages_of_the_guests_kernel_get_a_no() {
    let mut guest = Guest::new(Vendor::Amd);
    for (number, bytes) in [(53, 8), (55, 0), (65, 8)] {
        let ask = Message::new(Command::Unknown(number)).then(&vec![1; bytes]);
        assert_eq!(guest.status(&ask), Status::NOT_SUPPORTED, "{number}");
    }
    assert_ne!(guest.device(), 0);
    guest.finish();
}

/// AMD's driver sets the same place aside for each of a program's devices. The second gets none there and takes
/// others. The first keeps its own.
#[test]
fn a_second_device_that_wants_the_same_addresses_leaves_the_first_ones_alone() {
    const PLACE: u64 = 0x1_0000_0000;
    const BYTES: u64 = 0x1_0000;
    let mut guest = Guest::new(Vendor::Amd);
    let (first, second) = (guest.device(), guest.device());
    let there = reserve(PLACE, BYTES).u64(16, PLACE).u64(24, 2 * PLACE);
    assert_eq!(u64_at(&guest.ask(&there), 0), Ok(PLACE));
    assert_eq!(guest.ask(&there), [0; 16], "a second time");
    let other = u64_at(&guest.ask(&reserve(0, BYTES)), 0).unwrap();
    assert!(![0, PLACE].contains(&other));

    let free = |base: u64| Message::new(Command::FreeGpuAddresses).u64(8, base).u64(16, BYTES);
    // The driver gives back as often as it asked, whatever the answer.
    guest.status(&free(0));
    assert_eq!(guest.status(&free(other)), Status::SUCCESS);
    assert_eq!(guest.ask(&there), [0; 16], "the first device has it still");
    assert_eq!(guest.status(&free(PLACE)), Status::SUCCESS);
    for device in [second, first] {
        assert_eq!(guest.status(&Message::new(Command::DestroyDevice).u32(0, device)), Status::SUCCESS);
    }
    guest.finish();
}

const DRIVER_ERROR: u32 = 0x8000_0006;
const GENERIC: u32 = 0x8000_0000;

fn give_up(device: u32, reason: u32) -> Message {
    Message::new(Command::MarkDeviceFailed).u32(0, device).u32(4, reason)
}

/// How often the VMM heard that the card failed, and how often that a driver gave up.
fn heard(guest: &Guest) -> (u64, u64) {
    assert!(guest.program.health().look());
    let window = &guest.window;
    (window.failures.load(Ordering::Relaxed), window.gave_up.load(Ordering::Relaxed))
}

/// Windows says that a device had a fault once its driver gives it up for its own sake, without any work.
#[test]
fn a_device_that_its_own_driver_gives_up_is_no_failure_of_the_card() {
    for reasons in [&[DRIVER_ERROR, GENERIC][..], &[GENERIC, DRIVER_ERROR], &[1]] {
        let mut guest = Guest::new(Vendor::Amd);
        let device = guest.device();
        for &reason in reasons {
            assert_eq!(guest.status(&give_up(device, reason)), Status::SUCCESS);
        }
        // The stand-in lets a device be for a reason that it doesn't know.
        let expected = if reasons == [1] { (0, 0) } else { (0, 1) };
        assert_eq!(heard(&guest), expected, "{reasons:x?}");
        assert!(!guest.standin.calls().contains(&Call::Submit));
        guest.finish();
    }
}

/// Failed work counts whether it failed before the device was given up or after.
#[test]
fn a_device_that_is_given_up_still_tells_of_failed_work() {
    use windows_sys::Wdk::Graphics::Direct3D as d3d;
    const HUNG: i32 = d3d::D3DKMT_DEVICEEXECUTION_HUNG;
    const FAULT: i32 = d3d::D3DKMT_DEVICEEXECUTION_ERROR_DMAFAULT;
    const PAGE_FAULT: i32 = d3d::D3DKMT_DEVICEEXECUTION_ERROR_DMAPAGEFAULT;
    let mut guest = Guest::new(Vendor::Amd);
    let mut expected = (0, 0);
    for state in [HUNG, FAULT, PAGE_FAULT] {
        let device = guest.device();
        guest.standin.stop_device(device, state);
        assert_eq!(guest.status(&give_up(device, DRIVER_ERROR)), Status::SUCCESS);
        expected.0 += 1;
        assert_eq!(heard(&guest), expected, "{state} before");
    }
    for state in [HUNG, PAGE_FAULT] {
        let device = guest.device();
        assert_eq!(guest.status(&give_up(device, DRIVER_ERROR)), Status::SUCCESS);
        expected.1 += 1;
        assert_eq!(heard(&guest), expected);
        guest.standin.stop_device(device, state);
        expected.0 += 1;
        assert_eq!(heard(&guest), expected, "{state} after");
    }
    guest.finish();
}

/// After a mark that has no effect the device goes on working, and later failures count.
#[test]
fn a_failure_after_a_mark_without_effect_counts() {
    let mut guest = Guest::new(Vendor::Amd);
    let (refused, unknown, given_up) = (guest.device(), guest.device(), guest.device());
    guest.standin.fail_next(Call::MarkDeviceFailed, Status::INVALID_PARAMETER);
    assert_eq!(guest.status(&give_up(refused, DRIVER_ERROR)), Status::INVALID_PARAMETER);
    assert_eq!(guest.status(&give_up(unknown, 1)), Status::SUCCESS);
    assert_eq!(heard(&guest), (0, 0));
    for (count, device) in [(1, refused), (2, unknown)] {
        guest.standin.stop_device(device, 6);
        assert_eq!(heard(&guest), (count, 0));
    }
    // And one that is given up gets no more work.
    let context = guest.context(given_up);
    assert_eq!(guest.status(&give_up(given_up, DRIVER_ERROR)), Status::SUCCESS);
    assert_eq!(guest.status(&submit(context, &empty_work())), Status::INVALID_PARAMETER);
    assert!(!guest.standin.calls().contains(&Call::Submit));
    guest.finish();
}

/// Work that isn't done when its device is given up has some time, and counts if it fails.
#[test]
fn a_device_that_is_given_up_in_the_middle_of_its_work_counts() {
    let mut guest = Guest::new(Vendor::Amd);
    let (done, busy) = (guest.device(), guest.device());
    let [quick, slow] = [done, busy].map(|device| guest.context(device));
    assert_eq!(guest.status(&submit(quick, &empty_work())), Status::SUCCESS);
    assert_eq!(guest.status(&give_up(done, DRIVER_ERROR)), Status::SUCCESS);
    assert_eq!(heard(&guest), (0, 1), "its work was done");
    guest.standin.hold_work(true);
    assert_eq!(guest.status(&submit(slow, &empty_work())), Status::SUCCESS);
    assert_eq!(guest.status(&give_up(busy, DRIVER_ERROR)), Status::SUCCESS);
    assert_eq!(heard(&guest), (1, 1));
    guest.standin.hold_work(false);

    // The same after its context was destroyed: the work has its time then too.
    let quick = guest.device();
    let context = guest.context(quick);
    assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS);
    assert_eq!(guest.status(&Message::new(Command::DestroyContext).u32(0, context)), Status::SUCCESS);
    let standin = Arc::clone(&guest.standin);
    let fault = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(1));
        standin.stop_device(quick, 6);
    });
    assert_eq!(guest.status(&give_up(quick, DRIVER_ERROR)), Status::SUCCESS);
    fault.join().unwrap();
    assert_eq!(heard(&guest), (2, 1));
    guest.finish();
}
