//! The small window of `guesthouse --app`, for a desktop to show it on. A click on a launcher entry has
//! no terminal, and a machine that is off takes about a minute to come up, so the window says how far
//! the opening has come and goes away when the program's own window is there. An opening that stops is
//! said here too, with the button that gets past what stopped it.
//!
//! The opening itself is `guesthouse_app_core::headless::open_staged`, on a thread of its own, and what
//! the window says is `guesthouse_app_core::app_windows::opening`. An opening that is over soon shows
//! nothing: on a machine that runs, or is paused, a program takes a second or two.

use super::activation;
use super::launch::{Request, start_viewer};
use super::opening_page::{Content, Laid, Page, Press, WIDTH, lay_out, main_press, paint};
use crate::bar_paint::Painter;
use crate::theme;
use crate::wayland::shm_pool::{ShmBufferTag, ShmPool};
use calloop::EventLoop;
use calloop::signals::{Signal, Signals};
use calloop_wayland_source::WaylandSource;
use guesthouse_app_core::app_windows::opening::{self, Action, Offer, Stage, StepState, Stopped, Why};
use guesthouse_app_core::context::Context;
use guesthouse_app_core::headless::{Opening, open_staged, runs, turn_on, wait_screen_closed};
use guesthouse_app_core::log::write_log;
use guesthouse_app_core::machine::Machine;
use guesthouse_app_core::screen::ask_to_close;
use guesthouse_app_core::settings::read_prefs;
use guesthouse_app_core::tasks::slot_of;
use guesthouse_basics::theme::ThemePalette;
use std::io::{self, Write};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use wayland_client::protocol::{
    wl_buffer::{self, WlBuffer},
    wl_compositor::WlCompositor,
    wl_keyboard::{self, KeyState, WlKeyboard},
    wl_pointer::{self, ButtonState, WlPointer},
    wl_registry::{self, WlRegistry},
    wl_seat::{self, Capability, WlSeat},
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_surface::{self, WlSurface},
};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
    wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};

/// An opening that is over sooner shows no window, which would only flicker. One that has to start the
/// machine shows it at once, as that takes most of a minute.
const SHOW_AFTER: Duration = Duration::from_secs(3);
/// How long the program's own window is waited for once the program was asked for. A program that only
/// brings the window it has to the front opens none, and the window here goes after this long.
const SHOWN_WAIT: Duration = Duration::from_secs(12);
/// How long the screen has to let go of the machine once it has closed.
const SCREEN_CLOSE_WAIT: Duration = Duration::from_secs(10);
const FRAME: Duration = Duration::from_millis(50);
const KEY_ESCAPE: u32 = 1;
const KEY_ENTER: u32 = 28;
const LEFT_BUTTON: u32 = 0x110;

/// What the thread that does the opening says to the window.
enum Event {
    /// A line of its own before the stages: a shutdown, or the screen being closed.
    Before(String),
    Stage(Stage),
    Shown,
    Stopped(Stopped),
}

/// What is done before the opening itself.
#[derive(Clone, Copy, PartialEq, Eq)]
enum First {
    Nothing,
    /// App windows is turned on, and a machine that runs is shut down for it.
    TurnOn,
    /// The machine's screen is asked to close, which is waited for.
    ScreenClosing,
}

/// What an opening's thread takes with it.
#[derive(Clone)]
struct Job {
    context: Arc<Context>,
    request: Request,
    machine_id: String,
    machine_name: String,
    /// What the desktop gave the click, for the program's window to have the focus with, until this
    /// window has used it itself.
    token: Arc<Mutex<Option<String>>>,
    /// The program was asked for, whatever becomes of the window here.
    opened: Arc<AtomicBool>,
}

