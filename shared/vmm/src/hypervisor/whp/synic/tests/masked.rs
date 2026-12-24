// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A guest that has the VMBus' interrupt masked just when the bus has something for it.

use super::crowd::{CONTACT, GIVE_RINGS, OPEN, POSTS, REQUEST_OFFERS, write_messages};
use super::*;
use crate::devices::vmbus::{VmbusChannelConfig, VmbusChannelHandle, VmbusDevice, VmbusGuid};

/// The guest unmasks the interrupt once there is something at this address.
const GO: u64 = INPUT;

/// Keeps its channel for the test, but not past its end: the channel holds on to the VM, and a process has only one.
#[derive(Default)]
struct Device(Mutex<Option<VmbusChannelHandle>>);

impl VmbusDevice for Device {
    fn name(&self) -> &'static str {
        "test"
    }

    fn config(&self) -> VmbusChannelConfig {
        VmbusChannelConfig {
            class_id: VmbusGuid([1; 16]),
            instance_id: VmbusGuid([2; 16]),
            channel_flags: 0,
            mmio_size_mb: 0,
            user_data: [0; 120],
            subchannel_count: 0,
            monitor_allocated: false,
        }
    }

    fn on_open(&self, channel: VmbusChannelHandle, _user_data: &[u8; 120]) -> Result<(), VmmError> {
        *lock(&self.0) = Some(channel);
        Ok(())
    }

    fn on_close(&self) {
        *lock(&self.0) = None;
    }

    fn on_notify(&self, _channel: &VmbusChannelHandle) {}
}

fn program() -> Vec<u8> {
    const MASKED: u64 = 1 << 16;
    let sint = 0x4000_0090 + u32::from(VMBUS_MESSAGE_SINT);
    let mut code = Code::default();
    code.write_msr(0x1b, 0xfee0_0000 | 1 << 11 | 1 << 10 | 1 << 8); // x2APIC
    code.write_msr(0x80f, 0x1ff); // The local APIC is on.
    code.set_hypercalls_up();
    code.write_msr(0x4000_0083, MESSAGES | 1).write_msr(0x4000_0082, EVENTS | 1);
    code.write_msr(sint, VECTOR | MASKED).write_msr(0x4000_0080, 1);
    code.raw(&[0xe7, 0x10 + RESULT as u8]).point_rsi_at(GO); // out RESULT, eax
    code.raw(&[0x83, 0x3e, 0x00, 0x74, 0xfb]); // cmp dword [rsi], 0; je back to it
    code.write_msr(sint, VECTOR);
    code.raw(&[0xfb, 0xf4, 0xeb, 0xfd]); // sti; hlt; jmp back to it
    code.0
}

#[test]
fn a_guest_gets_what_came_while_it_had_the_interrupt_masked() {
    let device = Arc::new(Device::default());
    let mut bridge = None;
    let guest = guest_on(true, 0, &program(), |vm, bus| {
        let synic = Arc::clone(&bus.synic) as Arc<dyn SynicBackend>;
        let new = VmbusBridge::new(Arc::clone(&vm.mem), synic, 5, 0, 0).unwrap();
        new.register_device(Arc::clone(&device) as Arc<dyn VmbusDevice>).unwrap();
        bridge = Some(Arc::clone(&new));
        Some(new as Arc<dyn VmbusExitHandler>)
    });
    let (Some(guest), Some(bridge)) = (guest, bridge) else { return };
    let mem = &guest.vm.mem;
    mem.write_bytes(HANDLER, &handler()).unwrap();
    set_gate(mem, VECTOR, HANDLER);
    write_messages(mem);
    bridge.start_workers().unwrap();
    guest.cpus.start();
    guest.wait_until("the guest has it masked", || !guest.wrote(RESULT).is_empty());

    // As if the guest had called: what matters is when the answers come.
    for message in [CONTACT, REQUEST_OFFERS, GIVE_RINGS, OPEN] {
        let params = [POSTS + message * 256, 0];
        let call = HypercallInfo { input: POST, params, longmode: true, ..Default::default() };
        assert_eq!(bridge.on_hypercall(call), 0);
    }
    let channel = lock(&device.0).clone().unwrap();
    assert_eq!(channel.send_inband(b"x", 1, false), Ok(true));
    let refused = refusals(&guest);
    assert_eq!(refused, (Err(VmmError::NoDevice), Err(VmmError::NoDevice)));
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!((guest.wrote(MESSAGE), guest.wrote(FLAGS)), (vec![], vec![]));

    mem.write_bytes(GO, &[1]).unwrap();
    // The version, the offer and that it was the last, that the pages are there, and that the channel is open.
    guest.wait_until("the answers arrive", || guest.wrote(MESSAGE).len() >= 5);
    guest.wait_until("the signal arrives", || !guest.wrote(FLAGS).is_empty());
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(guest.wrote(MESSAGE), [15, 1, 4, 10, 6]);
    assert_eq!(guest.wrote(FLAGS), [1 << 1], "for the first channel, and once");
    bridge.shutdown();
}

/// That it's Windows that refuses a message and a signal meanwhile. Of these the guest never hears.
fn refusals(guest: &Guest) -> (Result<(), VmmError>, Result<(), VmmError>) {
    let synic = &guest.bus.synic;
    (
        synic.post_message(0, VMBUS_MESSAGE_SINT, HV_MESSAGE_TYPE_VMBUS, b"none"),
        synic.signal_event_flag(0, VMBUS_MESSAGE_SINT, 9),
    )
}
