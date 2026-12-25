//! A Windows guest's desktop, step by step as its kernel goes, against the stand-in.

use guesthouse_messages::allocation::{CACHED_FOR_CPU, CreateAllocationAnswer, PRIMARY};
use guesthouse_surface_data_core::REFRESH_NOT_SPECIFIED;

use super::*;
use crate::kernel::Call;

pub const SHARED_PRIMARY: u32 = 1;
pub const STAGING: u32 = 3;
pub const NEW_RESOURCE: u32 = 0x1;
const SHARED_BY_HANDLE: u32 = 0x42;
const GUEST_BACKED: u32 = 0x20020;
pub const SIDES: (u32, u32) = (1280, 800);

/// Asks how a surface is made: once for how much there is to say, and then for that.
pub fn description(guest: &mut Guest, kind: u32) -> Vec<u8> {
    let ask = |room: u32| {
        let ask = Message::new(Command::DescribeStandardAllocation).u32(0, kind).u32(4, room).u32(8, 0);
        ask.u32(16, SIDES.0).u32(20, SIDES.1).u32(24, 21).u32(28, 60).u32(32, 1).u32(36, 0)
    };
    let first = guest.ask(&ask(0));
    assert_eq!(status_at(&first, 0), Status::SUCCESS);
    let size = u32_at(&first, 4).unwrap();
    let second = guest.ask(&ask(size));
    second[36..36 + size as usize].to_vec()
}

/// An allocation of one entry that has this private data.
pub fn surface(device: u32, flags: u32, entry_flags: u32, private: &[u8]) -> Message {
    create_allocations(device, 0, flags, &[private]).u32(40, entry_flags)
}

pub fn copy(device: u32, context: u32, source: u32, target: u32) -> Message {
    let (width, height) = SIDES;
    Message::new(Command::CopyToStaging)
        .u32(0, device)
        .u32(4, context)
        .u32(8, source)
        .u32(12, target)
        .u32(24, width)
        .u32(28, height)
        .u32(40, width)
        .u32(44, height)
        .u32(52, 0)
}

/// The log says how a screen's surface lies there, and how far past a larger page the card finds it.
#[test]
fn the_log_has_a_screens_surfaces_layout_and_place() {
    let mut guest = Guest::new(Vendor::Amd);
    for _ in 0..2 {
        // The capabilities of a card that draws a screen, or doesn't.
        guest.ask(&Message::new(Command::QueryAdapter).u32(0, 17).u32(4, 12).then(&[0; 12]));
    }
    let device = guest.device();
    let (queue, ..) = memory::paging_queue(&mut guest, device);
    let private = description(&mut guest, SHARED_PRIMARY);
    let [screen, other] = [PRIMARY, 0].map(|flag| {
        entry(&guest.ask(&surface(device, NEW_RESOURCE | SHARED_BY_HANDLE, flag, &private)), 0).handle
    });
    let base = u64_at(&guest.ask(&memory::reserve(0, 0x10_0000)), 0).unwrap();
    assert_eq!(base % 0x1_0000, 0);
    for (allocation, past) in [(other, 0x4000), (screen, 0x8000)] {
        let map =
            memory::Map { queue, base: base + past, allocation, first_page: 0, pages: 4, protection: 1 };
        assert_eq!(u64_at(&guest.ask(&map.message()), 0), Ok(base + past));
    }
    for allocation in [screen, other] {
        let wish = Message::new(Command::UpdateAllocationProperty).u32(0, queue).u32(4, allocation);
        let answer = guest.ask(&wish.u32(8, 0x5).u32(12, 0x6).u32(16, 1).u32(32, 0x3));
        assert_eq!(status_at(&answer, 8), Status::SUCCESS);
    }
    guest.ask(&memory::make_resident(device, queue, &[screen, other]));
    guest.ask(&Message::new(Command::FreeGpuAddresses).u64(8, base).u64(16, 0x10_0000));
    let said = lock(&guest.program.session.pen.said).clone();
    let has = |part: &str| said.iter().any(|line| line.contains(part));
    assert!(has("surface 1: a screen's, made here: 1280x800, rows "), "{said:?}");
    assert!(has("Its data came back the same. Its data is "), "{said:?}");
    let mapped =
        "surface 1: mapped, time 1, 0x8000 past 64 KiB, where the guest chose: 0x4000 bytes from page 0x0";
    assert!(has(mapped), "{said:?}");
    let [quarter, two] = [0x4_0000, 0x20_0000].map(|whole| (base + 0x8000) % whole);
    let past = format!("{quarter:#x} past 256 KiB, {two:#x} past 2 MiB, protection 0x1");
    assert!(has(&past), "{said:?}");
    let flags = "Made with flags 0x43 for its resource and 0x1 of its own, of which Windows got 0x43 and 0x0, so \
                 without 0x0 and 0x1";
    assert!(has(flags), "{said:?}");
    let wish = "asked to be elsewhere, which is answered as done and not passed on: properties 0x3, segments 0x5, \
                rather 0x6, flags 0x1";
    assert!(has(&format!("surface 1: {wish}, time 1")), "{said:?}");
    assert!(has(&format!("an allocation {wish}")), "{said:?}");
    let answer = "question 17, about how a picture gets to the screen: this PC says 0x1f4 ";
    assert_eq!(said.iter().filter(|line| line.starts_with(answer)).count(), 1, "{said:?}");
    assert!(has("surface 1: made resident, time 1"), "{said:?}");
    assert!(has("surface 1: its addresses were taken back, time 1"), "{said:?}");
    assert!(!has("surface 2"), "{said:?}");
    assert!(!has("0x4000 past") && !has(&format!("{base:#x}")), "only a screen's, and never the address");
    guest.finish();
}