struct OpeningDialog {
    qh: QueueHandle<Self>,
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    activation: Option<XdgActivationV1>,
    shapes: Option<WpCursorShapeManagerV1>,
    seat: Option<WlSeat>,
    pointer: Option<WlPointer>,
    keyboard: Option<WlKeyboard>,
    surface: Option<WlSurface>,
    xdg_surface: Option<XdgSurface>,
    toplevel: Option<XdgToplevel>,
    shm_pool: ShmPool,
    painter: Painter,
    palette: ThemePalette,
    page: Page,
    laid: Laid,
    scale: i32,
    phase: f32,
    at: (f64, f64),
    configured: bool,
    /// What is on the screen is not the page as it is now.
    stale: bool,
    running: bool,
    job: Job,
    program_name: String,
    first_stage: Option<Stage>,
    /// Counts the openings begun, so that what an earlier one still says is not taken for the newest.
    round: u32,
    began: Instant,
    events: calloop::channel::Sender<(u32, Event)>,
}

delegate_noop!(OpeningDialog: ignore WlCompositor);
delegate_noop!(OpeningDialog: ignore WlShm);
delegate_noop!(OpeningDialog: ignore WlShmPool);
delegate_noop!(OpeningDialog: ignore XdgActivationV1);
delegate_noop!(OpeningDialog: ignore WpCursorShapeManagerV1);
delegate_noop!(OpeningDialog: ignore WpCursorShapeDeviceV1);

