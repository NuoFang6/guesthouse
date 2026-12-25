use super::amd::{Amd, DESCRIPTION_SIZE, family, private_data};
use super::nvidia::Nvidia;
use super::*;
use private_data::adapter::*;
use private_data::allocation::sample::{Builder, surface, wrapped};
use private_data::bytes::{dword, index_xor_sum, put_dword};

fn adapter_answer() -> Vec<u8> {
    let mut answer = vec![0; HEADER_SIZE + BLOCK_SIZE];
    let block = &mut answer[HEADER_SIZE..];
    put_dword(block, MAJOR_VERSION, BLOCK_VERSION.0);
    put_dword(block, MINOR_VERSION, BLOCK_VERSION.1);
    put_dword(block, SYSTEM_FLAGS, 8);
    let sum = index_xor_sum(block, BLOCK_SIZE / 4, CHECKSUM);
    put_dword(block, CHECKSUM, sum);
    answer
}

#[test]
fn a_vendor_is_known_by_its_number_on_the_bus() {
    assert_eq!(Vendor::from_pci(0x1002), Some(Vendor::Amd));
    assert_eq!(Vendor::from_pci(0x10DE), Some(Vendor::Nvidia));
    assert_eq!(Vendor::from_pci(0x8086), None);
}

#[test]
fn only_the_vendor_that_doesnt_work_yet_is_called_that() {
    assert_eq!(Vendor::Amd.caution(), "");
    assert_eq!(Vendor::Nvidia.caution(), " (only tried on one card so far)");
}

#[test]
fn amds_driver_hears_of_the_virtual_machine_and_the_sum_holds() {
    let mut answer = adapter_answer();
    assert_eq!(Amd::default().tell_of_virtual_machine(&mut answer), Told::Yes);
    let block = &answer[HEADER_SIZE..];
    assert_eq!(dword(block, SYSTEM_FLAGS), Some(8 | SYSTEM_IN_VIRTUAL_MACHINE));
    assert_eq!(dword(block, CHECKSUM), Some(index_xor_sum(block, BLOCK_SIZE / 4, CHECKSUM)));
}

#[test]
fn an_answer_of_another_form_is_said_to_be_one_and_left_alone() {
    let mut newer = adapter_answer();
    put_dword(&mut newer[HEADER_SIZE..], MINOR_VERSION, BLOCK_VERSION.1 + 1);
    let mut longer = adapter_answer();
    longer.push(0);
    let mut wrong_sum = adapter_answer();
    wrong_sum[HEADER_SIZE + 0x100] ^= 1;
    for mut answer in [newer, longer, wrong_sum] {
        let before = answer.clone();
        assert_eq!(Amd::default().tell_of_virtual_machine(&mut answer), Told::UnknownForm);
        assert!(answer == before, "nothing was changed");
    }
}

/// Answers may be shorter than the whole description: the header alone, or with some of its records.
#[test]
fn amds_smaller_answers_have_no_flag_and_stay_as_they_are() {
    for more in [0, DIRECTORY_SIZE, 0x203, ADAPTER_RECORD_SIZE] {
        let mut answer = vec![0x5A; HEADER_SIZE + more];
        assert_eq!(Amd::default().tell_of_virtual_machine(&mut answer), Told::NoPlace);
        assert!(answer.iter().all(|&byte| byte == 0x5A));
    }
    assert_eq!(
        Amd::default().tell_of_virtual_machine(&mut [0; HEADER_SIZE + CHECKSUM + 4]),
        Told::UnknownForm
    );
}

#[test]
fn amds_private_data_is_checked_and_gives_the_size() {
    let good = Builder { surfaces: vec![surface(64, 64, 0)], size: 0x30000, ..Default::default() }.build();
    let amd = Amd::default();
    assert_eq!(amd.allocation(&good, &nothing_odd), Ok(Some(0x30000)));
    assert!(amd.allocation(&good[..good.len() - 1], &nothing_odd).is_err());
    assert!(amd.allocation(&[], &nothing_odd).is_err());
    assert!(amd.context(&[0xff; 0x40], &nothing_odd).is_err());
    assert!(amd.submission(&[0xff; 0x40], 0, &nothing_odd).is_err());
    assert!(amd.hardware_queue(&[], &nothing_odd).is_err());
}

