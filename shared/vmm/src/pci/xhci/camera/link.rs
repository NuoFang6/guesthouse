// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Where the camera's pictures come from on Windows: `guesthouse-camera-helper`, on a pipe that the VMM opens
//! before its jail. It's asked for pictures only while the guest waits for one, and it has the PC's camera only
//! while it's asked.

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use kosm_bus_host::camera::{ASK_EVERY, HELLO, LONGEST_PACKET, Picture, ask};
use kosm_bus_host::packet_pipe::PacketPipe;

use crate::pci::xhci::XhciPci;
use crate::pci::xhci::regs::{PORT_CAMERA, SPEED_HIGH};

/// A guest that takes one picture after the other does nothing in between for less than this. Added to it is how long
/// the helper keeps the camera.
const BETWEEN_PICTURES: Duration = Duration::from_millis(300);

#[derive(Default)]
struct Told {
    is_over: AtomicBool,
    is_paused: AtomicBool,
}

/// The guest's camera, which is plugged in for as long as this and the helper are there.
pub struct CameraLink {
    told: Arc<Told>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl CameraLink {
    /// `path` is the pipe's full name, `\\.\pipe\...`. The helper has made it before this.
    pub fn connect(path: &Path, xhci: Arc<XhciPci>) -> io::Result<Self> {
        let pipe = PacketPipe::connect(path)?;
        pipe.send(&HELLO)?;
        let told = Arc::<Told>::default();
        let link = Link { pipe, xhci: Arc::clone(&xhci), told: Arc::clone(&told) };
        let thread = thread::Builder::new().name("xhci-camera".into()).spawn(move || link.run())?;
        // Before there is a camera that the guest could wait at.
        xhci.wakes_for_camera(Some(thread.thread().clone()));
        xhci.set_port_connected(PORT_CAMERA as u8, Some(SPEED_HIGH));
        Ok(Self { told, thread: Mutex::new(Some(thread)) })
    }

    /// The camera isn't used while the machine is paused, though its guest still waits for a picture.
    pub fn set_paused(&self, paused: bool) {
        self.told.is_paused.store(paused, Ordering::Release);
        self.wake();
    }

    fn wake(&self) {
        if let Some(thread) = &*self.thread.lock().unwrap_or_else(PoisonError::into_inner) {
            thread.thread().unpark();
        }
    }

    /// Lets go of the helper, which ends then.
    pub fn shutdown(&self) {
        self.told.is_over.store(true, Ordering::Release);
        self.wake();
        let thread = self.thread.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }
}

impl Drop for CameraLink {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct Link {
    pipe: PacketPipe,
    xhci: Arc<XhciPci>,
    told: Arc<Told>,
}

impl Link {
    fn is_over(&self) -> bool {
        self.told.is_over.load(Ordering::Acquire)
    }

    fn is_used(&self) -> bool {
        !self.told.is_paused.load(Ordering::Acquire) && self.xhci.camera_is_waited_for()
    }

    fn run(self) {
        let mut of_use = 0_u32;
        while !self.is_over() {
            if !self.is_used() {
                // The guest's next wait wakes it, also one from just now.
                thread::park();
                continue;
            }
            of_use = of_use.wrapping_add(1);
            let goes_on = self.film(of_use);
            // The next use doesn't begin with a picture of this one.
            self.xhci.clear_camera_stream();
            if !goes_on {
                eprintln!(
                    "guesthouse-vmm: the camera's helper has ended, so the guest has no camera any more"
                );
                break;
            }
        }
        self.xhci.wakes_for_camera(None);
        self.xhci.set_port_connected(PORT_CAMERA as u8, None);
    }

    /// Passes pictures on until the guest wants no more. False if the helper has gone.
    fn film(&self, of_use: u32) -> bool {
        let (mut picture, mut packet) = (Picture::new(of_use), [0; LONGEST_PACKET]);
        let (mut asked, mut used) = (None::<Instant>, Instant::now());
        while !self.is_over() {
            let now = Instant::now();
            if asked.is_none_or(|asked| now.saturating_duration_since(asked) >= ASK_EVERY) {
                if self.told.is_paused.load(Ordering::Acquire) {
                    return true;
                }
                // A slow guest takes a while for one picture, and waits for nothing meanwhile.
                if self.xhci.camera_gave_some() || self.is_used() {
                    used = now;
                } else if now.saturating_duration_since(used) >= BETWEEN_PICTURES {
                    return true;
                }
                // One that there is no room for is asked again soon.
                if self.pipe.send(&ask(of_use)).is_err() {
                    return false;
                }
                asked = Some(now);
            }
            match self.pipe.receive(&mut packet, Some(ASK_EVERY)) {
                Ok(None) => {}
                Ok(Some(size @ 1..)) => {
                    if let Some(whole) = picture.take(&packet[..size]) {
                        self.xhci.push_camera_frame(whole);
                    }
                }
                Ok(Some(0)) | Err(_) => return false,
            }
        }
        true
    }
}