impl Dispatch<WlRegistry, ()> for OpeningDialog {
    fn event(
        s: &mut Self,
        reg: &WlRegistry,
        ev: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global { name, interface, version } = ev {
            match interface.as_str() {
                "wl_compositor" => s.compositor = Some(reg.bind(name, version.min(6), qh, ())),
                "wl_shm" => s.shm = Some(reg.bind(name, version.min(1), qh, ())),
                "xdg_wm_base" => s.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
                "xdg_activation_v1" => s.activation = Some(reg.bind(name, version.min(1), qh, ())),
                "wp_cursor_shape_manager_v1" => s.shapes = Some(reg.bind(name, version.min(1), qh, ())),
                "wl_seat" if s.seat.is_none() => s.seat = Some(reg.bind(name, version.min(5), qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSurface, ()> for OpeningDialog {
    fn event(
        s: &mut Self,
        surface: &WlSurface,
        ev: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_surface::Event::PreferredBufferScale { factor } = ev
            && factor != s.scale
        {
            s.scale = factor.max(1);
            surface.set_buffer_scale(s.scale);
            s.stale = true;
        }
    }
}

impl Dispatch<WlSeat, ()> for OpeningDialog {
    fn event(
        s: &mut Self,
        seat: &WlSeat,
        ev: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(c) } = ev {
            if c.contains(Capability::Pointer) && s.pointer.is_none() {
                s.pointer = Some(seat.get_pointer(qh, ()));
            }
            if c.contains(Capability::Keyboard) && s.keyboard.is_none() {
                s.keyboard = Some(seat.get_keyboard(qh, ()));
            }
        }
    }
}

impl Dispatch<WlKeyboard, ()> for OpeningDialog {
    fn event(
        s: &mut Self,
        _: &WlKeyboard,
        ev: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key { key, state: WEnum::Value(KeyState::Pressed), .. } = ev {
            match key {
                KEY_ESCAPE => s.press(Press::Close),
                KEY_ENTER => {
                    if let Some(press) = main_press(&s.page) {
                        s.press(press);
                    }
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlPointer, ()> for OpeningDialog {
    fn event(
        s: &mut Self,
        pointer: &WlPointer,
        ev: wl_pointer::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match ev {
            wl_pointer::Event::Enter { serial, surface_x, surface_y, .. } => {
                if let Some(shapes) = &s.shapes {
                    let device = shapes.get_pointer(pointer, qh, ());
                    device.set_shape(serial, Shape::Default);
                    device.destroy();
                }
                s.pointer_at((surface_x, surface_y));
            }
            wl_pointer::Event::Motion { surface_x, surface_y, .. } => s.pointer_at((surface_x, surface_y)),
            wl_pointer::Event::Leave { .. } => s.pointer_at((-1.0, -1.0)),
            wl_pointer::Event::Button {
                serial,
                button: LEFT_BUTTON,
                state: WEnum::Value(ButtonState::Pressed),
                ..
            } => match s.under_pointer() {
                Some(press) => s.press(press),
                None => {
                    if let (Some(toplevel), Some(seat)) = (&s.toplevel, &s.seat) {
                        toplevel._move(seat, serial);
                    }
                }
            },
            _ => {}
        }
    }
}

impl Dispatch<XdgWmBase, ()> for OpeningDialog {
    fn event(
        _: &mut Self,
        wm: &XdgWmBase,
        ev: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for OpeningDialog {
    fn event(
        s: &mut Self,
        xdg: &XdgSurface,
        ev: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = ev {
            xdg.ack_configure(serial);
            s.configured = true;
            s.stale = true;
        }
    }
}

impl Dispatch<XdgToplevel, ()> for OpeningDialog {
    fn event(
        s: &mut Self,
        _: &XdgToplevel,
        ev: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Close = ev {
            s.running = false;
        }
    }
}

impl Dispatch<WlBuffer, ShmBufferTag> for OpeningDialog {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        ev: wl_buffer::Event,
        tag: &ShmBufferTag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = ev {
            tag.busy.store(false, Ordering::Release);
        }
    }
}

impl OpeningDialog {
    fn under_pointer(&self) -> Option<Press> {
        let (x, y) = self.at;
        self.laid.buttons.iter().find(|(rect, _)| rect.has(x, y)).map(|(_, press)| *press)
    }

    fn pointer_at(&mut self, at: (f64, f64)) {
        let before = self.under_pointer();
        self.at = at;
        self.stale |= before != self.under_pointer();
    }

    fn press(&mut self, press: Press) {
        match press {
            Press::Close => self.running = false,
            Press::ShowLog => {
                let shown = Command::new("xdg-open")
                    .arg(self.job.context.paths.log_file())
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
                if let Ok(mut child) = shown {
                    thread::spawn(move || child.wait());
                }
            }
            Press::Act(action) => self.begin(match action {
                Action::Again => First::Nothing,
                Action::TurnOn | Action::TurnOnAndRestart => First::TurnOn,
                Action::CloseScreen => First::ScreenClosing,
            }),
        }
    }

    /// Begins an opening, the first or one a button asked for.
    fn begin(&mut self, first: First) {
        self.round += 1;
        self.first_stage = None;
        self.began = Instant::now();
        self.show_steps(vec![(opening::title(&self.program_name), StepState::Now)]);
        let (job, events, round) = (self.job.clone(), self.events.clone(), self.round);
        thread::spawn(move || {
            work(&job, first, &|event| {
                let _ = events.send((round, event));
            });
        });
    }

    fn take(&mut self, event: Event) {
        match event {
            Event::Before(text) => {
                self.show_steps(vec![(text, StepState::Now)]);
                self.open_window();
            }
            Event::Stage(stage) => {
                let first = *self.first_stage.get_or_insert(stage);
                let steps = opening::steps(&self.job.machine_name, &self.program_name, stage, first);
                self.show_steps(steps.into_iter().map(|step| (step.text, step.state)).collect());
                if stage == Stage::Starting {
                    self.open_window();
                }
            }
            Event::Shown => self.running = false,
            Event::Stopped(stopped) => self.stopped(&stopped),
        }
    }

    /// The lines of an opening under way, and the one button that gives up waiting for it.
    fn show_steps(&mut self, steps: Vec<(String, StepState)>) {
        self.show(Page {
            heading: opening::title(&self.program_name),
            content: Content::Steps(steps),
            buttons: vec![("Cancel".to_owned(), Press::Close)],
        });
    }

    /// An opening that stopped: why, and the way on if there is one. The window comes up for it at once.
    fn stopped(&mut self, stopped: &Stopped) {
        let running = runs(&self.job.context, &self.job.machine_id);
        let Offer { heading, body, action, log } =
            opening::offer(stopped, &self.job.machine_name, &self.program_name, running);
        let mut buttons = Vec::new();
        if log {
            buttons.push(("Show Log".to_owned(), Press::ShowLog));
        }
        buttons.push(("Close".to_owned(), Press::Close));
        if let Some(action) = action {
            buttons.push((action.label().to_owned(), Press::Act(action)));
        }
        self.show(Page { heading, content: Content::Words(body), buttons });
        self.open_window();
    }

    fn show(&mut self, page: Page) {
        self.laid = lay_out(&page, &self.painter);
        self.page = page;
        self.stale = true;
        self.set_size();
    }

    fn set_size(&self) {
        if let Some(toplevel) = &self.toplevel {
            toplevel.set_min_size(WIDTH, self.laid.height);
            toplevel.set_max_size(WIDTH, self.laid.height);
        }
    }

    fn open_window(&mut self) {
        if self.toplevel.is_some() {
            return;
        }
        let (Some(compositor), Some(wm_base)) = (&self.compositor, &self.wm_base) else { return };
        let surface = compositor.create_surface(&self.qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &self.qh, ());
        let toplevel = xdg_surface.get_toplevel(&self.qh, ());
        toplevel.set_title(opening::title(&self.program_name));
        toplevel.set_app_id(guesthouse_app_core::screen::WINDOW_APP_ID.to_owned());
        surface.commit();
        self.surface = Some(surface);
        self.xdg_surface = Some(xdg_surface);
        self.toplevel = Some(toplevel);
        self.set_size();
    }

    fn paint(&mut self) {
        let turns = matches!(self.page.content, Content::Steps(_));
        if !self.configured || !(self.stale || turns) {
            return;
        }
        let (Some(surface), Some(shm)) = (&self.surface, &self.shm) else { return };
        let under = self.under_pointer();
        let scale = self.scale as f32;
        let Some(picture) =
            paint(&mut self.painter, &self.page, &self.laid, &self.palette, scale, self.phase, under)
        else {
            return;
        };
        if let Some(buffer) = self.shm_pool.upload_pixmap(shm, &self.qh, &picture) {
            surface.attach(Some(&buffer), 0, 0);
            surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
            surface.commit();
            self.stale = false;
            // The window is up: the click's focus is for it now.
            if let (Some(activation), Some(token)) =
                (&self.activation, self.job.token.lock().ok().and_then(|mut token| token.take()))
            {
                activation.activate(token, surface);
            }
        }
    }
}

/// What an opening prints, for whoever still reads it: a desktop that started this need not, and an
/// opening does not fail over it.
struct Printed;

impl Write for Printed {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let _ = io::stdout().write_all(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = io::stdout().flush();
        Ok(())
    }
}

/// The opening, on a thread of its own: what a button asked for first, then the same steps a terminal
/// gets, and then the wait for the program's window. What it prints goes where the command's did.
fn work(job: &Job, first: First, say: &dyn Fn(Event)) {
    let Job { context, request, machine_id, machine_name, .. } = job;
    let mut out = Printed;
    let before = match first {
        First::Nothing => Ok(()),
        First::TurnOn => {
            if runs(context, &request.machine) {
                say(Event::Before(opening::shutting_down(machine_name)));
            }
            turn_on(context, &request.machine, &mut out)
        }
        First::ScreenClosing => {
            say(Event::Before(opening::closing_screen(machine_name)));
            ask_to_close(context, machine_id)
                .and_then(|_| wait_screen_closed(context, &request.machine, SCREEN_CLOSE_WAIT))
        }
    };
    let result = before.map_err(|failure| Stopped::new(Why::Other, failure.0)).and_then(|()| {
        let opening =
            Opening { machine: &request.machine, program: &request.program, start_menu: request.start_menu };
        open_staged(context, &opening, &mut start_viewer, &mut out, &mut |stage| {
            if stage == Stage::Asking {
                leave_token(job);
            }
            say(Event::Stage(stage));
        })
    });
    match result {
        Ok(asked) => {
            // The step is done here: a window closed during the wait below takes nothing back.
            job.opened.store(true, Ordering::Relaxed);
            asked.wait_shown(context, SHOWN_WAIT);
            say(Event::Shown);
        }
        Err(stopped) => {
            let _ = writeln!(io::stderr(), "{}", stopped.text);
            let _ = write_log(context, &format!("guesthouse --app {}: {}", request.machine, stopped.text));
            say(Event::Stopped(stopped));
        }
    }
}

/// The program is about to be asked for: the viewer that shows its window has the token from here.
fn leave_token(job: &Job) {
    let Some(token) = job.token.lock().ok().and_then(|mut token| token.take()) else { return };
    if let Some(slot) =
        load(&job.context, &job.machine_id).and_then(|machine| slot_of(&job.context, &machine))
    {
        activation::leave(&job.context, slot, &token);
    }
}

fn load(context: &Context, id: &str) -> Option<Machine> {
    guesthouse_app_core::machine::load(context, id).ok()
}

/// Runs `guesthouse --app` with the window. Returns `None` if there is no Wayland desktop to show it on.
/// The code is a failure unless the program was asked for and a viewer shows the machine's windows, as
/// it is without the window.
pub fn run(context: Arc<Context>, request: Request, token: Option<String>) -> Option<ExitCode> {
    let conn = Connection::connect_to_env().ok()?;
    let mut event_loop: EventLoop<'static, OpeningDialog> = EventLoop::try_new().ok()?;
    let handle = event_loop.handle();
    let mut queue = conn.new_event_queue::<OpeningDialog>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());

    let machine = super::find_machine(&context, &request.machine).ok();
    let program_name = match &machine {
        Some(machine) => opening::program_name(&context, machine, &request.program, request.start_menu),
        None => opening::derived_name(&request.program),
    };
    let (machine_id, machine_name) = match machine {
        Some(machine) => (machine.id, machine.name),
        None => (request.machine.clone(), request.machine.clone()),
    };
    let (events, from_work) = calloop::channel::channel::<(u32, Event)>();
    let palette = theme::palette_from_prefs(&read_prefs(&context));
    let opened = Arc::new(AtomicBool::new(false));
    let token = Arc::new(Mutex::new(token));
    let painter = Painter::new();
    let page = Page { heading: String::new(), content: Content::Steps(Vec::new()), buttons: Vec::new() };
    let mut state = OpeningDialog {
        qh: qh.clone(),
        compositor: None,
        shm: None,
        wm_base: None,
        activation: None,
        shapes: None,
        seat: None,
        pointer: None,
        keyboard: None,
        surface: None,
        xdg_surface: None,
        toplevel: None,
        shm_pool: ShmPool::new(),
        laid: lay_out(&page, &painter),
        painter,
        palette,
        page,
        scale: 1,
        phase: 0.0,
        at: (-1.0, -1.0),
        configured: false,
        stale: false,
        running: true,
        job: Job { context, request, machine_id, machine_name, token, opened: opened.clone() },
        program_name,
        first_stage: None,
        round: 0,
        began: Instant::now(),
        events,
    };
    queue.roundtrip(&mut state).ok()?;
    if state.compositor.is_none() || state.wm_base.is_none() || state.shm.is_none() {
        return None;
    }

    WaylandSource::new(conn.clone(), queue).insert(handle.clone()).ok()?;
    if let Ok(sigs) = Signals::new(&[Signal::SIGINT, Signal::SIGTERM]) {
        let _ = handle.insert_source(sigs, |_, _, s: &mut OpeningDialog| s.running = false);
    }
    let _ = handle.insert_source(from_work, |event, _, s: &mut OpeningDialog| {
        if let calloop::channel::Event::Msg((round, event)) = event
            && round == s.round
        {
            s.take(event);
        }
    });

    state.begin(First::Nothing);
    while state.running {
        let _ = event_loop.dispatch(Some(FRAME), &mut state);
        if state.toplevel.is_none() && state.began.elapsed() >= SHOW_AFTER {
            state.open_window();
        }
        state.phase = (state.phase + 0.25) % std::f32::consts::TAU;
        state.paint();
        let _ = conn.flush();
    }
    Some(if opened.load(Ordering::Relaxed) { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}
