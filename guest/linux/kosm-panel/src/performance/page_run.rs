//! Benchmark execution and queue orchestration for `Performance`: refreshes `system::look()` once
//! per queue before starting GravityMark on its own thread, polls the non-blocking `Run` handle,
//! saves finished results (keeping unsaved results in memory for the session), pauses 5 seconds
//! between queued runs, and stops without ever blocking the window's thread.

use super::ActiveRun;
use super::Performance;
use crate::monitor::model::Api;
use crate::performance::format;
use crate::performance::gravitymark::{self, Install, Measured, Run};
use crate::performance::model::{BenchResult, Preset};
use crate::performance::page_state::RunFacts;
use crate::performance::queue::{self, Next, RunQueue};
use crate::performance::results;
use crate::performance::system;
use gpui::Context;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Poll the running benchmark handle twice a second until it finishes or is stopped.
const POLL_RUN_EVERY: Duration = Duration::from_millis(500);

impl Performance {
    pub(super) fn start_run(&mut self, cx: &mut Context<Self>) {
        if self.is_running() || self.forgetting || self.look.is_looking() {
            return;
        }
        let Some(Some(install)) = self.install.clone() else { return };
        let Some(supports) = &self.supports else { return };
        let runnable = format::runnable_apis(gravitymark::apis(), supports);
        if !runnable.contains(&self.chosen_api) {
            return;
        }
        self.start_queue(install, vec![self.chosen_api], cx);
    }

    pub(super) fn start_run_all(&mut self, cx: &mut Context<Self>) {
        if self.is_running() || self.forgetting || self.look.is_looking() {
            return;
        }
        let Some(Some(install)) = self.install.clone() else { return };
        let Some(supports) = &self.supports else { return };
        let runnable = format::runnable_apis(gravitymark::apis(), supports);
        if runnable.len() < 2 {
            return;
        }
        self.start_queue(install, runnable, cx);
    }

    fn start_queue(&mut self, install: Install, apis: Vec<Api>, cx: &mut Context<Self>) {
        let Some(queue) = RunQueue::new(apis) else { return };
        let Some(first) = queue.current() else { return };
        self.queue = Some(queue);
        self.run_facts = None;
        self.chosen_api = first;
        self.starting_run = true;
        self.warning = None;
        self.run_info = None;
        self.confirm_forget = false;
        self.waiting_next = None;
        self.next_run_id += 1;
        self.look.invalidate_all();
        let run_id = self.next_run_id;
        cx.notify();

        // Refresh chip and driver once per queue off the window's thread before GravityMark starts.
        cx.spawn(async move |this, cx| {
            let fresh_sys = cx.background_executor().spawn(async { system::look() }).await;
            let _ = this.update(cx, |perf, cx| {
                if perf.next_run_id != run_id {
                    return;
                }
                let facts = RunFacts::from_system(&fresh_sys);
                perf.system = Some(fresh_sys);
                perf.look.mark_system_present();
                perf.run_facts = Some(facts);
                perf.launch_api(install, first, run_id, cx);
            });
        })
        .detach();
    }