fn nothing_odd(what: String) {
    panic!("{what}");
}

#[test]
fn a_cards_family_is_read_from_a_description_in_the_known_form() {
    let mut answer = vec![0; DESCRIPTION_SIZE];
    assert_eq!(family(&answer), None, "nobody answered");
    crate::standin::describe_amd(&mut answer, 145);
    assert_eq!(family(&answer), Some(145));
    assert_eq!(family(&answer[..DESCRIPTION_SIZE - 4]), None);
    answer[HEADER_SIZE + FAMILY] ^= 1;
    assert_eq!(family(&answer), None, "its sum is another");
    assert_eq!(family(&[]), None);
}

/// AMD's rules for a card of this family.
fn amd_of(family: u32) -> Amd {
    Amd::new(family)
}

/// What is checked is what the card's driver reads: with the wrapper on RDNA1 and RDNA2, without on the others.
#[test]
fn an_allocations_wrapper_is_for_the_cards_that_use_it() {
    let plain = Builder { size: 0x30000, ..Default::default() }.build();
    let with_wrapper = wrapped(&plain);
    let said = std::cell::RefCell::new(Vec::new());
    let odd = |what: String| said.borrow_mut().push(what);
    for family in [143, 144, 146, 149, 151] {
        assert_eq!(amd_of(family).allocation(&with_wrapper, &nothing_odd), Ok(Some(0x30000)), "{family}");
        assert_eq!(amd_of(family).allocation(&plain, &odd), Ok(Some(0x30000)), "{family}");
        assert_eq!(
            said.take(),
            [format!("an allocation has no wrapper, which cards of family {family} use")]
        );
    }
    for family in [145, 148, 150, 152] {
        assert_eq!(amd_of(family).allocation(&plain, &nothing_odd), Ok(Some(0x30000)), "{family}");
        let why = amd_of(family).allocation(&with_wrapper, &nothing_odd).unwrap_err();
        assert_eq!(why, format!("it has a wrapper, which cards of family {family} don't use"));
    }
    // The card's family isn't known here, and the log says so.
    assert_eq!(Amd::default().allocation(&with_wrapper, &odd), Ok(Some(0x30000)));
    assert_eq!(said.take().len(), 1);
}

#[test]
fn an_allocation_that_can_be_read_in_two_ways_is_refused() {
    let one = Builder { surfaces: vec![surface(64, 64, 0)], ..Default::default() }.build();
    // Valid as it is, and with another header past a wrapper's length.
    let mut two = one.clone();
    two[0x40..0x4C].copy_from_slice(&one[..0x0C]);
    // Valid past its wrapper, and with a header at the start too.
    let mut hidden = wrapped(&one);
    hidden[4..0x40].copy_from_slice(&one[4..0x40]);
    for (amd, data) in [(Amd::default(), &two), (Amd::default(), &hidden), (amd_of(149), &two)] {
        let why = amd.allocation(data, &nothing_odd).unwrap_err();
        assert_eq!(why, "it can be read with a wrapper and without");
    }
    // These cards' drivers read it in one way only, and that one was checked.
    assert!(amd_of(149).allocation(&hidden, &|_| {}).is_ok());
    for data in [&two, &hidden] {
        assert!(amd_of(145).allocation(data, &nothing_odd).is_ok());
    }
}

#[test]
fn what_else_an_allocations_wrapper_has_is_said() {
    let mut data = wrapped(&Builder::default().build());
    put_dword(&mut data, 0x20, 0x1234);
    let said = std::cell::RefCell::new(Vec::new());
    assert!(amd_of(149).allocation(&data, &|what| said.borrow_mut().push(what)).is_ok());
    assert_eq!(said.take(), ["an allocation's wrapper has more than its size, at 0x20..0x24"]);
}

