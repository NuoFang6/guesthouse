//! The window's Performance page, shared by the Linux and Windows panels: shows the Mac's chip
//! and guest facts, asks each graphics API in a child process, runs an installed copy of
//! GravityMark (one API or all offered APIs in sequence via `page_run.rs`), compares this account's
//! newest result with built-in references and driver history, and copies a plain-text summary.

#[path = "page_run.rs"]
mod run;

use super::cards::{self, GravityMarkActions, GravityMarkView, OnClick, PickApi};
use super::cards_comparison;
use super::chart;
use super::format;
use super::gravitymark::{self, Install, Run};
use super::model::{APIS, ApiSupport, BenchResult, System};
use super::page_state::{LookState, RunFacts};
use super::queue::RunQueue;
use super::reference;
use super::results;
use super::share;
use super::support;
use super::system;
use crate::monitor::model::Api;
use gpui::{AnyElement, ClipboardItem, Context, IntoElement, ParentElement, Render, Styled, Window, div, px};
use guesthouse_ui::BackdropMode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long "Copied." stays in place of "Copy results".
const COPIED_NOTICE_FOR: Duration = Duration::from_secs(2);

/// The Comparison heading above its card and the buttons below it, with the gaps.
const AROUND_COMPARISON: f32 = 72.0;

pub(super) struct ActiveRun {
    pub id: u64,
    pub api: Api,
    pub started: Instant,
    pub run: Run,
}

pub struct Performance {
    backdrop: BackdropMode,
    loaded: bool,
    visible: bool,
    pub(super) look: LookState,
    pub(super) system: Option<System>,
    pub(super) supports: Option<Vec<ApiSupport>>,
    /// Answers received so far during the current look so completed rows appear immediately.
    fresh_supports: Vec<ApiSupport>,
    /// `None` before the first search completes; `Some(None)` when GravityMark is not installed.
    pub(super) install: Option<Option<Install>>,
    pub(super) results: Vec<BenchResult>,
    pub(super) chosen_api: Api,
    pub(super) active_run: Option<ActiveRun>,
    pub(super) queue: Option<RunQueue>,
    pub(super) run_facts: Option<RunFacts>,
    pub(super) starting_run: bool,
    pub(super) waiting_next: Option<Api>,
    pub(super) next_run_id: u64,
    pub(super) run_info: Option<String>,
    pub(super) warning: Option<String>,
    pub(super) confirm_forget: bool,
    pub(super) forgetting: bool,
    copied: bool,
    copy_generation: u64,
}

impl Performance {
    pub fn new(backdrop: BackdropMode, _cx: &mut Context<Self>) -> Self {
        let default_api = gravitymark::apis().first().copied().unwrap_or(Api::Vulkan);
        Self {
            backdrop,
            loaded: false,
            visible: false,
            look: LookState::default(),
            system: None,
            supports: None,
            fresh_supports: Vec::new(),
            install: None,
            results: Vec::new(),
            chosen_api: default_api,
            active_run: None,
            queue: None,
            run_facts: None,
            starting_run: false,
            waiting_next: None,
            next_run_id: 0,
            run_info: None,
            warning: None,
            confirm_forget: false,
            forgetting: false,
            copied: false,
            copy_generation: 0,
        }
    }

    /// Whether a GravityMark run or "Run all" sequence is currently active (including the pause
    /// between two queued runs).
    pub fn is_running(&self) -> bool {
        self.active_run.is_some() || self.starting_run || self.waiting_next.is_some() || self.queue.is_some()
    }

    /// Whether "Look again" is enabled right now (neither a benchmark nor a look is running).
    pub fn can_refresh(&self) -> bool {
        !self.forgetting && self.look.can_refresh(self.is_running())
    }