/// Every flip fails in the guest if any of this is missing from the answer.
#[test]
fn a_screens_surface_is_answered_with_its_flag_and_its_shape() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    // As the guest's own Direct3D driver describes it, and as the guest's kernel does.
    let of_a_program = {
        let surfaces = vec![amd::allocation::sample::surface(SIDES.0, SIDES.1, 0)];
        amd::allocation::sample::Builder { surfaces, size: 0x40_0000, ..Default::default() }.build()
    };
    for private in [of_a_program, description(&mut guest, SHARED_PRIMARY)] {
        let shape = amd::allocation::described(&private).unwrap().fields();
        assert_eq!(shape[..2], [SIDES.0, SIDES.1]);
        assert_eq!(shape[5..], [REFRESH_NOT_SPECIFIED; 2]);
        let answer = guest.ask(&surface(device, NEW_RESOURCE, PRIMARY, &private));
        assert_eq!(status_at(&answer, 0), Status::SUCCESS);
        assert_eq!(entry(&answer, 0).flags & PRIMARY, PRIMARY);
        assert_eq!(CreateAllocationAnswer::surface_of_entry(&answer, 0), Ok(shape));
        // The same without the flag has its shape and no flag.
        let answer = guest.ask(&surface(device, NEW_RESOURCE, 0, &private));
        assert_eq!(entry(&answer, 0).flags & PRIMARY, 0);
        assert_eq!(CreateAllocationAnswer::surface_of_entry(&answer, 0), Ok(shape));
    }
    guest.finish();
}

#[test]
fn a_screens_surface_can_be_shared_with_the_vmm_even_if_the_guest_did_not_ask() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let private = description(&mut guest, SHARED_PRIMARY);
    let handle = entry(&guest.ask(&surface(device, NEW_RESOURCE, PRIMARY, &private)), 0).handle;
    let session = Arc::clone(&guest.program.session);
    let share = |handle| {
        let held = crate::picture::Gpu::hold(&*session, handle).unwrap();
        crate::picture::Gpu::share(&*session, &held).is_ok()
    };
    // What the log says of a picture that isn't copied.
    let is = |handle| {
        let held = crate::picture::Gpu::hold(&*session, handle).unwrap();
        (crate::picture::Gpu::is_locked(&*session, &held), held.is_shareable)
    };
    assert!(share(handle));
    assert_eq!(is(handle), (true, true));
    let other = entry(&guest.ask(&surface(device, NEW_RESOURCE, 0, &private)), 0).handle;
    assert!(!share(other), "no other surface is made in that way");
    assert_eq!(is(other), (true, false));
    // If the driver won't have it like that, the guest still gets it as it asked.
    guest.standin.fail_next(Call::CreateAllocation, Status::INVALID_PARAMETER);
    let answer = guest.ask(&surface(device, NEW_RESOURCE, PRIMARY, &private));
    assert_eq!(status_at(&answer, 0), Status::SUCCESS);
    assert!(!share(entry(&answer, 0).handle));
    assert_eq!(is(entry(&answer, 0).handle), (true, false));
    drop(session);
    guest.finish();
}