#[test]
fn a_contexts_other_flags_and_data_are_written_down() {
    let mut data = vec![0; 0x40];
    put_dword(&mut data, 0, 0x40);
    let amd = Amd::default();
    assert_eq!(amd.context(&data, &nothing_odd), Ok(&[][..]));
    put_dword(&mut data, 0x04, 1 << 5);
    put_dword(&mut data, 0x14, 1 << 3);
    put_dword(&mut data, 0x20, 0x1234);
    let said = std::cell::RefCell::new(Vec::new());
    assert_eq!(amd.context(&data, &|what| said.borrow_mut().push(what)), Ok(&[][..]));
    let expected = [
        "a context's private flags 0x20",
        "a context's private session flags 0x8",
        "a context's private data at 0x20..0x24, 64 bytes long",
    ];
    assert_eq!(said.take(), expected);
}

/// Work of client 1 with these records, each of them its number and what comes after its length.
fn work(records: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut data = [1u32.to_le_bytes(), (records.len() as u32).to_le_bytes()].concat();
    for (number, rest) in records {
        data.extend(number.to_le_bytes());
        data.extend((rest.len() as u32 + 8).to_le_bytes());
        data.extend(rest);
    }
    data
}

/// A record that changes so many mappings.
fn mappings(count: u32) -> (u32, Vec<u8>) {
    let mut rest = vec![0; 0x34 - 8 + 20 * count as usize];
    put_dword(&mut rest, 0, 0x40);
    put_dword(&mut rest, 0x30 - 8, count);
    (3, rest)
}

#[test]
fn the_records_that_come_with_work_have_a_limit() {
    let amd = Amd::default();
    let said = std::cell::RefCell::new(Vec::new());
    let odd = |what| said.borrow_mut().push(what);
    let unread = |bytes: usize| (9, vec![0; bytes - 8]);
    assert_eq!(amd.submission(&work(&[mappings(1000), mappings(24), unread(4096)]), 0, &odd), Ok(()));
    let expected = ["a record 3 with work, which changes mappings", "a record 9 with work"];
    assert_eq!(said.take(), expected);
    // The limit is for all records of a message together.
    let why = amd.submission(&work(&[mappings(1000), mappings(25)]), 0, &nothing_odd).unwrap_err();
    assert_eq!(why, "its records 3 change 1025 mappings, of 1024 at most");
    let why = amd.submission(&work(&[unread(4088), unread(12)]), 0, &nothing_odd).unwrap_err();
    assert_eq!(why, "its records 9 have 4100 bytes, of 4096 at most");
}

#[test]
fn the_forms_of_nvidias_data_are_noted() {
    let said = std::cell::RefCell::new(Vec::new());
    let odd = |what: String| said.borrow_mut().push(what);
    let mut data = vec![0; 0x24A];
    data[..4].copy_from_slice(b"ADVN");
    put_dword(&mut data, 4, 0x1_0004);
    put_dword(&mut data, 8, 0x24A);
    assert_eq!(Nvidia.allocation(&data, &odd), Ok(None));
    // It's noted, and refused as well.
    let refused = Err("its private data doesn't begin as NVIDIA's does".into());
    assert_eq!(Nvidia.context(&[7; 12], &odd), refused);
    assert_eq!(Nvidia.submission(&[], 0, &odd), Ok(()));
    // Work comes in any length, so lengths near each other make one line.
    for length in [0x101, 0x1FF, 0x200] {
        assert_eq!(Nvidia.queue_submission(&vec![1; length], &odd), Ok(()));
    }
    let of_work = "private data of a queue's work, up to 512 bytes, without the usual mark";
    let expected = [
        "private data of an allocation, 586 bytes, version 0x10004, 586 bytes by its own word",
        "private data of a context, 12 bytes, without the usual mark",
        of_work,
        of_work,
        of_work,
    ];
    assert_eq!(said.take(), expected);
    Nvidia.driver_protection(0, &nothing_odd);
    Nvidia.driver_protection(0x300, &odd);
    assert_eq!(said.take(), ["the driver's own word on addresses, with the bits 0x300"]);
}

