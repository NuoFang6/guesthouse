//! The window's Monitor page, the same in a Linux and a Windows guest: the program that draws, its
//! pictures a second with the graph of their times, what it takes of the processors and the memory,
//! the driver, the other drawing programs, and the diagnostics package. It is a view of its own that
//! either window puts into its page; it looks at the guest only while it is shown, four times a
//! second, off the window's thread.

use super::bundle::{self, Input, Package};
use super::collect::{ALIVE_S, Collector};
use super::hud::{self, Corner};
use super::model::{Driver, FrameStats, Gpu, Program, Renderer, Snapshot, bytes_text};
use super::report::{self, Level};
use gpui::{
    AnyElement, Bounds, Canvas, Context, Div, FontWeight, InteractiveElement, IntoElement, ParentElement,
    PathBuilder, Pixels, Render, Rgba, StatefulInteractiveElement, Styled, Window, canvas, div, fill, point,
    px,
};
use guesthouse_ui::components::{BtnKind, clickable_btn, pill_badge};
use guesthouse_ui::setup::{NoticeKind, caption, card, notice_banner, plain_row};
use guesthouse_ui::{BackdropMode, Palette};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const LOOK_EVERY: Duration = Duration::from_millis(250);
/// Frame times in the graph: the newest.
const GRAPH_FRAMES: usize = 240;
const GRAPH_HEIGHT: f32 = 132.0;
/// The graph's scales in milliseconds: the smallest that holds nearly all of the times shown.
const SCALES_MS: [f32; 8] = [8.4, 16.7, 33.3, 50.0, 100.0, 200.0, 500.0, 1000.0];

pub struct Monitor {
    backdrop: BackdropMode,
    collector: Arc<Mutex<Collector>>,
    snapshot: Snapshot,
    /// The program the page is about, by its process number.
    current: Option<u32>,
    pinned: bool,
    driver: Option<Driver>,
    visible: bool,
    /// Grows whenever the page is shown or hidden: a loop of an earlier showing ends by it.
    showing: u64,
    /// The package as it would be written, while its contents are shown.
    preview: Option<Package>,
    /// How the last package went.
    message: Option<Result<PathBuf, String>>,
    /// The overlay: the corner it is started in, whether one runs, and why the last start failed.
    corner: Corner,
    overlay_runs: bool,
    overlay_error: Option<String>,
}

impl Monitor {
    pub fn new(backdrop: BackdropMode, _cx: &mut Context<Self>) -> Self {
        Self {
            backdrop,
            collector: Arc::new(Mutex::new(Collector::new(super::backend()))),
            snapshot: Snapshot::default(),
            current: None,
            pinned: false,
            driver: None,
            visible: false,
            showing: 0,
            preview: None,
            message: None,
            corner: Corner::default(),
            overlay_runs: hud::dir().is_some_and(|dir| hud::runs(&dir)),
            overlay_error: None,
        }
    }

    /// Starts the overlay as a process of its own, or asks the running one to go.
    fn toggle_overlay(&mut self, cx: &mut Context<Self>) {
        self.overlay_error = None;
        let Some(dir) = hud::dir() else {
            self.overlay_error = Some("This account has no folder for the overlay's lock.".to_owned());
            cx.notify();
            return;
        };
        if hud::runs(&dir) {
            if let Err(why) = hud::ask_to_go(&dir) {
                self.overlay_error = Some(format!("The overlay could not be asked to go: {why}"));
            }
        } else {
            let started = std::env::current_exe().and_then(|program| {
                std::process::Command::new(program).args(["--in-game", self.corner.word()]).spawn()
            });
            match started {
                // The overlay outlives this window; waiting for it only clears it away when it ends.
                Ok(mut overlay) => drop(std::thread::spawn(move || overlay.wait())),
                Err(why) => self.overlay_error = Some(format!("The overlay could not be started: {why}")),
            }
        }
        cx.notify();
    }

    fn set_corner(&mut self, corner: Corner, cx: &mut Context<Self>) {
        self.corner = corner;
        cx.notify();
    }

