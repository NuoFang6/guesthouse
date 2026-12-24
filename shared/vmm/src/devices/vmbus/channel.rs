// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Channel lifetime and notification dispatch. A device can keep its handle
//! after close, but that handle must never access the released guest pages.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::os::{AsRawObject, EventPoller, OwnedObject, PollEvent, RawObject, WakePipe, take_event};

use super::gpadl::{GuestBuffer, Ready};
use super::ring::Rings;
use super::{
    BufferRange, Bus, SynicBackend, VMBUS_MESSAGE_SINT, VmbusBridge, VmbusChannelHandle,
    VmbusChannelTransport, VmbusDevice, VmbusPacket, VmbusPacketKind, VmmError,
};

struct Channel {
    relid: u32,
    open_id: u32,
    vp: AtomicU32,
    synic: Arc<dyn SynicBackend>,
    rings: Mutex<Option<Rings>>,
    /// The guest hasn't heard of what is in its ring. Only used with the rings locked.
    owes_signal: AtomicBool,
    late: Arc<Late>,
    buffers: Ready,
}

impl Channel {
    fn signal(&self) -> Result<(), VmmError> {
        self.synic.signal_event_flag(self.vp.load(Ordering::Acquire), VMBUS_MESSAGE_SINT, self.relid as u16)
    }

    /// Signals if that is due after a look at the rings. The guest can have the interrupt masked for a moment,
    /// which says nothing about the rings, where everything is as it should be by now. As the next packet isn't
    /// the first in the ring and needs no signal of its own, the one that was lost is made up for with it, or by
    /// the worker if that is sooner. The guest may wait for this very packet, and then there is no next one.
    fn tell(&self, due: bool) {
        if due || self.owes_signal.load(Ordering::Relaxed) {
            let owes = self.signal().is_err();
            if owes && !self.owes_signal.load(Ordering::Relaxed) {
                self.late.ask();
            }
            self.owes_signal.store(owes, Ordering::Relaxed);
        }
    }

    /// Give a signal that the guest didn't take again. Says whether it's still owed.
    fn signal_again(&self) -> bool {
        let guard = self.rings.lock().unwrap();
        let owes = guard.is_some() && self.owes_signal.load(Ordering::Relaxed) && self.signal().is_err();
        self.owes_signal.store(owes, Ordering::Relaxed);
        owes
    }
}

fn closed() -> VmmError {
    VmmError::bad_argument("VMBus channel is closed")
}

impl VmbusChannelTransport for Channel {
    fn channel_id(&self) -> u32 {
        self.relid
    }

    fn connection_id(&self) -> u32 {
        self.relid
    }

    fn open_id(&self) -> u32 {
        self.open_id
    }

    fn is_open(&self) -> bool {
        self.rings.lock().unwrap().is_some()
    }

    fn can_send(&self, len: usize) -> bool {
        self.rings.lock().unwrap().as_ref().is_some_and(|r| r.to_guest.can_send(len))
    }

    fn send_packet(
        &self,
        kind: VmbusPacketKind,
        flags: u16,
        transaction_id: u64,
        payload: &[u8],
    ) -> Result<bool, VmmError> {
        let guard = self.rings.lock().unwrap();
        let ring = &guard.as_ref().ok_or_else(closed)?.to_guest;
        let sent = ring.send(kind, flags, transaction_id, payload)?;
        self.tell(sent == Some(true));
        Ok(sent.is_some())
    }

    fn send_transfer_pages(
        &self,
        transaction_id: u64,
        buffer: u16,
        ranges: &[BufferRange],
        payload: &[u8],
    ) -> Result<bool, VmmError> {
        let guard = self.rings.lock().unwrap();
        let ring = &guard.as_ref().ok_or_else(closed)?.to_guest;
        let sent = ring.send_transfer_pages(transaction_id, buffer, ranges, payload)?;
        self.tell(sent == Some(true));
        Ok(sent.is_some())
    }

    fn guest_buffer(&self, handle: u32) -> Option<GuestBuffer> {
        let open = self.rings.lock().unwrap();
        open.as_ref().and_then(|_| self.buffers.buffer(self.relid, handle))
    }

    fn try_recv_packet(&self) -> Result<Option<VmbusPacket>, VmmError> {
        let guard = self.rings.lock().unwrap();
        let ring = &guard.as_ref().ok_or_else(closed)?.from_guest;
        let received = ring.recv()?;
        self.tell(received.as_ref().is_some_and(|(_, signal)| *signal));
        Ok(received.map(|(packet, _)| packet))
    }

    fn notify_guest(&self) -> Result<(), VmmError> {
        let guard = self.rings.lock().unwrap();
        guard.as_ref().ok_or_else(closed)?;
        self.signal()
    }

    fn set_host_interrupt_mask(&self, masked: bool) {
        if let Some(rings) = self.rings.lock().unwrap().as_ref() {
            let _ = rings.from_guest.mask(masked);
        }
    }
}

