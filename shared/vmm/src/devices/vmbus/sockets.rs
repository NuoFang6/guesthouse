// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Hyper-V sockets on the bus. There is a channel for each connection, and it's there only for that long: the guest
//! asks for a connection to a service, is offered a channel for it, and opens that. When either side has had
//! enough the host takes the offer back, and the guest says when it has let go of the channel.
//!
//! Where a program on this PC calls the guest, the host offers the channel unasked, and the rest is the same.
//!
//! The devices behind them are there from the start, each for one connection at a time, so a guest can have no more
//! of them than there are.

use std::time::{Duration, Instant};

use super::proto::{VMBUS_VERSION_WIN10, called_offer, refused, rescind, socket_offer};
use super::{Bus, VmbusBridge, VmbusChannelHandle, VmbusGuid};

/// How long the guest has to open a channel that it asked for. Linux gives up on a connection after two seconds.
const OPENED_WITHIN: Duration = Duration::from_secs(30);

impl Bus {
    /// Answers the guest's wish for a connection from its `endpoint` to `service`.
    pub(super) fn connect(&mut self, endpoint: VmbusGuid, service: VmbusGuid) -> Vec<u8> {
        let is_of = |offer: &super::channel::Offer| {
            offer.device.is_socket() && offer.device.config().class_id == service
        };
        let free =
            self.offers.iter().position(|offer| is_of(offer) && !offer.offered && offer.device.is_ready());
        let Some(index) = free else {
            // The next one may find a place that one of these had.
            for index in 0..self.offers.len() {
                let offer = &self.offers[index];
                let late = offer.since.is_none_or(|since| since.elapsed() > OPENED_WITHIN);
                if is_of(offer) && offer.open.is_none() && late {
                    self.take_back(index as u32 + 1);
                }
            }
            return refused(endpoint, service);
        };
        let offer = &mut self.offers[index];
        offer.offered = true;
        offer.since = Some(Instant::now());
        socket_offer(index as u32 + 1, endpoint, offer.device.config())
    }

    /// Ends the connection on the channel `relid`, if it's one's. This is said once for each that the guest was
    /// offered, so there is always room for it.
    pub(super) fn take_back(&mut self, relid: u32) {
        let Some(offer) = self.offers.get_mut(relid.wrapping_sub(1) as usize) else { return };
        if !offer.is_connected() {
            return;
        }
        offer.rescinded = true;
        self.close(relid);
        if let Some(contact) = self.contact {
            self.pending.push_back((contact.target, rescind(relid)));
        }
    }
}

impl VmbusBridge {
    /// Offers the guest a connection to the service of the socket on the channel `relid`, from `endpoint`, and says
    /// whether it could. It can't before the guest has found the bus, or while it still has the one before.
    pub fn call(&self, relid: u32, endpoint: VmbusGuid) -> bool {
        let mut bus = self.bus.lock().unwrap();
        let Some(contact) = bus.contact.filter(|contact| contact.version >= VMBUS_VERSION_WIN10) else {
            return false;
        };
        let offer = bus.offers.get_mut(relid.wrapping_sub(1) as usize);
        let Some(offer) = offer.filter(|offer| offer.device.is_socket() && !offer.offered) else {
            return false;
        };
        offer.offered = true;
        offer.since = Some(Instant::now());
        let offer = called_offer(relid, endpoint, offer.device.config());
        // There is always room, as the next one waits until the guest has let go of this one.
        bus.pending.push_back((contact.target, offer));
        if bus.drain(self.synic.as_ref()) {
            bus.late.ask();
        }
        true
    }

    /// Takes back what [`Self::call`] offered, whether the guest has opened it or not.
    pub fn end_call(&self, relid: u32) {
        let mut bus = self.bus.lock().unwrap();
        bus.take_back(relid);
        if bus.drain(self.synic.as_ref()) {
            bus.late.ask();
        }
    }

    /// Ends the connection that `channel` is of, for the device behind it. It does nothing if the guest has ended it
    /// already. The device hears of it as of any other close, and must hold nothing that it needs for that.
    pub fn hang_up(&self, channel: &VmbusChannelHandle) {
        let relid = channel.channel_id();
        let mut bus = self.bus.lock().unwrap();
        if bus.binding(relid).is_some_and(|binding| binding.is_of(channel)) {
            bus.take_back(relid);
            if bus.drain(self.synic.as_ref()) {
                bus.late.ask();
            }
        }
    }
}