    /// The page came up or went away: it looks at the guest only while it is there.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        self.showing += 1;
        if !visible {
            return;
        }
        self.look_at_driver(cx);
        let showing = self.showing;
        let collector = self.collector.clone();
        cx.spawn(async move |this, cx| {
            loop {
                let collector = collector.clone();
                let looked = cx
                    .background_executor()
                    .spawn(async move {
                        let mut collector = collector.lock().unwrap_or_else(|e| e.into_inner());
                        let snapshot = collector.look();
                        let current = collector.current(&snapshot).map(|program| program.pid);
                        (snapshot, current)
                    })
                    .await;
                let on = this.update(cx, |monitor, cx| {
                    if monitor.showing != showing {
                        return false;
                    }
                    (monitor.snapshot, monitor.current) = looked;
                    monitor.overlay_runs = hud::dir().is_some_and(|dir| hud::runs(&dir));
                    cx.notify();
                    true
                });
                if !matches!(on, Ok(true)) {
                    break;
                }
                cx.background_executor().timer(LOOK_EVERY).await;
            }
        })
        .detach();
    }

    /// Asks for the installed driver again: after an update, say.
    pub fn look_at_driver(&mut self, cx: &mut Context<Self>) {
        let collector = self.collector.clone();
        cx.spawn(async move |this, cx| {
            let driver = cx
                .background_executor()
                .spawn(async move { collector.lock().unwrap_or_else(|e| e.into_inner()).driver() })
                .await;
            let _ = this.update(cx, |monitor, cx| {
                monitor.driver = Some(driver);
                cx.notify();
            });
        })
        .detach();
    }

    /// The page is about this program until another is chosen; `None` lets it choose by itself.
    fn pin(&mut self, pid: Option<u32>, cx: &mut Context<Self>) {
        self.pinned = pid.is_some();
        self.collector.lock().unwrap_or_else(|e| e.into_inner()).pinned = pid;
        if pid.is_some() {
            self.current = pid;
        }
        cx.notify();
    }

    fn program(&self) -> Option<&Program> {
        let pid = self.current?;
        self.snapshot.programs.iter().find(|program| program.pid == pid)
    }

    /// Makes the package of what is measured now, and shows what is in it. Nothing is written.
    fn preview(&mut self, cx: &mut Context<Self>) {
        let collector = self.collector.clone();
        let snapshot = self.snapshot.clone();
        let program = self.program().cloned();
        let driver = self.driver.clone().unwrap_or_default();
        cx.spawn(async move |this, cx| {
            let package = cx
                .background_executor()
                .spawn(async move {
                    let mut collector = collector.lock().unwrap_or_else(|e| e.into_inner());
                    let guest = collector.guest_facts();
                    Package::build(&Input {
                        now_unix: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
                        panel_version: env!("CARGO_PKG_VERSION"),
                        guest: &guest,
                        driver: &driver,
                        snapshot: &snapshot,
                        program: program.as_ref(),
                        history: &collector.history,
                    })
                })
                .await;
            let _ = this.update(cx, |monitor, cx| {
                monitor.preview = Some(package);
                monitor.message = None;
                cx.notify();
            });
        })
        .detach();
    }

    /// Writes the package that is shown, as it is shown.
    fn write(&mut self, cx: &mut Context<Self>) {
        let Some(package) = self.preview.take() else { return };
        self.message = Some(match bundle::folder() {
            Some(folder) => package.write(&folder),
            None => Err("This account has no home folder to write to.".to_owned()),
        });
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.preview = None;
        cx.notify();
    }

    /// Opens the folder of the last package in the desktop's file manager.
    fn open_folder(&mut self, cx: &mut Context<Self>) {
        let Some(Ok(path)) = &self.message else { return };
        let Some(folder) = path.parent() else { return };
        let opener = if cfg!(windows) { "explorer.exe" } else { "xdg-open" };
        if let Err(why) = std::process::Command::new(opener).arg(folder).spawn() {
            self.message = Some(Err(format!("The folder {} could not be opened: {why}", folder.display())));
        }
        cx.notify();
    }
}

fn small(text: impl Into<String>, color: Rgba) -> Div {
    div().text_size(px(12.0)).text_color(color).child(text.into())
}

