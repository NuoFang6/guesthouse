// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! [`NetHelperFrameBridge`] to a helper this process starts itself, see `helper/windows.rs`.

use super::super::helper::NetHelperSetup;
use super::super::helper_client::{NetHelperClient, Shared};
use super::{NetHelperFrameBridge, init_net_shm};
use crate::NetConfig;
use crate::fd::{AsRawFd, OwnedFd, RawFd};
use crate::shm::{drain_doorbell_fd, new_event};
use std::io;
use std::path::Path;
use std::process::Command;

impl NetHelperFrameBridge {
    /// Starts `command` as the helper of a guest and waits until its network runs. The program has to
    /// call [`run_net_helper`](super::super::helper::run_net_helper). No thread is left running here.
    pub fn spawn(command: &mut Command, setup: &NetHelperSetup) -> io::Result<Self> {
        let config = NetConfig { mac: setup.mac, num_queues: 1, mtu: setup.mtu, ..NetConfig::default() };
        let init = init_net_shm(Path::new(""), &config)?;
        let event = || new_event().map(OwnedFd::Handle);
        let (wake, tx_doorbell, rx_doorbell) = (event()?, event()?, event()?);
        let shared = Shared {
            section: init.shm.as_raw_fd(),
            wake: wake.as_raw_fd(),
            tx_doorbell: tx_doorbell.as_raw_fd(),
            rx_doorbell: rx_doorbell.as_raw_fd(),
        };
        let setup = NetHelperSetup { mac: init.mac, mtu: init.mtu, ..setup.clone() };
        let client = NetHelperClient::spawn(command, &setup, &shared)?;
        let mut bridge = Self::over(init, client, tx_doorbell, rx_doorbell)?;
        bridge.wake_rd = Some(wake);
        Ok(bridge)
    }

    /// The ports the forwards listen on, in the setup's order, and whether each is a UDP one.
    pub fn bound_ports(&self) -> Vec<(u16, bool)> {
        self.with_client(|client| client.bound_ports().to_vec()).unwrap_or_default()
    }

    /// Ready when the helper ends, as [`Self::wake_fd`] is when it wants the caller.
    pub fn helper_process(&self) -> Option<RawFd> {
        self.with_client(|client| client.process())
    }

    /// Takes back the wakes that have come. `false` once the helper has gone, which no later wake undoes.
    pub fn take_wakes(&self) -> bool {
        if let Some(wake) = &self.wake_rd {
            drain_doorbell_fd(wake.as_raw_fd());
        }
        self.with_client(|client| client.ping().is_ok()).unwrap_or(false)
    }

    fn with_client<T>(&self, ask: impl FnOnce(&mut NetHelperClient) -> T) -> Option<T> {
        self.client.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(ask)
    }
}
