// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the card has besides on a Windows host: it starts its helper itself, and its thread sleeps on events.

use std::io;

use kosm_bus_host::fd::RawFd;
use kosm_bus_host::net::{NetHelperFrameBridge, NetHelperHandles, NetHelperProgram, NetHelperSetup};

use super::HelperNetCard;
use crate::os::{EventPoller, PollEvent, WakePipe};

const KICK: u64 = 0;
const HELPER: u64 = 1;

pub(crate) struct Wake {
    kick: WakePipe,
    everything: EventPoller,
    /// For after the helper's end, whose event stays signaled.
    only_kicks: EventPoller,
}

/// Has the helper forget the guest's connections. That takes as long as the helper does, or until the driver
/// isn't there any more that it is for.
pub(crate) fn reset(bridge: &NetHelperFrameBridge, wanted: impl Fn() -> bool) {
    bridge.reset(wanted);
}

impl Wake {
    pub(crate) fn new(bridge: &NetHelperFrameBridge) -> io::Result<Self> {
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

    pub(crate) fn kick(&self) {
        self.kick.wake();
    }

    /// Sleeps until a kick or the helper, if there still is one. `true` when it was the helper.
    pub(crate) fn wait(&self, helper: Option<&NetHelperFrameBridge>) -> bool {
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
        Self::spawn_as(&Self::this_program()?, setup)
    }

    /// The machine is paused, or goes on.
    pub fn set_paused(&self, paused: bool) {
        self.shared.bridge.hold_guest(paused);
    }

    /// This program as a net helper.
    pub(crate) fn this_program() -> io::Result<NetHelperProgram> {
        #[cfg(test)]
        return Ok(super::tests::helper("helper"));
        #[cfg(not(test))]
        Ok(NetHelperProgram { path: std::env::current_exe()?, arguments: vec![NET_HELPER.into()] })
    }

    pub(super) fn spawn_as(program: &NetHelperProgram, setup: &NetHelperSetup) -> io::Result<Self> {
        let mtu = u16::try_from(setup.mtu)
            .map_err(|_| io::Error::other(format!("no card has an MTU of {}", setup.mtu)))?;
        Self::over(NetHelperFrameBridge::spawn(program, setup)?, setup.mac, mtu)
    }

    /// The card of a helper that is running already, which whoever started this process started for it with
    /// this address and MTU.
    pub fn adopt(handles: NetHelperHandles, mac: [u8; 6], mtu: u16) -> io::Result<Self> {
        Self::over(NetHelperFrameBridge::adopt(handles, mac, mtu.into())?, mac, mtu)
    }

    /// The ports of this PC that lead to the guest, in the order they were asked for, and whether each is a
    /// UDP one. There are none here if somebody else started the helper, who has them.
    pub fn bound_ports(&self) -> Vec<(u16, bool)> {
        self.shared.bridge.bound_ports()
    }
}
