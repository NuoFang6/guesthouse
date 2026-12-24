//! The disk of a machine that starts from some of a host drive's partitions, for Guesthouse's own VMM.
//!
//! The partitions are locked and read and written here, in the service, as for Hyper-V. The VMM gets two pipes to ask
//! for blocks of the disk that is made around them, and no handle or name of a partition or of the drive. What it asks
//! for is held to that disk here (`guesthouse_drive_layout`): the drive's other partitions aren't on it, and all of it
//! but the chosen ones takes no writes.

use crate::events::Sink;
use crate::settings::DriveChoice;
use crate::windows::partition_disk::{self, LockedDisk};
use guesthouse_drive_layout::{DeviceError, Layout, LayoutDevice, PartIo};
use guesthouse_nbd_server::{BlockDevice, BlockError, serve};
use serde_json::json;
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

/// What the guest is told of the disk, the same at each start. NVMe is the one that the installed systems of a PC
/// with such a drive have a driver for from the very start.
const SERIAL: &str = "guesthouse-drive";
const CONTROLLER: &str = "nvme";

/// The locked partitions, or what stands in for them in a test.
struct Parts(Box<dyn PartIo + Send + Sync>);

impl PartIo for Parts {
    fn read(&self, index: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.0.read(index, offset, buffer)
    }

    fn write(&self, index: usize, offset: u64, buffer: &[u8]) -> io::Result<()> {
        self.0.write(index, offset, buffer)
    }

    fn flush(&self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Locked for as long as this is held.
pub(super) struct Partitions(Arc<LayoutDevice<Parts>>);

/// What the VMM inherits, and what its command line says of that.
pub(super) type ForVmm = (Vec<OwnedHandle>, Vec<String>);

impl Partitions {
    /// Those that `choice` tells, if Windows uses none of them.
    pub(super) fn lock(choice: &DriveChoice, sink: &dyn Sink) -> Result<Self, String> {
        let LockedDisk { layout, parts, .. } = partition_disk::lock(choice, &|text| sink.note(text))?;
        Ok(Self::around(layout, parts))
    }

    /// The disk shows them at once, as Windows never has this one and nobody but the guest looks at it.
    pub(super) fn around(layout: Layout, parts: impl PartIo + Send + Sync + 'static) -> Self {
        let device = LayoutDevice::new(layout, Parts(Box::new(parts)));
        device.show();
        Self(Arc::new(device))
    }

    /// Serves the disk to one process of the VMM, until what comes back first is dropped.
    pub(super) fn serve(&self, sink: &Arc<dyn Sink>) -> Result<(Serving, ForVmm), String> {
        let failed = |error: io::Error| format!("The machine's disk wasn't made ready for the VMM: {error}");
        let (answers, write) = io::pipe().map_err(failed)?;
        let (read, requests) = io::pipe().map_err(failed)?;
        let layout = self.0.layout();
        let served = Arc::new(Served {
            block_size: layout.block_size(),
            blocks: layout.blocks(),
            device: Mutex::new(Some(Arc::clone(&self.0))),
            has_failed: AtomicBool::new(false),
            sink: Arc::clone(sink),
        });
        let serving = Serving(Arc::clone(&served));
        let thread = thread::Builder::new().name("partitions".into());
        // It ends when the VMM's ends of the pipes have closed.
        let run = move || {
            if let Err(error) = serve(read, write, served.as_ref()) {
                served.sink.problem(format!("The machine's disk isn't served any more: {error}."));
            }
        };
        thread.spawn(run).map_err(failed)?;
        let handles = vec![OwnedHandle::from(answers), OwnedHandle::from(requests)];
        let [answers, requests] = [&handles[0], &handles[1]].map(|end| end.as_raw_handle() as usize);
        let spec = json!({
            "fd": answers,
            "requests_fd": requests,
            "kind": "nbd",
            "controller": CONTROLLER,
            "serial": SERIAL,
        });
        Ok((serving, (handles, vec!["--disk-spec".into(), spec.to_string()])))
    }
}

/// The disk for one process of the VMM.
struct Served {
    block_size: u32,
    blocks: u64,
    /// Nothing once that process has ended.
    device: Mutex<Option<Arc<LayoutDevice<Parts>>>>,
    /// Whether a failure was told already. A guest can ask again for as long as it likes.
    has_failed: AtomicBool,
    sink: Arc<dyn Sink>,
}

impl Served {
    fn device(&self) -> MutexGuard<'_, Option<Arc<LayoutDevice<Parts>>>> {
        self.device.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Does one thing with the disk. It's held for that long, so nothing goes on when [`Serving`] is gone.
    fn with(
        &self,
        ask: impl FnOnce(&LayoutDevice<Parts>) -> Result<(), DeviceError>,
    ) -> Result<(), BlockError> {
        let done = {
            let device = self.device();
            ask(device.as_ref().ok_or_else(|| BlockError::Failed("the machine has ended".into()))?)
        };
        // The disk is let go of by now, so whoever is told holds up no machine's end.
        done.map_err(|error| match error {
            DeviceError::OutOfRange => BlockError::OutOfRange,
            DeviceError::Refused => BlockError::Refused,
            DeviceError::Io(error) => {
                if !self.has_failed.swap(true, Ordering::Relaxed) {
                    self.sink.problem(format!(
                        "This PC's drive with the machine's partitions failed: {error}. The guest is told so each \
                         time. If the drive was unplugged, the machine finds it again at its next start."
                    ));
                }
                BlockError::Failed(error.to_string())
            }
        })
    }
}

impl BlockDevice for Served {
    fn block_size(&self) -> u32 {
        self.block_size
    }

    fn blocks(&self) -> u64 {
        self.blocks
    }

    fn read(&self, lba: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        self.with(|device| device.read(lba, buffer))
    }

    fn write(&self, lba: u64, buffer: &[u8]) -> Result<(), BlockError> {
        self.with(|device| device.write(lba, buffer))
    }

    fn flush(&self) -> Result<(), BlockError> {
        self.with(LayoutDevice::flush)
    }
}

/// While this is held, the VMM's process gets at the disk. Then it doesn't, whoever still has an end of its pipes, and
/// what it was asked for last is over.
pub(super) struct Serving(Arc<Served>);

impl Drop for Serving {
    fn drop(&mut self) {
        *self.0.device() = None;
    }
}
