// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! [`NetHelperFrameBridge`] to a helper this process starts itself, see `helper/windows.rs`.

use super::super::helper::{NetHelperProgram, NetHelperSetup};
use super::super::helper_client::{NetHelperClient, Shared};
use super::{NetHelperFrameBridge, init_net_shm};
use crate::NetConfig;
use crate::fd::{AsRawFd, OwnedFd, RawFd};
use crate::shm::{drain_doorbell_fd, new_event};
use std::io;
use std::path::Path;
use std::sync::atomic::Ordering;

/// The longest sleep between two looks at the rings during a reset.
const RESET_LOOK_MS: u32 = 32;

impl NetHelperFrameBridge {
    /// Starts `program` as the helper of a guest and waits until its network runs. No thread is left
    /// running here.
    pub fn spawn(program: &NetHelperProgram, setup: &NetHelperSetup) -> io::Result<Self> {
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
        let client = NetHelperClient::spawn(program, &setup, &shared)?;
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

    /// Has the helper forget everything of the guest's, and waits until it has. That is over early when the
    /// helper ends, or when nobody `wants` it any more: `false` then, and no frame may be sent before
    /// another reset went to its end.
    pub fn reset(&self, wanted: impl Fn() -> bool) -> bool {
        let mut tx = self.tx_state.lock().unwrap_or_else(|e| e.into_inner());
        let _rx_guard = self.rx_state.lock().unwrap_or_else(|e| e.into_inner());
        let epoch = |ring| self.shm.ring_hdr_at(ring).epoch.load(Ordering::Acquire);
        let epochs = || (epoch(self.tx_ring_off), epoch(self.rx_ring_off));

        // One that was asked for and not waited for is as good as a new one, as nothing was sent since. A
        // second one could come when the next driver's frames are in the rings already.
        let before = tx.asked_at.unwrap_or_else(|| {
            let now = epochs();
            self.with_client(|client| client.send_reset());
            now
        });
        tx.asked_at = Some(before);
        let mut sleep_ms = 1;
        loop {
            let now = epochs();
            if now.0 != before.0 && now.1 != before.1 {
                break;
            }
            if !wanted() {
                return false;
            }
            if self.with_client(|client| client.ended(sleep_ms)).unwrap_or(true) {
                break;
            }
            sleep_ms = RESET_LOOK_MS.min(2 * sleep_ms);
        }
        tx.asked_at = None;
        self.start_over(&mut tx);
        true
    }

    fn with_client<T>(&self, ask: impl FnOnce(&mut NetHelperClient) -> T) -> Option<T> {
        self.client.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(ask)
    }
}