/// A headline number with its name over it and a line under it.
fn tile(name: &str, value: String, under: String, p: &Palette) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .px(px(14.0))
        .py(px(11.0))
        .rounded(px(10.0))
        .bg(p.card_bg)
        .border_1()
        .border_color(p.border)
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(small(name, p.subtext))
        .child(
            div()
                .text_size(px(24.0))
                .line_height(px(30.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(value),
        )
        .child(div().text_size(px(11.5)).text_color(p.muted).child(under))
}

const NO_NUMBER: &str = "–";

fn percent(value: Option<f32>) -> String {
    value.map_or(NO_NUMBER.to_owned(), |v| format!("{v:.0} %"))
}

/// The scale for these frame times: the smallest that holds 99 of 100 of them.
pub(super) fn scale_ms(times: &[f32]) -> f32 {
    let p99 = FrameStats::of(times).map_or(0.0, |stats| stats.p99_ms);
    SCALES_MS.into_iter().find(|scale| *scale >= p99).unwrap_or(SCALES_MS[SCALES_MS.len() - 1])
}

/// The frame times as a line, the newest on the right, `frames` of them across the width, with a
/// line across at the scale and at its half. A time over the scale touches the top.
pub(super) fn frame_line(times: Vec<f32>, scale: f32, frames: usize, line: Rgba, grid: Rgba) -> Canvas<()> {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window, _| {
            let (left, top) = (bounds.origin.x, bounds.origin.y);
            let (width, height) = (bounds.size.width, bounds.size.height);
            // The top line is the scale, the middle one its half; the bottom is 0.
            for share in [0.0, 0.5] {
                let y = top + height * share + px(1.0);
                window.paint_quad(fill(
                    Bounds::from_corners(point(left, y), point(left + width, y + px(1.0))),
                    grid,
                ));
            }
            if times.len() < 2 {
                return;
            }
            let step = width / (frames.max(2) - 1) as f32;
            let first = left + width - step * (times.len() - 1) as f32;
            let mut path = PathBuilder::stroke(px(2.0));
            for (i, time) in times.iter().enumerate() {
                let share = 1.0 - (time / scale).clamp(0.0, 1.0);
                let at = point(first + step * i as f32, top + px(2.0) + (height - px(4.0)) * share);
                if i == 0 {
                    path.move_to(at);
                } else {
                    path.line_to(at);
                }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, line);
            }
        },
    )
}

/// The page's graph: the line with its two scale labels.
fn graph(times: Vec<f32>, scale: f32, p: &Palette) -> AnyElement {
    let subtext = p.muted;
    // Each label sits on a patch of the card's colour, so the line behind it does not cross its text.
    let patch = p.card_bg;
    let label = |text: String, top: f32| {
        div()
            .absolute()
            .left(px(6.0))
            .top(px(top))
            .px(px(4.0))
            .rounded(px(3.0))
            .bg(patch)
            .text_size(px(10.5))
            .text_color(subtext)
            .child(text)
    };
    div()
        .relative()
        .w_full()
        .h(px(GRAPH_HEIGHT))
        .child(frame_line(times, scale, GRAPH_FRAMES, p.accent, p.border).size_full())
        .child(label(format!("{scale:.1} ms"), 4.0))
        .child(label(format!("{:.1} ms", scale / 2.0), GRAPH_HEIGHT / 2.0 + 4.0))
        .into_any_element()
}

