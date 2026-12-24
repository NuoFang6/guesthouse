// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Connections that a guest asks for. The first device on this bus is no socket.

use super::*;

const SERVICE: [u8; 16] = [0x51; 16];
const ENDPOINT: [u8; 16] = [0x52; 16];

/// A socket's end that keeps what it is told.
#[derive(Default)]
struct End {
    channel: Mutex<Option<VmbusChannelHandle>>,
    closes: Mutex<usize>,
    fails: AtomicBool,
    not_ready: AtomicBool,
}

impl VmbusDevice for End {
    fn name(&self) -> &'static str {
        "end"
    }

    fn config(&self) -> VmbusChannelConfig {
        VmbusChannelConfig { class_id: VmbusGuid(SERVICE), channel_flags: 0, ..Device::default().config() }
    }

    fn on_open(&self, channel: VmbusChannelHandle, _: &[u8; 120]) -> Result<(), VmmError> {
        *self.channel.lock().unwrap() = Some(channel);
        if self.fails.load(Ordering::Acquire) { Err(VmmError::NoResources) } else { Ok(()) }
    }

    fn on_close(&self) {
        *self.closes.lock().unwrap() += 1;
    }

    fn on_notify(&self, _: &VmbusChannelHandle) {}

    fn is_socket(&self) -> bool {
        true
    }

    fn is_ready(&self) -> bool {
        !self.not_ready.load(Ordering::Acquire)
    }
}

fn connect(service: [u8; 16]) -> Vec<u8> {
    [&message(21, &[])[..], &ENDPOINT, &service].concat()
}

/// A guest that has found the bus, with sockets at 2 and from there on.
fn with_sockets(count: u32) -> (Guest, Vec<Arc<End>>) {
    let g = Guest::new();
    let ends: Vec<_> = (0..count).map(|_| Arc::<End>::default()).collect();
    for (end, relid) in ends.iter().zip(2..) {
        assert_eq!(g.bridge.register_device(end.clone()), Ok(relid));
    }
    // This looks at each offer that there is.
    g.connect(VMBUS_VERSION_WIN10_V5_3);
    (g, ends)
}

/// Asks for a connection, and expects to be offered the channel `relid` for it.
fn offered(g: &Guest, relid: u32) {
    g.post(&connect(SERVICE));
    let offer = g.reply(1);
    assert_eq!((&offer[8..24], &offer[24..40]), (&SERVICE[..], &ENDPOINT[..]));
    // A socket, a pipe, and one for the guest's drivers to see.
    assert_eq!(le16(&offer, 56), 0x2011);
    assert_eq!(&offer[60..180], &[0; 120], "of bytes, and asked for by the guest");
    assert_eq!((le32(&offer, 184), le32(&offer, 192)), (relid, relid));
    g.no_replies();
}

/// Opens the channel, with a page list of its own.
fn opened(g: &Guest, relid: u32) -> u32 {
    let handle = HANDLE + relid;
    let mut list = header(&PFNS, 6);
    list[8..12].copy_from_slice(&relid.to_le_bytes());
    list[12..16].copy_from_slice(&handle.to_le_bytes());
    g.post(&list);
    assert_eq!(g.reply(10), message(10, &[relid, handle, 0]));
    opened_again(g, relid)
}

/// The same with a list that the host has already.
fn opened_again(g: &Guest, relid: u32) -> u32 {
    let handle = HANDLE + relid;
    let mut msg = message(5, &[relid, 99, handle, 0, 3]);
    msg.extend([0; 120]);
    g.post(&msg);
    let result = g.reply(6);
    assert_eq!(le32(&result, 8), relid);
    le32(&result, 16)
}

fn refused(g: &Guest, service: [u8; 16]) {
    g.post(&connect(service));
    let why = 0xC000_0236u32.to_le_bytes();
    assert_eq!(g.reply(23), [&message(23, &[])[..], &ENDPOINT, &service, &why].concat());
}

#[test]
fn a_connection_is_offered_when_it_is_asked_for_and_taken_back_at_its_end() {
    let (g, ends) = with_sockets(1);
    for round in 1..=3 {
        offered(&g, 2);
        assert_eq!(opened(&g, 2), 0);
        let channel = ends[0].channel.lock().unwrap().clone().unwrap();
        assert!(channel.is_open());
        // There is one place, and it's taken.
        refused(&g, SERVICE);
        g.no_replies();
        // The host has had enough, and then the guest, or the other way round.
        if round % 2 == 0 {
            g.post(&message(7, &[2]));
        } else {
            g.bridge.hang_up(&channel);
        }
        assert_eq!(g.reply(2), message(2, &[2]));
        assert!(!channel.is_open());
        g.bridge.hang_up(&channel);
        g.post(&message(7, &[2]));
        g.no_replies();
        assert_eq!(*ends[0].closes.lock().unwrap(), round);
        // Until the guest has let go of it, it's nobody else's.
        refused(&g, SERVICE);
        assert_ne!(opened_again(&g, 2), 0, "nor is it opened again");
        g.post(&message(13, &[2]));
        g.no_replies();
        // One that is over means nothing for the next.
        g.bridge.hang_up(&channel);
        g.no_replies();
    }
}

#[test]
fn each_connection_has_its_own_place() {
    let (g, ends) = with_sockets(3);
    for relid in 2..=4 {
        offered(&g, relid);
    }
    refused(&g, SERVICE);
    assert_eq!(opened(&g, 3), 0);
    let channel = ends[1].channel.lock().unwrap().clone().unwrap();
    g.bridge.hang_up(&channel);
    assert_eq!(g.reply(2), message(2, &[3]));
    g.post(&message(13, &[3]));
    offered(&g, 3);
    assert!([0, 2].iter().all(|&other: &usize| ends[other].channel.lock().unwrap().is_none()));
}

