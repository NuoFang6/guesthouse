//! What the log says of a context that a copy waits for in vain.

use super::sharing::{BY_HANDLE, open_fence};
use super::*;
use crate::picture::Gpu;

fn stand(guest: &Guest, queue: u32) -> (String, Option<u32>) {
    let stand = guest.program.session.stand_of(queue).expect("a context");
    (stand.text, stand.fence)
}

#[test]
fn it_is_how_far_the_context_is_and_which_shared_fence_it_was_to_wait_for() {
    let (mut one, mut two) = (Guest::numbered(Vendor::Amd, 0x40), Guest::numbered(Vendor::Amd, 0x80));
    let (first, second) = (one.device(), two.device());
    let made = one.send(&create_fence(first, BY_HANDLE, 4).to(0x40), None);
    let number = u32_at(&made.bytes, 4).unwrap();
    let share = offered(made);
    let opened = two.send(&open_fence(second, number, BY_HANDLE).to(0x80), Some(&share));
    let theirs = u32_at(&opened.bytes, 0).unwrap();
    let (context, idle) = (two.context(second), two.context(second));
    let own = u32_at(&two.ask(&create_fence(second, 0, 0)), 0).unwrap();

    // A fence that isn't shared is none that others hold up.
    assert_eq!(two.status(&wait_on_gpu(idle, &[own], &[0])), Status::SUCCESS);
    let nothing = "its context is at point 0 of 0, and its device in state 1, where 1 is fine. It was to wait for no \
                   shared fence";
    assert_eq!(stand(&two, idle), (nothing.into(), None));

    two.program.session.point_after(context).unwrap();
    assert_eq!(two.status(&wait_on_gpu(context, &[theirs], &[7])), Status::SUCCESS);
    two.program.session.point_after(context).unwrap();
    let (text, fence) = stand(&two, context);
    assert!(text.starts_with("its context is at point 1 of 2, and its device in state 1, "), "{text}");
    let waits = format!("The last shared fence that it was to wait for is {number:#x}, until 7. That was ");
    assert!(text.contains(&waits) && text.ends_with(" ms ago, and it is at 4 now"), "{text}");
    assert_eq!(fence, Some(number));

    // In the maker's own process it's the same fence, by the same number.
    assert_eq!(one.status(&signal(first, &[], &[number], &[7])), Status::SUCCESS);
    // This one's stand-in goes on when it's called again.
    two.program.session.point_after(context).unwrap();
    let (text, _) = stand(&two, context);
    assert!(
        text.starts_with("its context is at point 3 of 3, ") && text.ends_with("it is at 7 now"),
        "{text}"
    );

    assert_eq!(two.status(&Message::new(Command::DestroySyncObject).u32(0, theirs)), Status::SUCCESS);
    let (text, fence) = stand(&two, context);
    assert!(text.ends_with("and it is closed here by now"), "{text}");
    assert_eq!(fence, Some(number));
    assert!(two.program.session.stand_of(0x7777).is_none(), "there is no such context");
    two.finish();
    one.finish();
}

/// A call of the program's that doesn't return has all of its objects.
#[test]
fn nobody_waits_for_long_to_say_it() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let session = Arc::clone(&guest.program.session);
    let objects = lock(&session.objects);
    let begun = std::time::Instant::now();
    let (text, fence) = stand(&guest, context);
    assert!(begun.elapsed() < std::time::Duration::from_secs(5));
    assert!(text.starts_with("nobody can say how far its context is"), "{text}");
    assert_eq!(fence, None);
    drop(objects);
    guest.finish();
}
