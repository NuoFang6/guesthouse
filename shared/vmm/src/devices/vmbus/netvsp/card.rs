// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The card's thread between the guest's driver and the net helper. It's the same helper and the same way to it as
//! with the virtio card ([`HelperNetCard`](crate::virtio::HelperNetCard)): the helper has the NAT, the forwards
//! and every rule about what a guest may reach, and this card opens no socket.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

use kosm_bus_host::net::{FramePush, NetHelperFrameBridge};
#[cfg(windows)]
use kosm_bus_host::net::{NetHelperHandles, NetHelperProgram, NetHelperSetup};

use super::session::{Card, Delivery, Remark, Session};
use super::{Broken, offer};
use crate::devices::vmbus::{VmbusChannelConfig, VmbusChannelHandle, VmbusDevice};
use crate::error::VmmError;
use crate::mem::GuestMemory;
#[cfg(windows)]
use crate::virtio::HelperNetCard;
use crate::virtio::net::helper_card::{
    say,
    wake::{self, Wake},
};

/// Packets or frames taken from one side before the other has its turn.
const BATCH: usize = 64;
/// A guest can break the protocol as often as it likes, and must not fill the host's log with it.
const MAX_COMPLAINTS: u32 = 4;

#[derive(Default)]
struct State {
    /// The channel the guest has opened, until the thread takes it.
    next: Option<VmbusChannelHandle>,
    /// Counts what ends the driver there was.
    changes: u64,
    /// The thread may touch guest memory.
    serving: bool,
    end: bool,
}

pub(super) struct Shared {
    card: Card,
    pub(super) bridge: NetHelperFrameBridge,
    wake: Wake,
    state: Mutex<State>,
    let_go: Condvar,
    /// The thread is to let go of the channel it has.
    stop: AtomicBool,
    helper_gone: AtomicBool,
    complaints: AtomicU32,
    /// The log has heard of frames that were refused.
    said_refused: AtomicBool,
    /// The log has heard of frames that are too long for the guest.
    said_too_long: AtomicBool,
}

/// While there is one, the thread may touch guest memory. Whoever takes the channel away waits for its end, which
/// also comes if the thread panics.
struct Serving<'a>(&'a Shared);

impl Drop for Serving<'_> {
    fn drop(&mut self) {
        self.0.state().serving = false;
        self.0.let_go.notify_all();
    }
}

/// See the [module](super).
pub struct HyperVNetCard {
    pub(super) shared: Arc<Shared>,
    pub(super) thread: Mutex<Option<JoinHandle<()>>>,
}

impl HyperVNetCard {
    /// Starts this program again as the net helper of this card, and waits until the network is there. No thread
    /// runs here before [`Self::start_worker`].
    #[cfg(windows)]
    pub fn spawn(mem: Arc<GuestMemory>, setup: &NetHelperSetup) -> io::Result<Self> {
        Self::spawn_as(&HelperNetCard::this_program()?, mem, setup)
    }

    /// The card of a helper that is running already, which whoever started this process started for it with
    /// this address and MTU.
    #[cfg(windows)]
    pub fn adopt(
        handles: NetHelperHandles,
        mem: Arc<GuestMemory>,
        mac: [u8; 6],
        mtu: u16,
    ) -> io::Result<Self> {
        Self::over(NetHelperFrameBridge::adopt(handles, mac, mtu.into())?, mem, mac, mtu)
    }

    #[cfg(windows)]
    pub(super) fn spawn_as(
        program: &NetHelperProgram,
        mem: Arc<GuestMemory>,
        setup: &NetHelperSetup,
    ) -> io::Result<Self> {
        let mtu = u16::try_from(setup.mtu)
            .map_err(|_| io::Error::other(format!("no card has an MTU of {}", setup.mtu)))?;
        Self::over(NetHelperFrameBridge::spawn(program, setup)?, mem, setup.mac, mtu)
    }

