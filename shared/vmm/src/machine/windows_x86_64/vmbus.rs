// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The VMBus of a machine with `--hyperv`, and what is always on it: the time sync and the shutdown service.

use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use guesthouse_folders::windows::Ends;

use crate::arch::x86_64::X86AcpiConfig;
use crate::arch::x86_64::layout::{X86_VMBUS_MMIO32_BASE, X86_VMBUS_MMIO32_SIZE};
use crate::devices::vmbus::hvsock::{HvSocket, service_of};
use crate::devices::vmbus::{HvShutdown, HvTimeSync, VmbusBridge, VmbusDevice, VmbusExitHandler};
use crate::error::VmmError;
use crate::hypervisor::whp::{WhpClock, WhpPartition, WhpSynic, WhpVcpuManager, WhpVcpuRemote};
use crate::mem::GuestMemory;

/// Dropping it closes every channel and ends the threads. No processor may run any more then.
pub(super) struct Vmbus {
    bridge: Arc<VmbusBridge>,
    timesync: Arc<HvTimeSync>,
    has_mmio32: bool,
    shutdown: Arc<HvShutdown>,
    /// Where the guest finds the folders that are shared with it, and where it's called.
    sockets: Mutex<Vec<Arc<HvSocket>>>,
}

impl Vmbus {
    /// The bus that the guest reads of in `acpi`, or none if it doesn't.
    pub(super) fn new(
        acpi: &X86AcpiConfig,
        partition: &Arc<WhpPartition>,
        mem: &Arc<GuestMemory>,
        vcpus: &Arc<OnceLock<WhpVcpuRemote>>,
    ) -> Result<Option<Self>, String> {
        let Some(bus) = &acpi.vmbus else { return Ok(None) };
        partition.can_have_vmbus().map_err(|e| format!("--hyperv on: {e}"))?;
        let synic = Arc::new(WhpSynic::new(Arc::clone(partition)));
        let bridge = VmbusBridge::new(Arc::clone(mem), synic, bus.irq, bus.mmio_base, bus.mmio_size)
            .map_err(|e| format!("make the VMBus: {e}"))?;
        let vcpus = Arc::clone(vcpus);
        let is_paused = move || vcpus.get().is_some_and(WhpVcpuRemote::is_paused);
        let timesync = HvTimeSync::new(Arc::new(WhpClock::new(Arc::clone(partition))), Arc::new(is_paused));
        bridge
            .register_device(Arc::clone(&timesync) as Arc<dyn VmbusDevice>)
            .map_err(|e| format!("put the time sync on the VMBus: {e}"))?;
        let shutdown = HvShutdown::new();
        bridge
            .register_device(Arc::clone(&shutdown) as Arc<dyn VmbusDevice>)
            .map_err(|e| format!("put the shutdown service on the VMBus: {e}"))?;
        Ok(Some(Self { bridge, timesync, shutdown, sockets: Mutex::default(), has_mmio32: bus.mmio32 }))
    }

    /// By which the guest is asked to shut down.
    pub(super) fn shutdown_service(&self) -> Arc<HvShutdown> {
        Arc::clone(&self.shutdown)
    }

    /// Another device, before the guest starts.
    pub(super) fn add(&self, device: Arc<dyn VmbusDevice>) -> Result<(), VmmError> {
        self.bridge.register_device(device).map(drop)
    }

    /// Where among the guest's addresses its devices' memory can be.
    pub(super) fn windows(&self) -> Vec<Range<u64>> {
        let low = (X86_VMBUS_MMIO32_BASE, X86_VMBUS_MMIO32_SIZE);
        [self.has_mmio32.then_some(low), Some(self.bridge.mmio_window())]
            .into_iter()
            .flatten()
            .map(|(start, size)| start..start.saturating_add(size))
            .collect()
    }

    /// Lets the guest connect to `port`, as often at a time as there are `ends`, before it starts.
    pub(super) fn add_sockets(&self, port: u32, ends: Vec<Ends>) -> Result<(), VmmError> {
        let mut sockets = self.sockets.lock().unwrap_or_else(PoisonError::into_inner);
        for ends in ends {
            let socket = HvSocket::new(service_of(port), ends);
            self.add(Arc::clone(&socket) as Arc<dyn VmbusDevice>)?;
            sockets.push(socket);
        }
        Ok(())
    }

    /// Lets a program call the guest at `port`, as often at a time as there are `ends`. Before the guest starts.
    pub(super) fn add_calls(&self, port: u32, ends: Vec<Ends>) -> Result<(), VmmError> {
        let mut sockets = self.sockets.lock().unwrap_or_else(PoisonError::into_inner);
        for ends in ends {
            let socket = HvSocket::calling(service_of(port), ends);
            socket.is_on(self.bridge.register_device(Arc::clone(&socket) as Arc<dyn VmbusDevice>)?);
            sockets.push(socket);
        }
        Ok(())
    }

    /// What the processors hand the guest's messages to.
    pub(super) fn handler(&self) -> Arc<dyn VmbusExitHandler> {
        Arc::clone(&self.bridge) as Arc<dyn VmbusExitHandler>
    }

    /// Start its threads, before the guest is.
    pub(super) fn start(&self, vcpus: &WhpVcpuManager) -> Result<(), String> {
        self.bridge.start_workers().map_err(|e| format!("start the VMBus: {e}"))?;
        self.timesync.start_worker().map_err(|e| format!("start the time sync: {e}"))?;
        self.shutdown.start_worker().map_err(|e| format!("start the shutdown service: {e}"))?;
        for socket in &*self.sockets.lock().unwrap_or_else(PoisonError::into_inner) {
            socket.start(&self.bridge).map_err(|e| format!("start the guest's sockets: {e}"))?;
        }
        // The guest's wall clock stood still with the rest of it.
        let timesync = Arc::clone(&self.timesync);
        vcpus.when_resumed(Box::new(move || timesync.resumed()));
        Ok(())
    }

    /// Close every channel, while no processor runs. The next guest finds the bus as the first one did.
    pub(super) fn reset(&self) {
        self.bridge.reset();
    }
}

impl Drop for Vmbus {
    fn drop(&mut self) {
        self.bridge.shutdown();
        self.timesync.shutdown();
        self.shutdown.shutdown();
    }
}