pub(super) struct Offer {
    pub device: Arc<dyn VmbusDevice>,
    pub offered: bool,
    pub open: Option<Arc<Binding>>,
    /// Taken back by us, which only a socket's is. The guest still has to say that it has let go of it.
    pub rescinded: bool,
    /// When it was last offered, for a socket that the guest never opens.
    pub since: Option<Instant>,
}

impl Offer {
    pub fn new(device: Arc<dyn VmbusDevice>) -> Self {
        Self { device, offered: false, open: None, rescinded: false, since: None }
    }

    /// Whether this is a socket that the guest has, whatever it does with it.
    pub fn is_connected(&self) -> bool {
        self.device.is_socket() && self.offered && !self.rescinded
    }
}

pub(super) struct Binding {
    pub gpadl: u32,
    channel: Arc<Channel>,
    device: Arc<dyn VmbusDevice>,
    event: Option<OwnedObject>,
    // Serialize synchronous hypercalls and eventfd callbacks with on_close.
    callback: Mutex<()>,
}

pub(super) struct OpenRequest<'a> {
    pub relid: u32,
    pub open_id: u32,
    pub gpadl: u32,
    pub vp: u32,
    pub buffers: Ready,
    pub late: Arc<Late>,
    pub user_data: &'a [u8; 120],
}