impl Monitor {
    fn program_parts(&self, program: &Program, p: &Palette, parts: &mut Vec<AnyElement>) {
        let (fg, bg) = match program.renderer {
            Renderer::Kosmodrom => (p.green, p.green_bg),
            Renderer::Software => (p.amber, p.amber_bg),
            Renderer::Unknown => (p.subtext, p.surface1),
        };
        let mut about = vec![program.api_line()];
        match (program.machine.label(), program.runs_under) {
            (Some(machine), Some(under)) => about.push(format!("{machine} under {under}")),
            (Some(machine), None) => about.push(machine.to_owned()),
            (None, Some(under)) => about.push(format!("under {under}")),
            (None, None) => {}
        }
        about.push(format!("process {}", program.pid));
        parts.push(card(
            vec![plain_row(
                &program.name,
                Some(&about.join(" · ")),
                Some(pill_badge(program.renderer.label(), fg, bg, true).into_any_element()),
                p,
            )],
            p,
        ));

        let now = self.snapshot.at_s;
        let second = FrameStats::of(&program.frames.recent(now, 1.0));
        let longer = FrameStats::of(&program.frames.recent(now, 10.0));
        let feed = program.drawing();
        let no_frames = if program.feeds.is_empty() {
            "the driver in this program reports none"
        } else if program.frames.recent(now, ALIVE_S).is_empty() {
            "no picture in the last seconds"
        } else {
            ""
        };
        let system = &self.snapshot.system;
        let tiles = div()
            .flex()
            .gap(px(10.0))
            .child(tile(
                "Frames a second",
                second.map_or(NO_NUMBER.to_owned(), |s| format!("{:.0}", s.fps)),
                match (second, longer) {
                    (Some(_), Some(longer)) => format!("1 % low {:.0}", longer.low1_fps),
                    _ => no_frames.to_owned(),
                },
                p,
            ))
            .child(tile(
                "Frame time",
                second.map_or(NO_NUMBER.to_owned(), |s| format!("{:.1} ms", s.mean_ms)),
                longer.map_or(String::new(), |s| format!("99 % under {:.1} ms", s.p99_ms)),
                p,
            ))
            .child(tile(
                "Processor",
                percent(program.cpu_percent),
                format!("of a core · machine {}", percent(system.cpu_percent)),
                p,
            ))
            .child(tile(
                "Memory",
                program.memory_bytes.map_or(NO_NUMBER.to_owned(), bytes_text),
                format!("machine {} used", bytes_text(system.memory_used)),
                p,
            ));
        parts.push(tiles.into_any_element());

        if let Some(Gpu::Busy(busy)) = &self.snapshot.gpu {
            parts.push(card(
                vec![plain_row(
                    "Mac's GPU, for this whole machine",
                    Some("The share of the last second in which the Mac's GPU worked for this machine, as the Mac reports it."),
                    Some(small(format!("{busy:.0} %"), p.text).into_any_element()),
                    p,
                )],
                p,
            ));
        }

        let times = program.frames.last(GRAPH_FRAMES);
        if !program.feeds.is_empty() {
            let scale = scale_ms(&times);
            let head = plain_row(
                "Frame times",
                Some("The time from one picture to the next, the newest on the right."),
                Some(small(format!("last {} pictures", times.len()), p.subtext).into_any_element()),
                p,
            );
            parts.push(card(vec![head, div().child(graph(times, scale, p))], p));
            if program.frames.missed > 0 {
                parts.push(caption(
                    &format!("{} pictures came between two looks and were not timed.", program.frames.missed),
                    p,
                ));
            }
        } else {
            parts.push(notice_banner(
                NoticeKind::Info,
                Some("No frame times for this program"),
                "The Kosmodrom driver in this program does not report its pictures: it is older than the \
                 monitor, or the program draws another way. Processor and memory are measured all the same.",
                p,
            ));
        }

        let installed = match &self.driver {
            Some(driver) => driver.version.clone().unwrap_or_else(|| "no driver package found".to_owned()),
            None => "Looking…".to_owned(),
        };
        let state = self.driver.as_ref().map(|driver| {
            let (fg, bg) = if driver.ready { (p.green, p.green_bg) } else { (p.amber, p.amber_bg) };
            pill_badge(&driver.state, fg, bg, true).into_any_element()
        });
        let mut rows = vec![plain_row("Installed driver", Some(&installed), state, p)];
        if let Some(feed) = feed {
            let mut words = vec![feed.driver.clone()];
            if !feed.detail.is_empty() {
                words.push(feed.detail.clone());
            }
            if let Some(machine) = feed.machine.label() {
                words.push(machine.to_owned());
            }
            let size = (feed.width > 0)
                .then(|| small(format!("{} × {}", feed.width, feed.height), p.subtext).into_any_element());
            rows.push(plain_row("Driver in this program", Some(&words.join(" · ")), size, p));
        }
        parts.push(card(rows, p));

        let findings = report::of(program, self.driver.as_ref(), system, now);
        let (worst, verdict) = report::verdict(&findings);
        let colours = |level| match level {
            Level::Good => (p.green, p.green_bg),
            Level::Note => (p.subtext, p.surface1),
            Level::Problem => (p.red, p.red_bg),
        };
        let (fg, bg) = colours(worst);
        let mut rows = vec![plain_row(
            "Compatibility report",
            Some("What the measurements say about how this program runs on Kosmodrom."),
            Some(pill_badge(verdict, fg, bg, true).into_any_element()),
            p,
        )];
        for finding in &findings {
            let (fg, bg) = colours(finding.level);
            let level = pill_badge(finding.level.word(), fg, bg, false).into_any_element();
            rows.push(plain_row(&finding.title, Some(&finding.detail), Some(level), p));
        }
        parts.push(card(rows, p));

        let mut missing: Vec<Div> = Vec::new();
        for feed in &program.feeds {
            for note in &feed.notes {
                let times = if note.count == 1 { "once".to_owned() } else { format!("{} times", note.count) };
                let words = format!("{} · {} · asked for {times}", note.kind.label(), feed.api.label());
                missing.push(plain_row(&note.name, Some(&words), None, p));
            }
        }
        if !missing.is_empty() {
            missing.insert(
                0,
                plain_row(
                    "Missing graphics features",
                    Some("What this program asked of the driver and did not get, as the driver reports it."),
                    Some(small(format!("{}", missing.len()), p.subtext).into_any_element()),
                    p,
                ),
            );
            parts.push(card(missing, p));
        }
    }