    /// The card over a net helper that is there already.
    pub fn over(
        bridge: NetHelperFrameBridge,
        mem: Arc<GuestMemory>,
        mac: [u8; 6],
        mtu: u16,
    ) -> io::Result<Self> {
        let shared = Shared {
            card: Card { mem, mac, mtu },
            wake: Wake::new(&bridge)?,
            bridge,
            state: Mutex::default(),
            let_go: Condvar::new(),
            stop: AtomicBool::new(false),
            helper_gone: AtomicBool::new(false),
            complaints: AtomicU32::new(0),
            said_refused: AtomicBool::new(false),
            said_too_long: AtomicBool::new(false),
        };
        Ok(Self { shared: Arc::new(shared), thread: Mutex::default() })
    }

    pub fn start_worker(&self) -> io::Result<()> {
        let mut thread = self.thread.lock().unwrap_or_else(|e| e.into_inner());
        if thread.is_none() {
            let shared = Arc::clone(&self.shared);
            *thread = Some(thread::Builder::new().name("hyperv-net".to_owned()).spawn(move || shared.run())?);
        }
        Ok(())
    }

    /// The machine is paused, or goes on.
    #[cfg(windows)]
    pub fn set_paused(&self, paused: bool) {
        self.shared.bridge.hold_guest(paused);
    }

    /// The ports of this PC that lead to the guest, in the order they were asked for, and whether each is a
    /// UDP one. There are none here if somebody else started the helper, who has them.
    #[cfg(windows)]
    pub fn bound_ports(&self) -> Vec<(u16, bool)> {
        self.shared.bridge.bound_ports()
    }
}

impl Drop for HyperVNetCard {
    fn drop(&mut self) {
        self.shared.release().end = true;
        self.shared.wake.kick();
        if let Some(thread) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = thread.join();
        }
    }
}