#[cfg(not(target_os = "macos"))]
fn bind_event(synic: &dyn SynicBackend, relid: u32) -> Result<Option<OwnedObject>, VmmError> {
    #[cfg(target_os = "linux")]
    let event = OwnedObject::from(super::synic::new_eventfd()?);
    #[cfg(windows)]
    let event = crate::os::new_notify_event()?;
    match synic.register_eventfd(relid, event.as_raw_object()) {
        Ok(()) => Ok(Some(event)),
        Err(VmmError::Unsupported(_) | VmmError::NoDevice | VmmError::Os(libc::ENOTTY)) => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(target_os = "macos")]
fn bind_event(_: &dyn SynicBackend, _: u32) -> Result<Option<OwnedObject>, VmmError> {
    Ok(None)
}

impl Binding {
    pub fn open(
        request: OpenRequest<'_>,
        rings: Rings,
        device: Arc<dyn VmbusDevice>,
        synic: Arc<dyn SynicBackend>,
        worker: Option<&Worker>,
    ) -> Result<Arc<Self>, VmmError> {
        let event = bind_event(synic.as_ref(), request.relid)?;
        let channel = Arc::new(Channel {
            relid: request.relid,
            open_id: request.open_id,
            vp: AtomicU32::new(request.vp),
            synic,
            rings: Mutex::new(Some(rings)),
            owes_signal: AtomicBool::new(false),
            late: request.late,
            buffers: request.buffers,
        });
        let binding =
            Arc::new(Self { gpadl: request.gpadl, channel, device, event, callback: Mutex::new(()) });
        if let Some(worker) = worker
            && let Err(e) = worker.register(&binding)
        {
            binding.unbind(None);
            return Err(e.into());
        }
        let handle = VmbusChannelHandle::from_transport(binding.channel.clone());
        if let Err(e) = binding.device.on_open(handle, request.user_data) {
            binding.close(worker, false);
            return Err(e);
        }
        Ok(binding)
    }

    /// Whether `handle` is of this opening of the channel, and of no earlier one.
    pub fn is_of(&self, handle: &VmbusChannelHandle) -> bool {
        std::ptr::addr_eq(Arc::as_ptr(&self.channel), Arc::as_ptr(&handle.0))
    }

    pub fn set_vp(&self, vp: u32) {
        self.channel.vp.store(vp, Ordering::Release);
    }

    pub fn notify(&self) {
        let _callback = self.callback.lock().unwrap();
        if self.channel.is_open() {
            self.device.on_notify(&VmbusChannelHandle::from_transport(self.channel.clone()));
        }
    }

    pub fn signal_again(&self) -> bool {
        self.channel.signal_again()
    }

    /// The guest has signaled this channel by a call that came to us.
    pub fn signal(&self) {
        // KVM sets the event without us. The Windows hypervisor leaves it to us, and as with KVM the worker does
        // the rest, not the guest's processor. Setting it again changes nothing until the worker has taken it.
        #[cfg(windows)]
        if let Some(event) = &self.event
            && crate::os::signal_event(event.as_raw_object()).is_ok()
        {
            return;
        }
        self.notify();
    }

    fn unbind(&self, worker: Option<&Worker>) {
        if let Some(event) = &self.event {
            let fd = event.as_raw_object();
            if let Some(worker) = worker {
                let _ = worker.dispatch.poller.deregister(fd);
                worker.dispatch.wake.wake();
            }
            let _ = self.channel.synic.unregister_eventfd(self.channel.relid, fd);
        }
    }

    pub fn close(&self, worker: Option<&Worker>, reset: bool) {
        // Stop further reads before waiting for a callback that may still
        // be draining a ring the guest continuously refills.
        self.channel.rings.lock().unwrap().take();
        let _callback = self.callback.lock().unwrap();
        self.unbind(worker);
        if reset {
            self.device.on_reset();
        } else {
            self.device.on_close();
        }
    }
}

// Token zero wakes the worker. Channel relids occupy only the low 32 bits.
const EOM_TAG: u64 = 1 << 63;

/// Asks the worker to give the guest again what it didn't take.
#[derive(Default)]
pub(super) struct Late(Mutex<(bool, Option<Arc<Dispatch>>)>);

impl Late {
    pub fn ask(&self) {
        let mut late = self.0.lock().unwrap();
        late.0 = true;
        if let Some(worker) = &late.1 {
            worker.wake.wake();
        }
    }

    fn asked(&self) -> bool {
        std::mem::take(&mut self.0.lock().unwrap().0)
    }
}

/// When the worker tries that. A guest has its interrupt masked for a moment as a rule, but one that has turned it
/// off for good is asked once a second at most.
#[derive(Default)]
struct Retry(Option<(Instant, Duration)>);

impl Retry {
    const SOON: Duration = Duration::from_millis(1);
    const SELDOM: Duration = Duration::from_secs(1);

    /// There is something new. It doesn't put off what is due before.
    fn soon(&mut self, now: Instant) {
        let soon = now + Self::SOON;
        self.0 = Some((self.0.map_or(soon, |(at, _)| at.min(soon)), Self::SOON));
    }

    fn is_due(&self, now: Instant) -> bool {
        self.0.is_some_and(|(at, _)| at <= now)
    }

    fn tried(&mut self, now: Instant, owes: bool) {
        self.0 = self.0.filter(|_| owes).map(|(_, delay)| {
            let delay = (delay * 2).min(Self::SELDOM);
            (now + delay, delay)
        });
    }

    fn left(&self, now: Instant) -> Option<Duration> {
        self.0.map(|(at, _)| at.saturating_duration_since(now))
    }
}

struct Dispatch {
    poller: EventPoller,
    wake: WakePipe,
    stop: AtomicBool,
}

pub(super) struct Worker {
    dispatch: Arc<Dispatch>,
    thread: JoinHandle<()>,
}

impl Worker {
    pub fn start(
        bus: Weak<Mutex<Bus>>,
        synic: Arc<dyn SynicBackend>,
        offers: &[Offer],
        late: Arc<Late>,
    ) -> io::Result<Self> {
        let dispatch = Arc::new(Dispatch {
            poller: EventPoller::new()?,
            wake: WakePipe::new()?,
            stop: AtomicBool::new(false),
        });
        dispatch.poller.register(dispatch.wake.read_raw(), 0, true, false)?;
        // All VPs share one FIFO, so only the fd is needed to retry delivery.
        for (_, fd) in synic.eom_resample_fds() {
            dispatch.poller.register(fd, EOM_TAG | fd as u64, true, false)?;
        }
        for binding in offers.iter().filter_map(|offer| offer.open.as_ref()) {
            dispatch.register(binding)?;
        }
        late.0.lock().unwrap().1 = Some(dispatch.clone());
        let runner = dispatch.clone();
        let thread = thread::Builder::new()
            .name("vmbus-evfd".into())
            .spawn(move || runner.run(bus, synic.as_ref(), &late))?;
        Ok(Self { dispatch, thread })
    }

    fn register(&self, binding: &Binding) -> io::Result<()> {
        self.dispatch.register(binding)?;
        self.dispatch.wake.wake();
        Ok(())
    }

    pub fn shutdown(self) {
        self.dispatch.stop.store(true, Ordering::Release);
        self.dispatch.wake.force_wake();
        let _ = self.thread.join();
    }
}

impl Dispatch {
    fn register(&self, binding: &Binding) -> io::Result<()> {
        if let Some(event) = &binding.event {
            self.poller.register(event.as_raw_object(), u64::from(binding.channel.relid), true, false)?;
        }
        Ok(())
    }

    fn run(&self, bus: Weak<Mutex<Bus>>, synic: &dyn SynicBackend, late: &Late) {
        let mut events = [PollEvent::default(); 32];
        let mut retry = Retry::default();
        while !self.stop.load(Ordering::Acquire) {
            if late.asked() {
                retry.soon(Instant::now());
            }
            if retry.is_due(Instant::now()) {
                let Some(bus) = bus.upgrade() else { return };
                let owes = VmbusBridge::give_again(&bus, synic);
                retry.tried(Instant::now(), owes);
            }
            // Without an end while the guest is owed nothing.
            let count = match self.poller.wait(&mut events, retry.left(Instant::now())) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            for event in &events[..count] {
                if event.token == 0 {
                    self.wake.drain();
                    continue;
                }
                let Some(bus) = bus.upgrade() else { return };
                if event.token & EOM_TAG != 0 {
                    // The worker holds the backend owning this event. Taking it once
                    // consumes all coalesced EOMs.
                    if take_event((event.token & !EOM_TAG) as RawObject) {
                        VmbusBridge::retry_pending(&bus, synic, late);
                    }
                    continue;
                }
                let binding = bus.lock().unwrap().binding(event.token as u32);
                // A stale event from an earlier open can't notify a new channel:
                // the new event must itself be signaled.
                if let Some(binding) = binding
                    && let Some(event) = binding.event.as_ref()
                    && take_event(event.as_raw_object())
                {
                    binding.notify();
                }
            }
        }
    }
}
