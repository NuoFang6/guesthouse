//! What the guest's kernel asks as it starts the card.

use super::*;
use crate::standin::{ENGINES, ENGINES_FLAGS};

const FLAGS: usize = 68;
const PAGE_TABLES: usize = 72;
const STATUS: usize = 76;

fn node(number: u32) -> Message {
    Message::new(Command::DescribeNode).u32(0, number)
}

/// The same as a program asks it, with the engine's number before the answer.
fn engine_question(number: u32) -> Message {
    Message::new(Command::QueryAdapter).u32(0, 25).u32(4, 78).u32(8, number).then(&[0; 74])
}

#[test]
fn an_engine_promises_the_guests_kernel_no_more_than_the_card_does() {
    for vendor in [Vendor::Amd, Vendor::Nvidia] {
        let mut guest = Guest::numbered(vendor, 0);
        for number in 0..ENGINES {
            let answer = guest.ask(&node(number));
            let this_pcs = guest.ask(&engine_question(number));
            assert_eq!((answer.len(), status_at(&answer, STATUS)), (0x50, Status::SUCCESS));
            assert_eq!(u32_at(&answer, 0), Ok(number + 1));
            // Its kind and its name are as Windows has them.
            assert_eq!(answer[..FLAGS], this_pcs[8..8 + FLAGS]);
            let its_own = &this_pcs[8 + FLAGS..];
            match vendor {
                Vendor::Amd => assert_eq!(answer[FLAGS..PAGE_TABLES + 2], *its_own),
                Vendor::Nvidia => {
                    assert_eq!(u32_at(its_own, 0), Ok(ENGINES_FLAGS));
                    assert_eq!(answer[FLAGS..PAGE_TABLES + 2], [0, 0, 0, 0, 1, 0]);
                }
            }
        }
        let none = guest.ask(&node(ENGINES));
        assert_eq!(none[..STATUS], [0; STATUS]);
        assert_eq!(status_at(&none, STATUS), Status::INVALID_PARAMETER);
        guest.finish();
    }
}

#[test]
fn the_log_has_each_question_of_the_start_until_there_is_a_device() {
    let mut guest = Guest::numbered(Vendor::Nvidia, 0);
    let nothing = Message::new(Command::QueryAdapter).u32(0, 0xFFFF).u32(4, 4).then(&[0; 4]);
    let no_card = Message::new(Command::QueryAdapter).u32(0, 80).u32(4, 4).then(&[0; 4]);
    for message in [
        Message::new(Command::QueryDriverCaps).u32(0, 15).u32(8, 8),
        node(0),
        node(0),
        node(ENGINES - 1),
        node(ENGINES),
        nothing,
        no_card,
        Message::new(Command::IsFeatureEnabled).u32(0, 7),
    ] {
        guest.ask(&message);
    }
    let said = guest.program.session.start.said();
    for line in [
        "capabilities 15 in 8 bytes",
        "engine 0: kind 1, flags 0x21, page tables of the card's 1 and of the PC's 0",
        "engine 2: kind 3, flags 0x21, page tables of the card's 0 and of the PC's 1",
        "engine 3: Windows has none",
        "question 65535",
        "question 80, 4 bytes: Windows says 0xc",
        "feature 0x7",
    ] {
        assert_eq!(said.iter().filter(|one| one.contains(line)).count(), 1, "{line}: {said:#?}");
    }
    guest.device();
    guest.ask(&node(1));
    assert_eq!(guest.program.session.start.said(), said);
    guest.finish();

    // A guest can't fill the log with it.
    let mut guest = Guest::numbered(Vendor::Nvidia, 0);
    (0..400).for_each(|number| drop(guest.ask(&node(number))));
    assert_eq!(guest.program.session.start.said().len(), 150);
    guest.finish();

    let mut program = Guest::new(Vendor::Nvidia);
    program.ask(&node(0));
    assert!(program.program.session.start.said().is_empty(), "only the guest's kernel starts the card");
    program.finish();
}