/// The bus calls these with its own lock held, so none of them waits for more than the frame that the thread is
/// at, and the thread never asks anything of the bus.
impl VmbusDevice for HyperVNetCard {
    fn name(&self) -> &'static str {
        "hyperv-net"
    }

    fn config(&self) -> VmbusChannelConfig {
        offer(self.shared.card.mac)
    }

    fn on_open(&self, channel: VmbusChannelHandle, _user_data: &[u8; 120]) -> Result<(), VmmError> {
        let mut state = self.shared.release();
        state.next = Some(channel);
        self.shared.stop.store(false, Ordering::Release);
        drop(state);
        self.shared.wake.kick();
        Ok(())
    }

    fn on_close(&self) {
        drop(self.shared.release());
    }

    fn on_notify(&self, _channel: &VmbusChannelHandle) {
        self.shared.wake.kick();
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes the channel from the thread, which has let go of guest memory when this returns.
    fn release(&self) -> MutexGuard<'_, State> {
        let mut state = self.state();
        state.next = None;
        state.changes += 1;
        self.stop.store(true, Ordering::Release);
        self.wake.kick();
        while state.serving {
            state = self.let_go.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state
    }

    fn run(&self) {
        loop {
            let mut state = self.state();
            if state.end {
                return;
            }
            let changes = state.changes;
            let next = state.next.take();
            drop(state);
            let Some(channel) = next else {
                self.wait();
                continue;
            };
            // Nothing of the traffic of a driver before may reach this one. The helper can take its time over
            // this, so nobody waits for it: a driver that has gone by then is not served.
            wake::reset(&self.bridge, || self.state().changes == changes);
            let mut state = self.state();
            if state.changes != changes {
                continue;
            }
            state.serving = true;
            drop(state);
            let _serving = Serving(self);
            let link = !self.helper_gone.load(Ordering::Acquire);
            let mut session = Session::new(self.card.clone(), channel, link);
            if let Err(broken) = self.serve(&mut session) {
                self.complain(&session, broken);
            }
        }
    }

    /// The channel stays as it is until the guest closes it.
    fn complain(&self, session: &Session, Broken(what): Broken) {
        // One that was closed meanwhile broke nothing.
        if session.is_open() && self.complaints.fetch_add(1, Ordering::Relaxed) < MAX_COMPLAINTS {
            say(format_args!("the guest's network card waits for a restart of its driver, which {what}"));
        }
    }

    /// Says what is no reason to give up on the driver, and says it once, however often it happens.
    fn mention(&self, remark: Remark) {
        let Remark::Refused(what) = remark;
        if !self.said_refused.swap(true, Ordering::Relaxed) {
            say(format_args!("the guest's network card refuses frames of its driver, which {what}"));
        }
    }

    /// Sleeps until the guest or the helper wants something. `true` when the helper has just gone.
    fn wait(&self) -> bool {
        let connected = !self.helper_gone.load(Ordering::Acquire);
        if !self.wake.wait(connected.then_some(&self.bridge)) || self.bridge.take_wakes() {
            return false;
        }
        self.helper_gone.store(true, Ordering::Release);
        say(format_args!("the net helper has gone, so the guest's network card has no link"));
        true
    }

    fn serve(&self, session: &mut Session) -> Result<(), Broken> {
        let mut incoming = Incoming::default();
        // Both sides are to signal. Whatever came before they knew has to be seen before the sleep.
        let mut signals = false;
        session.want_signals(false);
        while !self.stop.load(Ordering::Acquire) {
            let sent = session.serve_guest(BATCH, &mut |frame| self.send(frame))?;
            let received = self.receive(session, &mut incoming)?;
            if let Some(remark) = session.take_remark() {
                self.mention(remark);
            }
            let more = !incoming.held && !incoming.full && self.bridge.has_rx_frames();
            if sent != 0 || received != 0 || more {
                if std::mem::take(&mut signals) {
                    session.want_signals(false);
                }
                continue;
            }
            if !signals {
                self.bridge.arm_rx_irq();
                session.want_signals(true);
                signals = true;
                continue;
            }
            if self.wait() {
                session.set_link(false)?;
            }
            // The helper signals once, and has to be asked again, also where all it had to say was that there's
            // room for the frame it had none for.
            session.want_signals(false);
            signals = false;
        }
        Ok(())
    }

    /// `false` when the helper has no room. It then says when it has.
    fn send(&self, frame: &[u8]) -> bool {
        // Without a helper it goes nowhere, and so does one that is no frame.
        self.helper_gone.load(Ordering::Acquire) || self.bridge.push_frame(frame) != FramePush::Full
    }

    fn receive(&self, session: &mut Session, incoming: &mut Incoming) -> Result<usize, Broken> {
        let mut taken = 0;
        incoming.full = !session.flush()?;
        while !incoming.full && taken < BATCH && !self.stop.load(Ordering::Acquire) {
            if !incoming.held && !self.bridge.recv_frame(&mut incoming.frame) {
                break;
            }
            let delivery = session.deliver(&incoming.frame)?;
            if let Delivery::TooLong(longest) = delivery
                && !self.said_too_long.swap(true, Ordering::Relaxed)
            {
                let len = incoming.frame.len();
                say(format_args!(
                    "the guest's network card drops a frame of {len} bytes and others like it, as its \
                     driver takes none above {longest}: --mtu is higher than the MTU in the guest"
                ));
            }
            incoming.held = delivery == Delivery::NoRoom;
            if incoming.held {
                break;
            }
            taken += 1;
        }
        // Nothing is kept back for what may still come.
        incoming.full = !session.flush()?;
        Ok(taken)
    }
}

/// A frame on its way to the guest.
#[derive(Default)]
struct Incoming {
    frame: Vec<u8>,
    /// The guest has no place for it yet.
    held: bool,
    /// Nor has it room for frames before this one, which the session has.
    full: bool,
}