/// Where they are is enough to look for them. What they are isn't for the log.
#[test]
fn what_looks_like_an_address_in_a_queues_data_is_noted_by_its_place() {
    let said = std::cell::RefCell::new(Vec::new());
    let odd = |what: String| said.borrow_mut().push(what);
    let mut data = vec![0; 0x44];
    data[0x1C..0x24].copy_from_slice(&0x7FF6_1234_5000u64.to_le_bytes());
    // Too high for an address, and too low for one that isn't just a number.
    data[0x28..0x30].copy_from_slice(&u64::MAX.to_le_bytes());
    data[0x30..0x38].copy_from_slice(&0xFFFF_FFF0u64.to_le_bytes());
    let why = Nvidia.hardware_queue(&data, &odd).unwrap_err();
    assert_eq!(why, "where data of 68 bytes names an allocation isn't known");
    let said = said.take();
    assert_eq!(said.len(), 2);
    assert_eq!(said[1], "what may be addresses in the private data of a hardware queue, at 0x1c");
}

#[test]
fn a_queues_data_says_where_its_ring_is() {
    let said = std::cell::RefCell::new(Vec::new());
    let odd = |what: String| said.borrow_mut().push(what);
    let with = |address: u64, bytes: u32, named: u32| {
        let mut data = vec![0; 180];
        data[..4].copy_from_slice(b"ADVN");
        put_dword(&mut data, 4, 0x10000);
        put_dword(&mut data, 8, 180);
        data[0x18..0x20].copy_from_slice(&address.to_le_bytes());
        put_dword(&mut data, 0x20, bytes);
        put_dword(&mut data, 0x24, named);
        data
    };
    let look = |address, bytes, named| Nvidia.hardware_queue(&with(address, bytes, named), &odd);
    let ring = Ring { named_at: 0x24, address: 0x2_0000_0008, bytes: 0x2000 };
    assert_eq!(look(0x2_0000_0008, 0x2000, 0x4000_0040), Ok(ring));
    assert_eq!(said.take().len(), 2, "its form, and where an address is");
    for (address, bytes, named) in [(0, 0x2000, 1), (0x2_0000_0008, 0, 1), (0x2_0000_0008, 0x2000, 0)] {
        assert_eq!(look(address, bytes, named), Err("it doesn't say where its ring is".into()));
    }
    // As long, and still in another form: the mark, the version, and its own word on its length.
    for (at, value) in [(0, 0), (4, 0x10001), (8, 176)] {
        let mut data = with(0x2_0000_0008, 0x2000, 1);
        put_dword(&mut data, at, value);
        let why = Nvidia.hardware_queue(&data, &odd).unwrap_err();
        assert!(why.contains("form that isn't known"), "{why}");
    }
}

/// Our own description of a surface is for the guest's own pages, which the card's driver never gets.
#[test]
fn nvidias_driver_does_not_get_our_own_description() {
    use guesthouse_messages::standard::StandardSurface;
    let surface = StandardSurface {
        kind: 2,
        width: 640,
        height: 480,
        format: 21,
        pitch: 2560,
        refresh: (60, 1),
        source: 0,
    };
    let why = Nvidia.allocation(&surface.record_data(), &nothing_odd).unwrap_err();
    assert!(why.contains("our own"), "{why}");
}

#[test]
fn an_escape_of_amds_that_nobody_knows_is_answered_as_failed() {
    let mut data = vec![0; private_data::escape::HEADER_SIZE + 16];
    put_dword(&mut data, 0, private_data::escape::HEADER_SIZE as u32);
    put_dword(&mut data, 4, 0x0001_0000);
    put_dword(&mut data, 8, 0x0600_7703);
    assert_eq!(Amd::default().escape(&mut data), Escape::Answered);
    assert_ne!(dword(&data, 0x48), Some(0), "not as done");
    assert!(matches!(Amd::default().escape(&mut [0; 8]), Escape::Refused(_)));
}
