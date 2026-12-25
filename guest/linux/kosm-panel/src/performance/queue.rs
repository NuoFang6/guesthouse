//! Sequential benchmark run queue with no GPUI or process dependency: tracks one or more APIs
//! to run in order, formats progress lines, records failures and non-standard notices per API,
//! and stops cleanly when asked.

use crate::monitor::model::Api;
use std::time::Duration;

/// Pause between two runs in a queue so the closed GravityMark window is gone before the next opens.
pub const PAUSE_BETWEEN_RUNS: Duration = Duration::from_secs(5);

/// What to do after the current run finishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// Wait `PAUSE_BETWEEN_RUNS` and then start this API.
    WaitThenRun(Api),
    /// All queued APIs have finished, or the queue was stopped.
    Done,
}

/// Plain state machine for a single benchmark run or a "Run all" sequence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunQueue {
    apis: Vec<Api>,
    index: usize,
    done: bool,
    stopped: bool,
    failures: Vec<(Api, String)>,
    notices: Vec<(Api, String)>,
}

impl RunQueue {
    /// Starts a queue over `apis` in order. Returns `None` when `apis` is empty.
    pub fn new(apis: Vec<Api>) -> Option<Self> {
        (!apis.is_empty()).then_some(Self {
            apis,
            index: 0,
            done: false,
            stopped: false,
            failures: Vec::new(),
            notices: Vec::new(),
        })
    }

    /// The API currently running (or waiting to start next), or `None` once done or stopped.
    pub fn current(&self) -> Option<Api> {
        (!self.done && !self.stopped).then(|| self.apis.get(self.index).copied()).flatten()
    }

    /// 1-based position of the current API in the queue.
    pub fn position(&self) -> usize {
        (self.index + 1).min(self.apis.len())
    }

    /// Total number of APIs in the queue.
    pub fn total(&self) -> usize {
        self.apis.len()
    }

    /// Whether this queue was started for more than one API ("Run all").
    pub fn is_multi(&self) -> bool {
        self.apis.len() > 1
    }

    #[cfg(test)]
    pub fn is_done(&self) -> bool {
        self.done
    }

    #[cfg(test)]
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    #[cfg(test)]
    pub fn failures(&self) -> &[(Api, String)] {
        &self.failures
    }

    /// Status line while the current API is running, e.g. `"Running Direct3D 11… (2 of 3)"`.
    pub fn running_text(&self) -> Option<String> {
        let api = self.current()?;
        if self.is_multi() {
            Some(format!("Running {}… ({} of {})", api.label(), self.position(), self.total()))
        } else {
            Some(format!("Running {}…", api.label()))
        }
    }

    /// Status line during the 5-second pause before the next queued API starts.
    pub fn waiting_text(&self) -> Option<String> {
        let api = self.current()?;
        self.is_multi()
            .then(|| format!("Waiting before {}… ({} of {})", api.label(), self.position(), self.total()))
    }

    /// Records a non-standard-preset notice for the current API.
    pub fn note_info(&mut self, notice: String) {
        if let Some(api) = self.current() {
            self.notices.push((api, notice));
        }
    }

