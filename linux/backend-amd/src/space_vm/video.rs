//! A space's runs on the card's video ring, from the daemon's copies of their commands: see
//! [`crate::video_ib`].

use super::{GuestFence, SpaceVm, next_run, only_copies_for_the_video_ring, step};
use crate::info::HW_IP_VCN_ENC;
use crate::submit::{self, Ib, Syncobj};
use crate::video_ib::{Copied, VideoIb};
use crate::video_runs::Retired;
use std::io;
use std::os::fd::RawFd;
use std::time::Instant;

impl SpaceVm {
    /// Copies a submission's video commands into a free place of the daemon's video buffer here,
    /// made at the first: see [`crate::video_ib`] for why the guest's own buffers are never run on
    /// the video ring. Returns the place, or `None` while every place's run is still on the card.
    /// `alignment` is the card's for a new buffer.
    pub fn place_video(&mut self, alignment: u64, copied: &Copied) -> io::Result<Option<usize>> {
        self.take_back_video(Instant::now());
        if self.video_ib.is_none() {
            let made = VideoIb::make(&self.file, alignment)
                .map_err(|error| step("making the buffer for video commands", error))?;
            self.video_ib = Some(made);
        }
        let Some(slot) = self.video_runs.take_slot() else { return Ok(None) };
        self.video_ib.as_mut().expect("made above").write(slot, copied);
        Ok(Some(slot))
    }

    /// Frees a place in the video buffer whose run won't be sent.
    pub fn drop_video_slot(&mut self, slot: usize) {
        self.video_runs.give_back(slot);
    }

    /// Sends the video commands in `slot` to the card's video ring, laid out as `runs`, and doesn't
    /// wait for them. The run keeps its place until the kernel says it has retired, and the host
    /// then writes `fence`, if there is one: see [`Self::take_retired_video`]. A run that amdgpu
    /// refuses for now (`WouldBlock`) or at all keeps its place too, for the caller to send again
    /// or give back.
    pub fn send_video(
        &mut self,
        slot: usize,
        runs: &[Ib],
        queue: u32,
        fence: Option<GuestFence>,
        wake: Option<RawFd>,
        now: Instant,
    ) -> io::Result<()> {
        only_copies_for_the_video_ring(HW_IP_VCN_ENC, runs)?;
        // As in `run`: nothing more is sent to a space whose work has faulted. amdgpu keeps the
        // space's last fault, so it is an earlier run's, and this run is not sent rather than faulted.
        if let Some(fault) = self.faults.look(&self.file) {
            return Err(io::Error::other(format!(
                "work here reached {:#x} earlier, where nothing is mapped (fault status {:#x}), so nothing \
                 more is sent",
                fault.address, fault.status
            )));
        }
        if self.video_ib.is_none() {
            return Err(io::Error::other("no buffer for video commands was made here"));
        }
        let retired = Syncobj::create(&self.file).map_err(|error| step("making a sync object", error))?;
        let number = next_run();
        // The guest doesn't say which buffers the work uses, so it may use any mapped here.
        let mut buffers = self.books.handles();
        if let Some(ib) = self.video_ib.as_ref() {
            buffers.push(ib.handle());
        }
        let submitted = self.contexts.submit(&self.file, HW_IP_VCN_ENC, Some(queue), |context| {
            submit::submit_all(&self.file, context, HW_IP_VCN_ENC, runs, &buffers, &retired).map(|_| ())
        });
        match submitted {
            Ok(()) => {
                // Without it the run is still seen to retire at the next poll.
                if let Some(wake) = wake
                    && let Err(error) = retired.post_to(&self.file, wake)
                    && !std::mem::replace(&mut self.video_wake_failed, true)
                {
                    log::debug!(
                        "amdgpu won't post a video run's end to an eventfd ({error}), so it is polled"
                    );
                }
                self.video_runs.sent(slot, (number, retired), queue, fence, now);
                Ok(())
            }
            Err(error) => {
                retired.destroy(&self.file);
                Err(error)
            }
        }
    }

    /// The video runs the kernel has retired since this was last asked, with the fence the host is
    /// to write for each. The kernel says a run it reset has retired too.
    pub fn take_retired_video(&mut self, now: Instant) -> Vec<Retired> {
        self.take_back_video(now);
        std::mem::take(&mut self.video_retired)
    }

    /// Whether any video run of this space is on the card.
    #[cfg(test)]
    pub fn video_on_card(&self) -> bool {
        self.video_runs.any_on_card()
    }

    /// Looks at the video runs here: whether any is still on the card after those the kernel has
    /// retired are taken off, and when one was last seen to retire. The fences of those taken off
    /// wait for [`Self::take_retired_video`].
    pub fn video_state(&mut self, now: Instant) -> (bool, Option<Instant>) {
        self.take_back_video(now);
        (self.video_runs.any_on_card(), self.video_last_retired)
    }

    /// Frees the places of the video runs the kernel says have retired, and keeps what to say of
    /// them for [`Self::take_retired_video`].
    fn take_back_video(&mut self, now: Instant) {
        if !self.video_runs.any_on_card() {
            return;
        }
        let file = &self.file;
        // A sync object that can't be asked about is one the kernel has no run for.
        let retired = self.video_runs.retire(|(_, signal)| signal.signalled(file).unwrap_or(true), now);
        if !retired.is_empty() {
            self.video_last_retired = Some(now);
        }
        for ((_, signal), run) in retired {
            signal.destroy(file);
            self.video_retired.push(run);
        }
    }
}
