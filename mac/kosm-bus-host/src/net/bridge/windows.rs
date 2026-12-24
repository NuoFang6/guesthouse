// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! [`NetHelperFrameBridge`] to a helper this process starts itself, see `helper/windows.rs`.

use super::super::InitializedNetShm;
use super::super::helper::{NetHelperProgram, NetHelperSetup};
use super::super::helper_client::{NetHelperClient, NetHelperHandles, Shared, over_within};
use super::{NetHelperFrameBridge, TxProducerState, init_net_shm};
use crate::NetConfig;
use crate::fd::{AsRawFd, OwnedFd, RawFd};
use crate::shm::{ShmRegion, drain_doorbell_fd, new_event};
use guesthouse_kosm_bus_proto::{KOSM_BUS_BAR4_NET_SIZE, net_arena_size_for_queues};
use std::io;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, MutexGuard};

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
            switch_port: None,
            // The one with the guest has nobody to pass on.
            datagrams: None,
        };
        let setup = NetHelperSetup { mac: init.mac, mtu: init.mtu, ..setup.clone() };
        let client = NetHelperClient::spawn(program, &setup, &shared)?;
        let mut bridge = Self::over(init, client, tx_doorbell, rx_doorbell)?;
        bridge.wake_rd = Some(wake);
        Ok(bridge)
    }

    /// Takes over a helper that another process started for this one with [`start_net_helper`], for a card with
    /// this address and MTU.
    ///
    /// [`start_net_helper`]: crate::net::start_net_helper
    pub fn adopt(handles: NetHelperHandles, mac: [u8; 6], mtu: u32) -> io::Result<Self> {
        let NetHelperHandles { section, wake, tx_doorbell, rx_doorbell, reset, helper, lifeline } = handles;
        let shm = Arc::new(ShmRegion::map_fd(OwnedFd::Handle(section), KOSM_BUS_BAR4_NET_SIZE as usize)?);
        let header = shm.net_header();
        if (header.mac_bytes(), header.mtu.load(Ordering::Relaxed)) != (mac, mtu) {
            let why = "the net helper was started for a card with another MAC address or MTU";
            return Err(io::Error::new(io::ErrorKind::InvalidInput, why));
        }
        let arena_size = net_arena_size_for_queues(1).expect("one queue has an arena");
        let init = InitializedNetShm { shm, num_queues: 1, mtu, mac, arena_size };
        let client = NetHelperClient::adopted(helper, lifeline, reset);
        let [tx_doorbell, rx_doorbell, wake] = [tx_doorbell, rx_doorbell, wake].map(OwnedFd::Handle);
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
    /// another reset went to its end. Other threads may send and take none meanwhile.
    pub fn reset(&self, wanted: impl Fn() -> bool) -> bool {
        let epoch = |ring| self.shm.ring_hdr_at(ring).epoch.load(Ordering::Acquire);
        let epochs = || (epoch(self.tx_ring_off), epoch(self.rx_ring_off));

        // One that was asked for and not waited for is as good as a new one, as nothing was sent since. A
        // second one could come when the next driver's frames are in the rings already.
        let before = *self.lock_tx().asked_at.get_or_insert_with(|| {
            let now = epochs();
            self.with_client(|client| client.send_reset());
            now
        });
        // This takes as long as the helper likes, so no lock is held in here, nor taken again and again,
        // which leaves other threads as little of it.
        // The handle is the client's, which goes with the bridge and not before.
        let process = self.helper_process();
        let mut sleep_ms = 1;
        loop {
            let now = epochs();
            if now.0 != before.0 && now.1 != before.1 {
                break;
            }
            if !wanted() {
                return false;
            }
            if process.is_none_or(|process| over_within(process, sleep_ms)) {
                break;
            }
            sleep_ms = RESET_LOOK_MS.min(2 * sleep_ms);
        }
        let mut tx = self.lock_tx();
        let _rx_guard = self.rx_state.lock().unwrap_or_else(|e| e.into_inner());
        // Another thread that waited for the same one may have been here, and have sent something since.
        if tx.asked_at == Some(before) {
            tx.asked_at = None;
            self.start_over(&mut tx);
        }
        true
    }

    fn lock_tx(&self) -> MutexGuard<'_, TxProducerState> {
        self.tx_state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether no thread has any of the locks now.
    #[cfg(test)]
    pub(in crate::net) fn nothing_is_locked(&self) -> bool {
        self.tx_state.try_lock().is_ok() && self.rx_state.try_lock().is_ok() && self.client.try_lock().is_ok()
    }

    fn with_client<T>(&self, ask: impl FnOnce(&mut NetHelperClient) -> T) -> Option<T> {
        self.client.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(ask)
    }
}