    /// Combined non-standard notices recorded so far, one line per API in a multi-API run.
    pub fn info_text(&self) -> Option<String> {
        if self.notices.is_empty() {
            return None;
        }
        if self.is_multi() {
            Some(
                self.notices
                    .iter()
                    .map(|(api, text)| format!("{}: {text}", api.label()))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        } else {
            Some(self.notices[0].1.clone())
        }
    }

    /// Marks the current API finished without error and moves to the next one, if any.
    pub fn finish_ok(&mut self) -> Next {
        if self.done || self.stopped {
            return Next::Done;
        }
        self.advance()
    }

    /// Records a failure or crash for the current API and moves to the next one, if any.
    pub fn finish_err(&mut self, reason: String) -> Next {
        if self.done || self.stopped {
            return Next::Done;
        }
        if let Some(api) = self.current() {
            self.failures.push((api, reason));
        }
        self.advance()
    }

    /// Ends the whole queue immediately without advancing to further APIs.
    pub fn stop(&mut self) {
        self.stopped = true;
        self.done = true;
    }

    /// Combined warning notice for failed APIs: one `"API: reason"` line per failure in a multi-API
    /// run, or the bare reason for a single run.
    pub fn warning_text(&self) -> Option<String> {
        if self.failures.is_empty() {
            return None;
        }
        if self.is_multi() {
            Some(
                self.failures
                    .iter()
                    .map(|(api, why)| format!("{}: {why}", api.label()))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        } else {
            Some(self.failures[0].1.clone())
        }
    }

    fn advance(&mut self) -> Next {
        self.index += 1;
        if let Some(&next) = self.apis.get(self.index) {
            Next::WaitThenRun(next)
        } else {
            self.done = true;
            Next::Done
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_queue_is_refused() {
        assert_eq!(RunQueue::new(Vec::new()), None);
    }

    #[test]
    fn next_steps_through_all_apis_in_order() {
        let mut q = RunQueue::new(vec![Api::Direct3D12, Api::Direct3D11, Api::Vulkan]).unwrap();
        assert!(q.is_multi());
        assert_eq!(q.current(), Some(Api::Direct3D12));
        assert_eq!((q.position(), q.total()), (1, 3));
        assert_eq!(q.running_text().as_deref(), Some("Running Direct3D 12… (1 of 3)"));

        assert_eq!(q.finish_ok(), Next::WaitThenRun(Api::Direct3D11));
        assert_eq!(q.current(), Some(Api::Direct3D11));
        assert_eq!((q.position(), q.total()), (2, 3));
        assert_eq!(q.waiting_text().as_deref(), Some("Waiting before Direct3D 11… (2 of 3)"));
        assert_eq!(q.running_text().as_deref(), Some("Running Direct3D 11… (2 of 3)"));

        assert_eq!(q.finish_ok(), Next::WaitThenRun(Api::Vulkan));
        assert_eq!(q.current(), Some(Api::Vulkan));
        assert_eq!((q.position(), q.total()), (3, 3));
        assert_eq!(q.running_text().as_deref(), Some("Running Vulkan… (3 of 3)"));
        assert!(!q.is_done());
    }

    #[test]
    fn failed_api_is_noted_and_next_starts() {
        let mut q = RunQueue::new(vec![Api::Vulkan, Api::OpenGl, Api::Direct3D12]).unwrap();
        assert_eq!(q.finish_ok(), Next::WaitThenRun(Api::OpenGl));
        assert_eq!(
            q.finish_err("GravityMark crashed with OpenGL (signal 11).".to_owned()),
            Next::WaitThenRun(Api::Direct3D12)
        );
        assert_eq!(q.finish_err("GravityMark did not finish (exit code 1)".to_owned()), Next::Done);
        assert!(q.is_done());
        assert!(!q.is_stopped());
        assert_eq!(q.failures().len(), 2);
        assert_eq!(
            q.warning_text().as_deref(),
            Some(
                "OpenGL: GravityMark crashed with OpenGL (signal 11).\n\
                 Direct3D 12: GravityMark did not finish (exit code 1)"
            )
        );

        // Single-API run uses plain text without `(1 of 1)` or an API prefix in the warning.
        let mut single = RunQueue::new(vec![Api::OpenGl]).unwrap();
        assert!(!single.is_multi());
        assert_eq!(single.running_text().as_deref(), Some("Running OpenGL…"));
        assert_eq!(single.waiting_text(), None);
        assert_eq!(single.finish_err("GravityMark crashed with OpenGL (signal 11).".to_owned()), Next::Done);
        assert_eq!(single.warning_text().as_deref(), Some("GravityMark crashed with OpenGL (signal 11)."));
    }

    #[test]
    fn stopped_ends_the_whole_queue_and_keeps_earlier_failures() {
        let mut q = RunQueue::new(vec![Api::Direct3D12, Api::Direct3D11, Api::Vulkan]).unwrap();
        assert_eq!(
            q.finish_err("GravityMark crashed with Direct3D 12 (0xc0000005).".to_owned()),
            Next::WaitThenRun(Api::Direct3D11)
        );
        q.stop();
        assert!(q.is_stopped());
        assert!(q.is_done());
        assert_eq!(q.current(), None);
        assert_eq!(q.running_text(), None);
        assert_eq!(q.waiting_text(), None);
        // Late outcomes after stop do not advance or add new failures.
        assert_eq!(q.finish_ok(), Next::Done);
        assert_eq!(q.finish_err("late error".to_owned()), Next::Done);
        assert_eq!(q.failures().len(), 1);
        assert_eq!(
            q.warning_text().as_deref(),
            Some("Direct3D 12: GravityMark crashed with Direct3D 12 (0xc0000005).")
        );
    }

    #[test]
    fn last_api_completes_queue_cleanly() {
        let mut q = RunQueue::new(vec![Api::Vulkan, Api::OpenGl]).unwrap();
        assert_eq!(q.finish_ok(), Next::WaitThenRun(Api::OpenGl));
        assert_eq!(q.finish_ok(), Next::Done);
        assert!(q.is_done());
        assert!(!q.is_stopped());
        assert_eq!(q.current(), None);
        assert_eq!(q.warning_text(), None);
        assert_eq!(q.finish_ok(), Next::Done);
    }
}