    fn others(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let others: Vec<&Program> =
            self.snapshot.programs.iter().filter(|program| Some(program.pid) != self.current).collect();
        if others.is_empty() && !self.pinned {
            return None;
        }
        let mut rows: Vec<Div> = Vec::new();
        if self.pinned {
            let follow = clickable_btn(
                "monitor-follow",
                "Choose by itself",
                BtnKind::Secondary,
                true,
                p,
                cx.listener(|monitor, _, _, cx| monitor.pin(None, cx)),
            );
            rows.push(plain_row(
                "This program was chosen by hand",
                Some("The monitor stays with it until it ends."),
                Some(follow.into_any_element()),
                p,
            ));
        }
        for program in others {
            let pid = program.pid;
            let show = clickable_btn(
                format!("monitor-show-{pid}"),
                "Show",
                BtnKind::Secondary,
                true,
                p,
                cx.listener(move |monitor, _, _, cx| monitor.pin(Some(pid), cx)),
            );
            let about = if program.desktop {
                format!("{} · part of the desktop", program.api_line())
            } else {
                program.api_line()
            };
            rows.push(plain_row(&program.name, Some(&about), Some(show.into_any_element()), p));
        }
        Some(card(rows, p))
    }

    /// The overlay's row: the switch, and the corner it goes to while none runs.
    fn overlay_part(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let runs = self.overlay_runs;
        let switch = clickable_btn(
            "monitor-overlay",
            if runs { "Hide overlay" } else { "Show overlay" },
            if runs { BtnKind::Secondary } else { BtnKind::Primary },
            true,
            p,
            cx.listener(|monitor, _, _, cx| monitor.toggle_overlay(cx)),
        );
        let mut rows = vec![plain_row(
            "Overlay",
            Some(if cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some() {
                "Draw statistics in the game, including full screen. For a Wayland shortcut, bind guesthouse-kosm-panel --toggle-overlay in your desktop settings."
            } else {
                "Draw statistics in the game, including full screen. Press Ctrl+Shift+F10 to hide them if the shortcut is available."
            }),
            Some(switch.into_any_element()),
            p,
        )];
        let mut corners = div().flex_shrink_0().flex().items_center().gap(px(6.0));
        for corner in Corner::ALL {
            let chosen = corner == self.corner;
            let mut chip = div()
                .id(gpui::SharedString::from(format!("monitor-overlay-{}", corner.word())))
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .border_1()
                .whitespace_nowrap()
                .text_size(px(12.0))
                .child(corner.label());
            chip = if chosen {
                chip.bg(p.accent_bg).border_color(p.accent).text_color(p.text)
            } else if runs {
                chip.bg(p.surface0).border_color(p.border).text_color(p.muted)
            } else {
                chip.bg(p.surface0)
                    .border_color(p.border)
                    .text_color(p.subtext)
                    .cursor(gpui::CursorStyle::PointingHand)
                    .on_click(cx.listener(move |monitor, _, _, cx| monitor.set_corner(corner, cx)))
            };
            corners = corners.child(chip);
        }
        let where_words = if runs { "Hide the overlay to move it." } else { "Where the overlay goes." };
        rows.push(plain_row("Corner", Some(where_words), Some(corners.into_any_element()), p));
        if let Some(why) = &self.overlay_error {
            rows.push(plain_row("Not done", Some(why), None, p));
        }
        card(rows, p)
    }