/// DWM draws only once it has these back.
#[test]
fn each_present_gets_its_token_back() {
    for vendor in [Vendor::Amd, Vendor::Nvidia] {
        let mut guest = Guest::new(vendor);
        let device = guest.device();
        let context = guest.context(device);
        // NVIDIA's work goes to hardware queues. Not yet tested on a card.
        let queue = if vendor == Vendor::Nvidia {
            let allocation = guest.allocation(device, 0x1000);
            super::work::queue(&mut guest, context, allocation).handle
        } else {
            context
        };
        guest.standin.hold_work(true);
        for number in 1..=3 {
            guest.status(&match vendor {
                Vendor::Amd => submit(context, &empty_work()),
                Vendor::Nvidia => super::work::submit_to_queue(queue, number, 0x1000, &[]),
            });
            let token =
                Message::new(Command::PresentToken).u32(0, queue).u64(8, number).u64(16, 7).u64(24, 9);
            assert_eq!(guest.status(&token), Status::SUCCESS);
        }
        assert!(
            guest.notices.recv_timeout(Duration::from_millis(50)).is_err(),
            "not before the work is done"
        );
        guest.standin.hold_work(false);
        let mut heard: Vec<u64> = (0..3)
            .map(|_| match guest.heard() {
                Notice::PresentDone { token: [number, 7, 9] } => number,
                other => panic!("{other:?}"),
            })
            .collect();
        heard.sort_unstable();
        assert_eq!(heard, [1, 2, 3], "{vendor:?}");
        guest.finish();
    }
}

#[test]
fn a_finished_picture_is_answered_once_the_card_is_through_and_other_messages_go_on_meanwhile() {
    let mut guest = Guest::with_memory(Vendor::Amd, 0, Some(super::memory::guest_memory(64 << 20)));
    let device = guest.device();
    let context = guest.context(device);
    let private = description(&mut guest, SHARED_PRIMARY);
    let screen = surface(device, NEW_RESOURCE | SHARED_BY_HANDLE, PRIMARY, &private);
    let primary = entry(&guest.ask(&screen), 0).handle;

    // What the kernel makes to have the picture copied to: a fence, the surface, its pages.
    let fence = guest.fence(device);
    let private = description(&mut guest, STAGING);
    let answer = guest.ask(&surface(device, NEW_RESOURCE | GUEST_BACKED, 0, &private));
    let staging = entry(&answer, 0);
    assert_eq!((staging.bytes, staging.flags), (0x40_0000 - 0x1_8000, CACHED_FOR_CPU));
    let named: Vec<u64> = (0..staging.bytes / 0x1000).map(|page| 0x100 + 2 * page).collect();
    let pages = super::memory::set_pages(device, staging.handle, 0, &named);
    // Without them there is nothing to copy to.
    let early = copy(device, context, primary, staging.handle);
    assert_eq!(guest.status(&early), Status::INVALID_PARAMETER);
    assert_eq!(guest.status(&pages), Status::SUCCESS);
    let paging = guest.ask(&Message::new(Command::CreatePagingQueue).u32(0, device).u32(4, 0));
    let resident = Message::new(Command::MakeResident).u32(0, 0).u32(4, u32_at(&paging, 0).unwrap());
    let answer = guest.ask(&resident.u32(12, 1).then_u32(&[staging.handle]));
    assert_eq!((u64_at(&answer, 0), status_at(&answer, 16)), (Ok(0), Status::SUCCESS), "it's always there");

    guest.standin.hold_work(true);
    guest.status(&submit(context, &empty_work()));
    let message = copy(device, context, primary, staging.handle).to(0);
    let (give, reply) = mpsc::channel();
    let asked = Asked { message: &message, linux: false, number: 0, given: None };
    guest.program.answer(&asked, move |answered| give.send(answered.bytes).unwrap());
    // Other messages go on while the picture is on its way.
    assert_eq!(guest.status(&signal(0, &[context], &[fence.handle], &[1])), Status::SUCCESS);
    assert!(reply.recv_timeout(Duration::from_millis(50)).is_err());
    guest.standin.hold_work(false);
    let answer = reply.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(status_at(&answer, 0), Status::SUCCESS);
    assert_eq!(guest.status(&wait_on_cpu(device, &[fence.handle], &[1], 3)), Status::SUCCESS);
    assert_eq!(guest.heard(), Notice::WakeEvent { event: 3, release: 1 });
    guest.finish();
}