    fn launch_api(&mut self, install: Install, api: Api, run_id: u64, cx: &mut Context<Self>) {
        self.chosen_api = api;
        self.waiting_next = None;
        match Run::start(&install, api, Preset::STANDARD) {
            Ok(run) => {
                self.starting_run = false;
                self.active_run = Some(ActiveRun { id: run_id, api, started: Instant::now(), run });
                cx.notify();
            }
            Err(why) => {
                self.starting_run = false;
                self.advance_queue(install, Err(why), run_id, cx);
                return;
            }
        }

        // Poll twice a second; `Run::poll` never blocks beyond a brief lock.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_RUN_EVERY).await;
                let keep_polling = this.update(cx, |perf, cx| {
                    let Some(active) = perf.active_run.as_mut() else {
                        return false;
                    };
                    if active.id != run_id {
                        return false;
                    }
                    match active.run.poll() {
                        None => {
                            cx.notify();
                            true
                        }
                        Some(outcome) => {
                            perf.active_run = None;
                            perf.finish_run(install.clone(), outcome, run_id, cx);
                            false
                        }
                    }
                });
                if !matches!(keep_polling, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn finish_run(
        &mut self,
        install: Install,
        outcome: Result<Measured, String>,
        run_id: u64,
        cx: &mut Context<Self>,
    ) {
        let measured = match outcome {
            Ok(measured) => measured,
            Err(why) => {
                self.advance_queue(install, Err(why), run_id, cx);
                return;
            }
        };

        if let Some(notice) = format::non_standard_notice(measured.preset)
            && let Some(queue) = self.queue.as_mut()
        {
            queue.note_info(notice);
            self.run_info = queue.info_text();
        }
        let (chip, driver) =
            self.run_facts.as_ref().map_or((None, None), |facts| (facts.chip.clone(), facts.driver.clone()));
        let unix = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let result = measured.into_result(chip, driver, unix);
        self.look.invalidate_results();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async move {
                    let Some(dir) = results::dir() else {
                        return Err((result, "This account has no folder to save results in.".to_owned()));
                    };
                    if let Err(why) = results::add(&dir, &result) {
                        return Err((result, why));
                    }
                    Ok::<Vec<BenchResult>, (BenchResult, String)>(results::load(&dir))
                })
                .await;
            let _ = this.update(cx, |perf, cx| {
                let step = match saved {
                    Ok(loaded) => {
                        perf.results = loaded;
                        Ok(())
                    }
                    Err((unsaved, why)) => {
                        results::append_session(&mut perf.results, unsaved);
                        Err(format!("The result was not saved: {why}"))
                    }
                };
                if perf.next_run_id != run_id {
                    cx.notify();
                    return;
                }
                perf.advance_queue(install, step, run_id, cx);
            });
        })
        .detach();
    }

    fn advance_queue(
        &mut self,
        install: Install,
        step_result: Result<(), String>,
        run_id: u64,
        cx: &mut Context<Self>,
    ) {
        if self.next_run_id != run_id {
            return;
        }
        let Some(queue) = self.queue.as_mut() else {
            cx.notify();
            return;
        };
        let next = match step_result {
            Ok(()) => queue.finish_ok(),
            Err(why) => queue.finish_err(why),
        };
        self.warning = queue.warning_text();
        self.run_info = queue.info_text();
        match next {
            Next::Done => {
                self.queue = None;
                self.waiting_next = None;
                self.run_facts = None;
                cx.notify();
            }
            Next::WaitThenRun(next_api) => {
                self.waiting_next = Some(next_api);
                cx.notify();
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(queue::PAUSE_BETWEEN_RUNS).await;
                    let _ = this.update(cx, |perf, cx| {
                        if perf.next_run_id != run_id {
                            return;
                        }
                        perf.waiting_next = None;
                        perf.launch_api(install, next_api, run_id, cx);
                    });
                })
                .detach();
            }
        }
    }

    /// Signals an active benchmark or queued "Run all" sequence to stop without waiting on the
    /// window's thread.
    pub(super) fn stop_run(&mut self, cx: &mut Context<Self>) {
        self.next_run_id += 1;
        self.starting_run = false;
        self.waiting_next = None;
        self.run_facts = None;
        if let Some(mut queue) = self.queue.take() {
            queue.stop();
            self.warning = queue.warning_text();
            self.run_info = queue.info_text();
        }
        // Dropping `Run` sets its stop flag and wakes its dedicated thread without blocking.
        let _ = self.active_run.take();
        cx.notify();
    }

    /// Signals any active benchmark run or queue to stop without waiting (used when the window is
    /// closing or dropped).
    pub fn stop_run_now(&mut self) {
        self.next_run_id += 1;
        self.starting_run = false;
        self.waiting_next = None;
        self.run_facts = None;
        if let Some(mut queue) = self.queue.take() {
            queue.stop();
        }
        let _ = self.active_run.take();
    }
}
