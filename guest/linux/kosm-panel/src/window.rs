//! The window itself, opened as the app's install window is: it draws its own frame, its buttons
//! follow the desktop's layout, and its colours follow the desktop's light or dark. A guest has no
//! Guesthouse preferences, so the look is the app's before anyone chose: the System theme, and
//! Frosted Glass where the desktop blurs behind windows.

#[cfg(target_os = "linux")]
use crate::guest::Seen;
#[cfg(target_os = "linux")]
use crate::view::Panel;
#[cfg(windows)]
use crate::windows::Panel;
use gpui::{App, AppContext, Size, TitlebarOptions, WeakEntity, Window, WindowBounds, WindowOptions, px};
#[cfg(target_os = "linux")]
use guesthouse_ui::setup::watch_button_layout;
use guesthouse_ui::theme::BackdropWindow;
#[cfg(target_os = "linux")]
use guesthouse_ui::window_buttons::ButtonLayout;
use guesthouse_ui::window_placement;
use guesthouse_ui::{AccentColor, BackdropMode, CustomThemeColors, Palette, ThemeFlavor};
#[cfg(target_os = "linux")]
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, Mutex};
#[cfg(target_os = "linux")]
use std::time::Duration;

pub const TITLE: &str = "Kosmodrom";
/// The desktop file's name, so the desktop shows its icon for the window.
#[cfg(target_os = "linux")]
const APP_ID: &str = "com.ruxn.guesthouse.KosmPanel";
const WIDTH: f32 = 720.0;
const HEIGHT: f32 = 640.0;
const MIN_WIDTH: f32 = 600.0;
const MIN_HEIGHT: f32 = 420.0;

/// Which page the window opens on (`--page performance`, `--page monitor`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FirstPage {
    #[default]
    Default,
    Performance,
    Monitor,
}

/// Runs the window until it closes. `Err` says why none opened.
pub fn run(#[cfg(target_os = "linux")] seen: Seen, first: FirstPage) -> Result<(), String> {
    let failed = Arc::new(Mutex::new(None));
    let no_window = failed.clone();
    let open_panel: Arc<Mutex<Option<WeakEntity<Panel>>>> = Arc::new(Mutex::new(None));
    let store_panel = open_panel.clone();
    gpui_platform::application().run(move |cx| {
        let fail = move |why: &str, cx: &mut App| {
            *no_window.lock().unwrap_or_else(|e| e.into_inner()) = Some(why.to_owned());
            cx.quit();
        };
        #[cfg(target_os = "linux")]
        if !font_here(cx) {
            fail("no font to draw it with", cx);
            return;
        }
        #[cfg(windows)]
        let backdrop = BackdropMode::FrostedGlass;
        #[cfg(target_os = "linux")]
        let backdrop =
            if guesthouse_ui::blur_offered() { BackdropMode::FrostedGlass } else { BackdropMode::Solid };
        let (display_id, bounds) =
            window_placement::centered_window_bounds(Size::new(px(WIDTH), px(HEIGHT)), cx);
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(TITLE.into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                window_background: backdrop.window_background(),
                display_id,
                window_min_size: Some(Size::new(px(MIN_WIDTH), px(MIN_HEIGHT))),
                #[cfg(target_os = "linux")]
                window_decorations: Some(gpui::WindowDecorations::Client),
                #[cfg(target_os = "linux")]
                app_id: Some(APP_ID.into()),
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title(TITLE);
                window_placement::place_window_centered_on_cursor_monitor(window, WIDTH, HEIGHT);
                #[cfg(target_os = "linux")]
                let view = cx.new(|cx| Panel::new(seen, backdrop, first, cx));
                #[cfg(windows)]
                let view = cx.new(|cx| Panel::new(backdrop, first, cx));
                *store_panel.lock().unwrap_or_else(|e| e.into_inner()) = Some(view.downgrade());
                view.update(cx, |_, cx| {
                    cx.observe_window_appearance(window, |_, window, _| window.refresh()).detach();
                    // Refresh when returning from a full-screen or 1080p benchmark window.
                    cx.observe_window_activation(window, |_, window, _| window.refresh()).detach();
                });
                let closing = view.downgrade();
                window.on_window_should_close(cx, move |_, cx| {
                    let _ = closing.update(cx, |panel, cx| panel.stop_benchmark(cx));
                    true
                });
                #[cfg(target_os = "linux")]
                follow_button_layout(&view, cx);
                view
            },
        );
        // GPUI opens the window in a task of its own: why none opened is known when that ends.
        cx.spawn(async move |cx| {
            if let Err(why) = opening.await {
                cx.update(|cx| fail(&format!("{why:#}"), cx));
            }
        })
        .detach();
        // The program ends with its window, however it was closed.
        cx.on_window_closed(move |cx, _| {
            if let Some(panel) = open_panel.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = panel.update(cx, |panel, cx| panel.stop_benchmark(cx));
            }
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
    // Give any GravityMark run thread up to 1 s to kill its child and remove its temp folder.
    crate::performance::gravitymark::shutdown_runs();
    match failed.lock().unwrap_or_else(|e| e.into_inner()).take() {
        Some(why) => Err(why),
        None => Ok(()),
    }
}

pub fn palette(backdrop: BackdropMode, window: &Window) -> Palette {
    Palette::build(
        ThemeFlavor::System,
        AccentColor::default(),
        backdrop,
        &CustomThemeColors::default(),
        window.appearance(),
    )
}

/// Whether text can be drawn. GPUI finds the fonts through fontconfig, and with none it panics at
/// the first text; it only says by panicking, so the hook that prints a panic is left out of the ask.
#[cfg(target_os = "linux")]
fn font_here(cx: &mut App) -> bool {
    let text = cx.text_system().clone();
    let system_font = gpui::font(".SystemUIFont");
    let hook = panic::take_hook();
    panic::set_hook(Box::new(|_| {}));
    let found = panic::catch_unwind(AssertUnwindSafe(|| text.resolve_font(&system_font))).is_ok();
    panic::set_hook(hook);
    found
}

/// The desktop's button layout from the Settings portal, and its changes; with no answer within a
/// second, minimize, maximize and close on the right, as the app's window does.
#[cfg(target_os = "linux")]
fn follow_button_layout(view: &gpui::Entity<Panel>, cx: &mut App) {
    view.update(cx, |_, cx| {
        cx.spawn(async move |this, cx| {
            watch_button_layout(|layout| {
                let _ = this.update(cx, |view, cx| {
                    view.buttons = Some(ButtonLayout::parse(&layout));
                    cx.notify();
                });
            })
            .await;
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let _ = this.update(cx, |view, cx| {
                if view.buttons.is_none() {
                    view.buttons = Some(ButtonLayout::default());
                    cx.notify();
                }
            });
        })
        .detach();
    });
}