/// The surface may be made in the name of a program or of the kernel.
#[test]
fn the_surface_for_copies_may_be_made_in_a_programs_name() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let private = description(&mut guest, STAGING);
    let answer = guest.ask(&surface(device, NEW_RESOURCE | GUEST_BACKED, 0, &private));
    assert_eq!((status_at(&answer, 0), guest.standin.left().len()), (Status::SUCCESS, 1));
    guest.finish();
}

/// Whether windows of OpenGL go the way that needs no copy. The setting is AMD's.
#[test]
fn amds_opengl_hears_to_show_its_windows_through_dxgi() {
    const REGISTRY: u32 = 48;
    const TEXT: u32 = 1;
    const FIXED: usize = 544;
    let ask = |name: &str| {
        let mut question = vec![0; FIXED + 32];
        for (place, unit) in name.encode_utf16().enumerate() {
            question[8 + 2 * place..10 + 2 * place].copy_from_slice(&unit.to_le_bytes());
        }
        set_u32(&mut question, 528, TEXT);
        Message::new(Command::QueryAdapter).u32(0, REGISTRY).u32(4, question.len() as u32).then(&question)
    };
    for (vendor, name, is_ours) in [
        (Vendor::Amd, "UMD\\EnableTripleBuffering", true),
        (Vendor::Amd, "UMD\\Another", false),
        (Vendor::Nvidia, "UMD\\EnableTripleBuffering", false),
    ] {
        let mut guest = Guest::new(vendor);
        let answer = guest.ask(&ask(name));
        // A setting that isn't there is a failure, with the question given back.
        let status = if is_ours { Status::SUCCESS } else { Status::NOT_FOUND };
        assert_eq!((status_at(&answer, 0), answer.len()), (status, 4 + FIXED + 32));
        let (length, value) = (u32_at(&answer, 4 + 536).unwrap(), &answer[4 + FIXED..][..4]);
        assert_eq!((length, value) == (4, &b"1\0\0\0"[..]), is_ours, "{name} {length} {value:?}");
        guest.finish();
    }
}

/// A Windows guest's kernel asks for them before anything else, and has no card if a path is empty.
#[test]
fn the_guest_hears_where_the_driver_and_its_file_are() {
    const REGISTRY: u32 = 48;
    const FIXED: usize = 544;
    let mut guest = Guest::new(Vendor::Amd);
    for (kind, end) in [(2, "\\standin.inf_amd64_gpupv\0"), (3, "\\standin.inf_amd64_gpupv\\standin.sys\0")] {
        let mut question = vec![0; FIXED + 528];
        set_u32(&mut question, 0, kind);
        let message = Message::new(Command::QueryAdapter).u32(0, REGISTRY).u32(4, question.len() as u32);
        let answer = guest.ask(&message.then(&question));
        assert_eq!((status_at(&answer, 0), u32_at(&answer, 4 + 540)), (Status::SUCCESS, Ok(0)));
        let length = u32_at(&answer, 4 + 536).unwrap() as usize;
        let text =
            answer[4 + FIXED..][..length].as_chunks::<2>().0.iter().map(|unit| u16::from_le_bytes(*unit));
        let path = String::from_utf16(&text.collect::<Vec<_>>()).unwrap();
        assert!(path.starts_with("C:\\") && path.ends_with(end), "{path}");
    }
    guest.finish();
}

/// What a Windows guest's programs ask about the card besides, each with Windows' size.
#[test]
fn the_stand_in_answers_what_a_windows_guest_asks() {
    let mut guest = Guest::new(Vendor::Amd);
    for (kind, size) in [(17, 12), (18, 8), (49, 8), (56, 4), (60, 80), (61, 56), (62, 64), (76, 4)] {
        let mut question = vec![0; size];
        // An engine that is asked about is named in the answer too.
        let engine = if kind == 61 { 2 } else { 0 };
        set_u32(&mut question, 0, engine);
        let message = Message::new(Command::QueryAdapter).u32(0, kind).u32(4, size as u32);
        let answer = guest.ask(&message.then(&question));
        assert_eq!((status_at(&answer, 0), answer.len()), (Status::SUCCESS, 4 + size), "{kind}");
        let first = u32_at(&answer, 4).unwrap();
        match kind {
            18 | 49 => assert_eq!((first, u32_at(&answer, 8)), (1, Ok(32 << 16))),
            56 => assert_ne!(first, 0),
            60 => assert_eq!(answer[4..8], *b"{\x005\0"),
            _ => assert_eq!(first, engine, "{kind}"),
        }
    }
    guest.finish();
}
