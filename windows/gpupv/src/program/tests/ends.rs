//! Memory that the guest gives back while the card may still work with it.

use super::work::queue;
use super::*;

/// What the guest says of the card, and whether it waits, makes no difference: Windows isn't told, and the program's
/// next messages are answered as always.
#[test]
fn memory_is_given_back_while_its_device_has_work() {
    for vendor in [Vendor::Amd, Vendor::Nvidia] {
        for flags in 0..4 {
            let mut guest = Guest::new(vendor);
            let device = guest.device();
            let (allocation, fence) = (guest.allocation(device, 0x1_0000), guest.fence(device));
            let context = guest.context(device);
            let engine = match vendor {
                Vendor::Amd => context,
                Vendor::Nvidia => {
                    let its = guest.allocation(device, 0x1000);
                    queue(&mut guest, context, its).handle
                }
            };
            // It gets on only once the program has raised the fence, which it does later.
            assert_eq!(guest.status(&wait_on_gpu(engine, &[fence.handle], &[1])), Status::SUCCESS);
            let begun = Instant::now();
            let gone = destroy_allocations(device, 0, &[allocation]).u32(12, flags);
            assert_eq!(guest.status(&gone), Status::SUCCESS);
            assert!(begun.elapsed() < Duration::from_secs(5), "nobody waits for the card");
            assert_eq!(guest.status(&signal(device, &[], &[fence.handle], &[1])), Status::SUCCESS);
            assert_eq!(guest.read(fence.at), 1);
            guest.finish();
        }
    }
}

/// The same for a whole resource, and with work that the card has and isn't through with.
#[test]
fn a_resource_is_given_back_while_the_card_is_at_work() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let private = guest.private_data(0x1_0000);
    let made = guest.ask(&create_allocations(device, 0, 0x1, &[&private, &private]));
    let resource = u32_at(&made, 4).unwrap();
    guest.standin.hold_work(true);
    assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS);
    assert_eq!(guest.status(&destroy_allocations(device, resource, &[])), Status::SUCCESS);
    assert_eq!(guest.standin.wrong(), [""; 0]);
    guest.standin.hold_work(false);
    guest.finish();
}

/// Windows says that such a call may return early. If it ever doesn't, the VMM ends the program.
#[test]
fn a_program_whose_memory_isnt_given_back_is_said_to_be_stuck() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let allocation = guest.allocation(device, 0x1_0000);
    let (health, standin, window) =
        (guest.program.health(), Arc::clone(&guest.standin), Arc::clone(&guest.window));
    let stuck = || window.stuck.load(Ordering::Relaxed);
    assert!(health.look());
    standin.keep_destroys(true);
    let destroys = std::thread::spawn(move || {
        assert_eq!(guest.status(&destroy_allocations(device, 0, &[allocation])), Status::SUCCESS);
        guest
    });
    // It looks again and again, also from before the call has taken too long.
    let end = Instant::now() + Duration::from_secs(20);
    while health.look() {
        assert!(Instant::now() < end, "nobody notices");
    }
    assert_eq!(stuck(), 1);
    standin.keep_destroys(false);
    destroys.join().unwrap().finish();
}
