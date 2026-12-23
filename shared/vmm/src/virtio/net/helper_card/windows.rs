// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the card has besides on a Windows host: it starts its helper itself, and its thread sleeps on events.

use std::io;
use std::process::Command;

use kosm_bus_host::fd::RawFd;
use kosm_bus_host::net::{NetHelperFrameBridge, NetHelperSetup};

use super::HelperNetCard;
use crate::os::{EventPoller, PollEvent, WakePipe};

const KICK: u64 = 0;
const HELPER: u64 = 1;

pub(super) struct Wake {
    kick: WakePipe,
    everything: EventPoller,
    /// For after the helper's end, whose event stays signaled.
    only_kicks: EventPoller,
}

impl Wake {
    pub(super) fn new(bridge: &NetHelperFrameBridge) -> io::Result<Self> {
        let kick = WakePipe::new()?;
        let (everything, only_kicks) = (EventPoller::new()?, EventPoller::new()?);
        for poller in [&everything, &only_kicks] {
            poller.register(kick.read_raw(), KICK, true, false)?;
        }
        for helper in [bridge.wake_fd(), bridge.helper_process()] {
            let Some(RawFd::Handle(event)) = helper else {
                return Err(io::Error::other("the net helper has no event to wait for"));
            };
            everything.register(event, HELPER, true, false)?;
        }
        Ok(Self { kick, everything, only_kicks })
    }

    pub(super) fn kick(&self) {
        self.kick.wake();
    }

    /// Sleeps until a kick or the helper, if there still is one. `true` when it was the helper.
    pub(super) fn wait(&self, helper: Option<&NetHelperFrameBridge>) -> bool {
        let poller = if helper.is_some() { &self.everything } else { &self.only_kicks };
        let mut events = [PollEvent::default(); 3];
        // It has nothing to fail on, as the poller has handles of its own.
        let count = poller.wait(&mut events, None).unwrap_or(0);
        let came = |token| events[..count].iter().any(|event| event.token == token);
        if came(KICK) {
            self.kick.drain();
        }
        came(HELPER)
    }
}

/// The first argument of this program where it is to be a card's net helper and nothing else.
pub const NET_HELPER: &str = "net-helper";

impl HelperNetCard {
    /// Starts this program again as the net helper of this card, and waits until the network is there. The
    /// program has to call [`run_net_helper`](kosm_bus_host::net::run_net_helper) when its first argument is
    /// [`NET_HELPER`]. No thread runs here before [`Self::start_worker`].
    pub fn spawn(setup: &NetHelperSetup) -> io::Result<Self> {
        #[cfg(test)]
        let mut command = super::tests::helper("helper");
        #[cfg(not(test))]
        let mut command = Command::new(std::env::current_exe()?);
        #[cfg(not(test))]
        command.arg(NET_HELPER);
        Self::spawn_as(&mut command, setup)
    }

    pub(super) fn spawn_as(command: &mut Command, setup: &NetHelperSetup) -> io::Result<Self> {
        let mtu = u16::try_from(setup.mtu)
            .map_err(|_| io::Error::other(format!("no card has an MTU of {}", setup.mtu)))?;
        Self::over(NetHelperFrameBridge::spawn(command, setup)?, setup.mac, mtu)
    }

    /// The ports of this PC that lead to the guest, in the order they were asked for, and whether each is a
    /// UDP one.
    pub fn bound_ports(&self) -> Vec<(u16, bool)> {
        self.shared.bridge.bound_ports()
    }
}
