//! The guest's finished pictures.
//!
//! # What the guest's kernel asks for, in this order
//!
//! 1. An app's present is a token (`PresentToken`), which goes back to the guest once the card is through with
//!    the work before it. Without that DWM never draws. It isn't for here.
//! 2. DWM's own driver describes the screen's surfaces, and the kernel has them made as primaries. The answer
//!    has to have each one's width, height, format and refresh rate, or every flip to it fails.
//! 3. On a display with no card the kernel can't scan a surface out. It has a finished one copied to memory
//!    that it can read. For that it makes a fence, asks how to make the staging surface (`describe`), makes it
//!    in its own pages, and locks it. A shared primary and a shadow surface are asked for the same way.
//! 4. For each flip it asks for a copy from the primary to the staging surface, on a context (`finished`). It
//!    waits for the reply, and takes any failure for a screen that nobody can see.
//! 5. It signals its fence on that context, waits for it, and copies the staging surface to the display's
//!    memory with the processor.
//!
//! # What is done here
//!
//! The copy of step 4 is made as the guest asks for it (`copies.rs`), so that after step 5 the desktop is in the
//! display's memory. A viewer shows it from there. If the copy fails the guest hears so, and never that it's done when
//! it isn't.
//!
//! Two other kinds of picture come by the message of step 4, a window's and the screen's for a program that
//! duplicates it (`copies.rs`).

use std::sync::Arc;

use guesthouse_messages::queue::CopyToStaging;
use guesthouse_messages::standard::StandardSurface;
use guesthouse_messages::{Status, indirect};

use super::copies::{Copies, Work};
use super::describe::{describe, row_length};
use super::direct3d::keeper::Trouble;
use super::log::Log;
use super::request::{self, Request};
use super::{Gpu, Picture, Reply};
use crate::Vendor;

/// The picture's part in a program's process.
pub struct Screen {
    gpu: Arc<dyn Gpu>,
    log: Arc<Log>,
    trouble: Arc<Trouble>,
    /// The screen's copies and all others, each from the first one on. Most programs have none.
    screens: Option<Copies>,
    others: Option<Copies>,
}

impl Screen {
    pub fn new(gpu: Arc<dyn Gpu>) -> Self {
        let log = Arc::new(Log::new(Arc::clone(&gpu)));
        Self { gpu, log, trouble: Arc::default(), screens: None, others: None }
    }

    fn start_copy(&mut self, work: Work, reply: Reply<Status>) -> Result<(), (Status, Reply<Status>)> {
        let copies = match work {
            Work::Screen(_) => &mut self.screens,
            Work::Card(_) => &mut self.others,
        };
        if copies.is_none() {
            match Copies::new(Arc::clone(&self.gpu), Arc::clone(&self.log), Arc::clone(&self.trouble)) {
                Ok(new) => *copies = Some(new),
                Err(e) => {
                    self.log.note(format!("there are no copies: {e}"));
                    return Err((Status::NO_MEMORY, reply));
                }
            }
        }
        copies.as_mut().expect("made above").start(work, reply)
    }
}

/// While work is held back, NVIDIA's driver isn't given a shared primary, the one surface whose data we write in the
/// driver's own form. Nothing is ever drawn on it then.
fn is_kept_back(vendor: Vendor, surface: &StandardSurface, may_work: bool) -> bool {
    vendor == Vendor::Nvidia && surface.is_shared_primary() && !may_work
}

impl Picture for Screen {
    fn describe(&mut self, surface: &StandardSurface) -> Option<Vec<u8>> {
        let vendor = self.gpu.vendor();
        // The first flip comes soon after this, and the process that copies takes its time to start.
        if self.gpu.may_work()
            && let Some(copier) = self.gpu.copier()
        {
            copier.prepare();
        }
        let is_kept_back = is_kept_back(vendor, surface, self.gpu.may_work());
        let data = if is_kept_back { None } else { describe(vendor, surface) };
        let StandardSurface { kind, width, height, format, .. } = surface;
        let answer = data.as_ref().map_or("refused".into(), |data| {
            let rows = row_length(vendor, data).unwrap_or(0);
            format!("{} bytes of data, rows of {rows} bytes", data.len())
        });
        self.log.note(format!(
            "the guest's kernel asks for a surface of kind {kind}, {width}x{height} in format {format}: {answer}{}",
            vendor.caution()
        ));
        data
    }

    fn finished(&mut self, copy: CopyToStaging, reply: Reply<Status>) {
        let begun = match request::read(&*self.gpu, &self.log, &copy) {
            Ok(Request::Screen(desktop)) => self.start_copy(Work::Screen(desktop), reply),
            Ok(Request::Copy(copy)) => self.start_copy(Work::Card(copy), reply),
            Err(status) => Err((status, reply)),
        };
        if let Err((status, reply)) = begun {
            reply.send(status);
        }
    }

    /// Pictures of our own display driver aren't supported. It hears that there is no host, and the guest
    /// stays on its basic display.
    fn driver_says(&mut self, _request: indirect::Request<'_>, _reply: Reply<indirect::Reply>) {
        self.log.note("Guesthouse's display driver in the guest isn't answered yet".into());
    }
}

#[cfg(test)]
mod tests;