    /// Loads once when the page is first shown; leaving the page leaves any active run going.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if !visible {
            self.confirm_forget = false;
            return;
        }
        if !self.loaded {
            self.loaded = true;
            self.refresh(cx);
        }
    }

    /// Re-reads system facts, graphics API support, GravityMark installation and saved results
    /// off the window's thread. Does nothing while a look or benchmark is already running.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.forgetting {
            return;
        }
        let Some(tokens) = self.look.begin(self.is_running()) else {
            return;
        };
        self.confirm_forget = false;
        self.copied = false;
        self.copy_generation += 1;
        self.fresh_supports.clear();
        cx.notify();

        // Fast local lookups (GravityMark install and saved results) appear first.
        cx.spawn(async move |this, cx| {
            let (found, saved) = cx
                .background_executor()
                .spawn(async {
                    let found = gravitymark::find();
                    let saved = results::dir().map(|dir| results::load(&dir)).unwrap_or_default();
                    (found, saved)
                })
                .await;
            let _ = this.update(cx, |perf, cx| {
                let accept = perf.look.finish_local(tokens);
                if accept.apply_install {
                    perf.install = Some(found);
                }
                if accept.apply_results {
                    perf.results = saved;
                }
                if accept.apply_install || accept.apply_results {
                    perf.align_chosen_api();
                    cx.notify();
                }
            });
        })
        .detach();

        // System facts (device page chip name, OS, CPU/RAM, active driver version).
        let look_gen = tokens.look;
        cx.spawn(async move |this, cx| {
            let sys = cx.background_executor().spawn(async { system::look() }).await;
            let _ = this.update(cx, |perf, cx| {
                if perf.look.finish_system(look_gen) {
                    perf.system = Some(sys);
                    cx.notify();
                }
            });
        })
        .detach();

        // Graphics API child probes run in parallel on dedicated threads and stream each row as it finishes.
        let rx = Arc::new(Mutex::new(support::start_look()));
        cx.spawn(async move |this, cx| {
            loop {
                let next_rx = rx.clone();
                let item = cx
                    .background_executor()
                    .spawn(async move { next_rx.lock().unwrap_or_else(|e| e.into_inner()).recv().ok() })
                    .await;
                let Some(entry) = item else { break };
                let keep_going = this.update(cx, |perf, cx| {
                    if !perf.look.is_current(look_gen) {
                        return false;
                    }
                    perf.fresh_supports.push(entry);
                    cx.notify();
                    true
                });
                if !matches!(keep_going, Ok(true)) {
                    break;
                }
            }
            let _ = this.update(cx, |perf, cx| {
                if perf.look.finish_supports(look_gen) {
                    let mut ordered = std::mem::take(&mut perf.fresh_supports);
                    ordered
                        .sort_by_key(|entry| APIS.iter().position(|&a| a == entry.api).unwrap_or(APIS.len()));
                    perf.supports = Some(ordered);
                    perf.align_chosen_api();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Keeps `chosen_api` valid among runnable APIs whenever GravityMark is installed.
    fn align_chosen_api(&mut self) {
        let Some(Some(_)) = &self.install else { return };
        let Some(supports) = &self.supports else { return };
        let runnable = format::runnable_apis(gravitymark::apis(), supports);
        if !runnable.is_empty() && !runnable.contains(&self.chosen_api) {
            self.chosen_api = runnable[0];
        }
    }

    fn choose_api(&mut self, api: Api, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        self.chosen_api = api;
        self.confirm_forget = false;
        self.run_info = None;
        cx.notify();
    }

    fn open_website(&mut self, cx: &mut Context<Self>) {
        cx.open_url(format::GRAVITYMARK_URL);
    }

    fn copy_results(&mut self, cx: &mut Context<Self>) {
        if !self.look.can_copy() {
            return;
        }
        let text = share::results_text(self.system.as_ref(), self.supports.as_deref(), &self.results);
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.confirm_forget = false;
        self.copy_generation += 1;
        let generation = self.copy_generation;
        self.copied = true;
        cx.notify();

        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_NOTICE_FOR).await;
            let _ = this.update(cx, |perf, cx| {
                if perf.copy_generation == generation {
                    perf.copied = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn forget_click(&mut self, cx: &mut Context<Self>) {
        if self.is_running() || self.forgetting {
            return;
        }
        if !self.confirm_forget {
            self.confirm_forget = true;
            cx.notify();
            return;
        }
        self.confirm_forget = false;
        self.forgetting = true;
        self.warning = None;
        // Any in-flight look's saved results are now stale and must not overwrite the forget.
        self.look.invalidate_results();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let gone = cx
                .background_executor()
                .spawn(async move {
                    let dir = results::dir()
                        .ok_or_else(|| "This account has no folder for saved results.".to_owned())?;
                    results::forget(&dir)
                })
                .await;
            let _ = this.update(cx, |perf, cx| {
                perf.forgetting = false;
                match gone {
                    Ok(()) => {
                        perf.results.clear();
                        perf.run_info = None;
                        perf.warning = None;
                    }
                    Err(why) => {
                        perf.warning = Some(format!("Saved results could not be removed: {why}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Drop for Performance {
    fn drop(&mut self) {
        self.stop_run_now();
    }
}

impl Render for Performance {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::window::palette(self.backdrop, window);
        let probing = self.look.probing();
        let mut parts: Vec<AnyElement> = Vec::new();

        let heading = format::heading(self.system.as_ref());
        parts.push(cards::heading(&heading, &p));

        let current_chip = self.system.as_ref().and_then(|s| s.chip.as_deref());
        let shown_supports = if self.look.supports_looking() {
            Some(self.fresh_supports.as_slice())
        } else {
            self.supports.as_deref()
        };
        let rows = format::api_rows(false, shown_supports, &self.results, current_chip);
        parts.push(cards::apis_section(&rows, &p));

        let candidates = gravitymark::apis();
        let runnable =
            self.supports.as_deref().map(|list| format::runnable_apis(candidates, list)).unwrap_or_default();
        let gm_offers_picker =
            matches!(self.install, Some(Some(_))) && (!runnable.is_empty() || self.is_running());

        let gm_view = match &self.install {
            None => GravityMarkView::Searching,
            Some(None) => GravityMarkView::NotInstalled,
            Some(Some(_)) => {
                let apis = if runnable.is_empty() { candidates } else { runnable.as_slice() };
                if let Some(active) = &self.active_run {
                    let status = self
                        .queue
                        .as_ref()
                        .and_then(RunQueue::running_text)
                        .unwrap_or_else(|| format!("Running {}…", active.api.label()));
                    GravityMarkView::Running {
                        apis,
                        api: active.api,
                        status,
                        elapsed_secs: active.started.elapsed().as_secs_f32(),
                    }
                } else if let Some(next_api) = self.waiting_next {
                    let status = self
                        .queue
                        .as_ref()
                        .and_then(RunQueue::waiting_text)
                        .unwrap_or_else(|| format!("Waiting before {}…", next_api.label()));
                    GravityMarkView::Waiting { apis, chosen: self.chosen_api, status }
                } else if self.starting_run || self.queue.is_some() {
                    GravityMarkView::Starting { apis, chosen: self.chosen_api }
                } else if probing && self.supports.is_none() {
                    GravityMarkView::Probing
                } else if let Some(supports) = self.supports.as_deref() {
                    if runnable.is_empty() {
                        GravityMarkView::NoRunnableApi {
                            reason: format::no_runnable_api_reason(candidates, supports),
                        }
                    } else {
                        GravityMarkView::Ready { apis: &runnable, chosen: self.chosen_api, probing }
                    }
                } else {
                    GravityMarkView::Probing
                }
            }
        };

        let on_open_site: OnClick = Box::new(cx.listener(|perf, _, _, cx| perf.open_website(cx)));
        let on_run: OnClick = Box::new(cx.listener(|perf, _, _, cx| perf.start_run(cx)));
        let on_run_all: OnClick = Box::new(cx.listener(|perf, _, _, cx| perf.start_run_all(cx)));
        let on_stop: OnClick = Box::new(cx.listener(|perf, _, _, cx| perf.stop_run(cx)));
        let entity = cx.entity().downgrade();
        let make_pick = move |api: Api| -> OnClick {
            let entity = entity.clone();
            Box::new(move |_, _, cx| {
                let _ = entity.update(cx, |perf, cx| perf.choose_api(api, cx));
            })
        };
        parts.push(cards::gravitymark_section(
            gm_view,
            self.run_info.as_deref(),
            self.warning.as_deref(),
            &p,
            GravityMarkActions {
                open_site: on_open_site,
                pick_api: Box::new(make_pick.clone()),
                run: on_run,
                run_all: on_run_all,
                stop: on_stop,
            },
        ));

        let offered_apis =
            if gm_offers_picker && !runnable.is_empty() { runnable.as_slice() } else { candidates };
        let refs = reference::all();
        let cmp = chart::comparison(self.chosen_api, current_chip, &self.results, refs);
        let min_height = chart::comparison_min_height(offered_apis, current_chip, &self.results, refs);
        let cmp_selector = (!gm_offers_picker).then(|| (candidates, Box::new(make_pick) as PickApi));
        parts.push(cards_comparison::comparison_section(self.chosen_api, &cmp, cmp_selector, &p));
        let comparison = parts.len() - 1;

        let show_actions = !self.results.is_empty() || self.system.is_some() || self.supports.is_some();
        if show_actions {
            let can_copy = self.look.can_copy();
            let on_copy: OnClick = Box::new(cx.listener(|perf, _, _, cx| perf.copy_results(cx)));
            let forget = (!self.results.is_empty()).then(|| {
                let on_forget: OnClick = Box::new(cx.listener(|perf, _, _, cx| perf.forget_click(cx)));
                (self.confirm_forget, !self.is_running() && !self.forgetting, on_forget)
            });
            parts.push(cards::bottom_actions(forget, can_copy, self.copied, on_copy, &p));
        }
        // Choosing another API moves nothing above the comparison: the page keeps the height of the
        // tallest one, with the spare room below the buttons.
        let end = parts.split_off(comparison);
        let mut end = div().w_full().min_w_0().flex().flex_col().gap(px(14.0)).children(end);
        if let Some(height) = min_height {
            end = end.min_h(px(height + AROUND_COMPARISON));
        }
        parts.push(end.into_any_element());

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .children(parts.into_iter().map(|part| div().w_full().min_w_0().flex_shrink_0().child(part)))
    }
}