    fn package_parts(&self, p: &Palette, parts: &mut Vec<AnyElement>, cx: &mut Context<Self>) {
        let Some(package) = &self.preview else {
            let make = clickable_btn(
                "monitor-package",
                "Show contents…",
                BtnKind::Secondary,
                true,
                p,
                cx.listener(|monitor, _, _, cx| monitor.preview(cx)),
            );
            let mut rows = vec![plain_row(
                "Diagnostics package",
                Some(
                    "What the monitor measured, as one file for whoever looks after the driver. You see what \
                     is in it before it is written, and it is only written to a file here: nothing is sent.",
                ),
                Some(make.into_any_element()),
                p,
            )];
            match &self.message {
                Some(Ok(path)) => {
                    let open = clickable_btn(
                        "monitor-open-folder",
                        "Open folder",
                        BtnKind::Secondary,
                        true,
                        p,
                        cx.listener(|monitor, _, _, cx| monitor.open_folder(cx)),
                    );
                    rows.push(plain_row(
                        "Written",
                        Some(&path.to_string_lossy()),
                        Some(open.into_any_element()),
                        p,
                    ));
                }
                Some(Err(why)) => rows.push(plain_row("Not written", Some(why), None, p)),
                None => {}
            }
            parts.push(card(rows, p));
            return;
        };
        let mut rows = vec![plain_row(
            "What the package holds",
            Some(
                "A program is in it by its file name alone. No window contents, no arguments, no folders, \
                 no account name.",
            ),
            None,
            p,
        )];
        for section in &package.sections {
            let size = small(format!("{:.1} kB", section.bytes() as f32 / 1024.0), p.subtext);
            rows.push(plain_row(section.title, Some(&section.what), Some(size.into_any_element()), p));
        }
        let folder = bundle::folder().map_or(String::new(), |folder| folder.to_string_lossy().into_owned());
        let buttons = div()
            .flex()
            .gap(px(8.0))
            .child(clickable_btn(
                "monitor-package-cancel",
                "Cancel",
                BtnKind::Secondary,
                true,
                p,
                cx.listener(|monitor, _, _, cx| monitor.cancel(cx)),
            ))
            .child(clickable_btn(
                "monitor-package-write",
                "Write file",
                BtnKind::Primary,
                true,
                p,
                cx.listener(|monitor, _, _, cx| monitor.write(cx)),
            ));
        rows.push(plain_row(
            &package.file_name(),
            Some(&format!("{:.1} kB, into {folder}", package.text().len() as f32 / 1024.0)),
            Some(buttons.into_any_element()),
            p,
        ));
        parts.push(card(rows, p));
    }
}

impl Render for Monitor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::window::palette(self.backdrop, window);
        let mut parts = Vec::new();
        match self.program() {
            Some(program) => self.program_parts(program, &p, &mut parts),
            None => parts.push(card(
                vec![plain_row(
                    "No 3D program is running",
                    Some("Start a game or another program that draws in 3D. It appears here by itself."),
                    None,
                    &p,
                )],
                &p,
            )),
        }
        if let Some(Gpu::Unreported(why)) = &self.snapshot.gpu {
            parts.push(caption(&format!("The Mac's GPU usage is not reported: {why}"), &p));
        }
        parts.extend(self.others(&p, cx));
        parts.push(self.overlay_part(&p, cx));
        self.package_parts(&p, &mut parts, cx);
        div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .children(parts.into_iter().map(|part| div().flex_shrink_0().child(part)))
    }
}