#[test]
fn nobody_listens_where_there_is_no_end() {
    let (g, ends) = with_sockets(1);
    refused(&g, [0x99; 16]);
    // Not at a device's either that is no socket.
    refused(&g, [0xab; 16]);
    ends[0].not_ready.store(true, Ordering::Release);
    refused(&g, SERVICE);
    assert_eq!(g.post_on(1, &connect(SERVICE)[..39]), HV_STATUS_INVALID_PARAMETER);
    g.no_replies();
    // An older guest knows of none.
    let g = Guest::new();
    g.connect(VMBUS_VERSION_WIN8_1);
    assert_eq!(g.post_on(1, &connect(SERVICE)), HV_STATUS_INVALID_PARAMETER);
}

#[test]
fn a_connection_that_does_not_open_is_taken_back() {
    let (g, ends) = with_sockets(1);
    ends[0].fails.store(true, Ordering::Release);
    offered(&g, 2);
    assert_ne!(opened(&g, 2), 0);
    assert_eq!(g.reply(2), message(2, &[2]));
    g.post(&message(13, &[2]));
    ends[0].fails.store(false, Ordering::Release);
    // One that the guest leaves lying gives its place to another in the end, and not at once.
    offered(&g, 2);
    refused(&g, SERVICE);
    g.no_replies();
    g.bridge.bus.lock().unwrap().offers[1].since = None;
    g.post(&connect(SERVICE));
    assert_eq!(g.reply(2), message(2, &[2]));
    g.reply(23);
    g.post(&message(13, &[2]));
    offered(&g, 2);
}

#[test]
fn a_new_start_forgets_every_connection() {
    let (g, ends) = with_sockets(2);
    offered(&g, 2);
    assert_eq!(opened(&g, 2), 0);
    offered(&g, 3);
    g.bridge.reset();
    assert!(*ends[0].closes.lock().unwrap() == 1);
    g.connect(VMBUS_VERSION_WIN10_V5_3);
    offered(&g, 2);
    offered(&g, 3);
}

/// However often it asks, the guest has only so many answers waiting for it.
#[test]
fn a_guest_that_keeps_asking_fills_nothing() {
    let (g, _ends) = with_sockets(1);
    g.synic.slot_busy.store(true, Ordering::Release);
    let mut asked = 0;
    while g.post_on(1, &connect(SERVICE)) == HV_STATUS_SUCCESS {
        asked += 1;
    }
    assert_eq!(asked, MAX_PENDING);
    // What ends one has its place all the same.
    g.post(&message(7, &[2]));
    assert_eq!(g.bridge.bus.lock().unwrap().pending.len(), MAX_PENDING + 1);
}

const CALLER: VmbusGuid = VmbusGuid([0x53; 16]);

/// Calls the guest on the channel 2, which it is offered as one that the host asks for.
fn called(g: &Guest) {
    assert!(g.bridge.call(2, CALLER));
    let offer = g.reply(1);
    assert_eq!((&offer[8..24], &offer[24..40]), (&SERVICE[..], &CALLER.0[..]));
    assert_eq!(le16(&offer, 56), 0x2011);
    let mut from_host = [0; 120];
    from_host[4] = 1;
    assert_eq!(&offer[60..180], &from_host);
    assert_eq!(le32(&offer, 184), 2);
    g.no_replies();
}

#[test]
fn a_call_is_offered_unasked_and_taken_back_at_its_end() {
    let (g, ends) = with_sockets(1);
    for closes in 1..=2 {
        called(&g);
        assert!(!g.bridge.call(2, CALLER), "one at a time");
        assert_eq!(opened(&g, 2), 0);
        assert!(!g.bridge.call(2, CALLER));
        g.bridge.end_call(2);
        assert_eq!(g.reply(2), message(2, &[2]));
        assert_eq!(*ends[0].closes.lock().unwrap(), closes);
        g.bridge.end_call(2);
        assert!(!g.bridge.call(2, CALLER), "the guest has it still");
        g.no_replies();
        g.post(&message(13, &[2]));
    }
    // Nobody takes this one.
    called(&g);
    g.bridge.end_call(2);
    assert_eq!(g.reply(2), message(2, &[2]));
    assert_ne!(opened(&g, 2), 0, "too late");
    g.post(&message(13, &[2]));
    called(&g);
}

#[test]
fn only_a_guest_that_has_found_the_bus_is_called_and_only_at_a_socket() {
    let g = Guest::new();
    assert_eq!(g.bridge.register_device(Arc::<End>::default()), Ok(2));
    assert!(!g.bridge.call(2, CALLER));
    g.connect(VMBUS_VERSION_WIN10_V5_3);
    for relid in [0, 1, 3, u32::MAX] {
        assert!(!g.bridge.call(relid, CALLER), "{relid}");
    }
    g.no_replies();
    called(&g);
    g.bridge.reset();
    assert!(!g.bridge.call(2, CALLER));
    g.connect(VMBUS_VERSION_WIN10_V5_3);
    called(&g);
    // An older one knows of none.
    let g = Guest::new();
    assert_eq!(g.bridge.register_device(Arc::<End>::default()), Ok(2));
    g.connect(VMBUS_VERSION_WIN8_1);
    assert!(!g.bridge.call(2, CALLER));
}
