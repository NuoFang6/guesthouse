//! Shared GPUI desktop UI for Guesthouse.

#[cfg(target_os = "linux")]
mod activation;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod all_machines;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod areas;
#[cfg(target_os = "linux")]
mod client_frame;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod color_picker;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod components;
#[cfg(target_os = "linux")]
mod desktop;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod fields;
#[cfg(target_os = "linux")]
mod file_chooser;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod fonts;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod icon_tiles;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod icons;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod install_view;
/// One line of text being edited, for a window of its own that draws its fields itself, as the Linux
/// guests' Kosmodrom window does (`guest/linux/kosm-panel`).
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod line_edit;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod local;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod machine_bar;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod measure;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod menu;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod model;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod new_machine_modal;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod new_machine_sections;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod overview;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod palette_sheet;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod preview_release;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod report_modal;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod settings_page;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod setup;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod sheet;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod tab_hardware;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod tab_network;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod tab_sharing;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod tab_storage;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod tabs;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod text_field;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod text_input;
pub mod theme;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod titlebar;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod view;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod welcome;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod window_buttons;
#[cfg(target_os = "linux")]
mod window_check;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod window_placement;

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use gpui::Image as UiImage;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use model::{
    AppModel, ConsoleVm, CredentialsVm, DialogKind, DialogVm, DriveOptionVm, DrivePartitionVm, FileFilter,
    GuestKind, HardwareDraftVm, HostText, InstallProgressPhase, InstallProgressVm, InstallStepVm,
    MachineGlyph, MachineIcon, MachineStatus, MachineTint, MachineVm, MemoryShareVm, NetworkDraftVm,
    NewMachineVm, NewSystemOption, OverviewBannerVm, PaletteEntryVm, PaletteVm, PathKind, PathRequest,
    PlatformVm, PortForwardVm, PowerEntryVm, RemoteDeviceVm, ReportVm, ResourceMonitorVm, ServiceView,
    SettingsVm, SharedFolderVm, SharingVm, SnapshotVm, SpecsVm, StorageVm, TabId, ToastVm, UiAction,
    UseRowVm, machine_bar_words,
};
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use std::sync::Arc;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub fn jpeg_image(bytes: Vec<u8>) -> Arc<gpui::Image> {
    Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Jpeg, bytes))
}
/// A PNG, such as the thumbnail a Linux screen leaves, as an image the window can draw.
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub fn png_image(bytes: Vec<u8>) -> Arc<gpui::Image> {
    Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Png, bytes))
}
/// Whether the desktop says it blurs behind a see-through window, for a host's default backdrop.
#[cfg(target_os = "linux")]
pub use desktop::blur_offered;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use text_input::TextFieldId;
pub use theme::{AccentColor, BackdropMode, CustomThemeColors, ThemeFlavor};
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use theme::{Palette, resolve_flavor};
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use view::GuesthouseView;

#[cfg(target_os = "macos")]
use flume as mpsc;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
use gpui::{AppContext, Focusable, Size, TitlebarOptions, WindowBounds, WindowOptions, px};
#[cfg(windows)]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
#[cfg(any(windows, target_os = "linux"))]
use std::sync::mpsc;
#[cfg(any(windows, target_os = "linux"))]
use std::time::Duration;

/// Options controlling the native GPUI window creation and callbacks.
/// Remembered logical size and maximized state of the main GPUI window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedWindow {
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub maximized: bool,
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub struct WindowLaunch {
    pub initial: AppModel,
    pub updates: mpsc::Receiver<AppModel>,
    pub on_action: Arc<dyn Fn(UiAction) + Send + Sync>,
    #[cfg(windows)]
    pub on_hwnd: Option<Box<dyn FnOnce(isize) + Send>>,
    #[cfg(target_os = "linux")]
    pub initial_window: Option<SavedWindow>,
    #[cfg(target_os = "linux")]
    pub on_window_bounds: Option<Arc<dyn Fn(SavedWindow) + Send + Sync>>,
    #[cfg(target_os = "macos")]
    pub on_should_close: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    #[cfg(target_os = "macos")]
    pub on_visibility: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    #[cfg(target_os = "macos")]
    pub on_backdrop: Option<Arc<dyn Fn(BackdropMode) + Send + Sync>>,
}

/// Why the window can't open here.
#[derive(Debug)]
pub enum NoWindow {
    /// Neither `WAYLAND_DISPLAY` nor `DISPLAY` is set.
    NoDisplay,
    /// The display named doesn't answer.
    NoCompositor(String),
    /// No Vulkan device that can draw to a window: no driver, or none for this GPU.
    NoVulkan(String),
}

impl std::fmt::Display for NoWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoDisplay => {
                write!(f, "no display to open the window on (neither WAYLAND_DISPLAY nor DISPLAY is set)")
            }
            Self::NoCompositor(why) => write!(f, "can't reach the display: {why}"),
            Self::NoVulkan(why) => write!(
                f,
                "no Vulkan device can draw the window ({why}); the window draws with Vulkan, so this \
                 PC needs a Vulkan driver for its GPU (Mesa's, or the GPU maker's)"
            ),
        }
    }
}

impl std::error::Error for NoWindow {}

/// Whether `run_window` can open its window here. Call it first: where it can't, GPUI panics, and
/// this says why instead. On Linux it asks for the display and a Vulkan device as GPUI will, which
/// costs about 0.2 s at start (measured on a desktop with two GPUs); on Windows and macOS it is always `Ok`.
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub fn check_window() -> Result<(), NoWindow> {
    #[cfg(target_os = "linux")]
    return window_check::check();
    #[cfg(not(target_os = "linux"))]
    Ok(())
}

/// Runs the GPUI desktop window loop on the current thread until the window closes.
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub fn run_window(launch: WindowLaunch) {
    #[cfg(windows)]
    let WindowLaunch { initial, updates, on_action, mut on_hwnd } = launch;
    #[cfg(target_os = "macos")]
    let WindowLaunch { initial, updates, on_action, on_should_close, on_visibility, on_backdrop } = launch;
    #[cfg(target_os = "linux")]
    let WindowLaunch { initial, updates, on_action, initial_window, on_window_bounds } = launch;

    gpui_platform::application().run(move |cx| {
        fonts::register(cx);
        #[cfg(target_os = "macos")]
        register_macos_menus(cx);
        #[cfg(target_os = "linux")]
        let (target_w, target_h, start_maximized) = initial_window
            .map(|saved| {
                (
                    (saved.width as f32).clamp(900.0, 7680.0),
                    (saved.height as f32).clamp(580.0, 4320.0),
                    saved.maximized,
                )
            })
            .unwrap_or((1160.0, 740.0, false));
        #[cfg(not(target_os = "linux"))]
        let (target_w, target_h, start_maximized) = (1160.0_f32, 740.0_f32, false);
        let (display_id, bounds) =
            window_placement::centered_window_bounds(Size::new(px(target_w), px(target_h)), cx);
        let opening_bounds =
            if start_maximized { WindowBounds::Maximized(bounds) } else { WindowBounds::Windowed(bounds) };
        // The backdrop is drawn as chosen. Whether the compositor says it blurs only decides what the
        // Settings sheet says about it.
        #[cfg(target_os = "linux")]
        let blur = desktop::blur_offered();
        #[cfg(not(target_os = "linux"))]
        let blur = true;
        let backdrop = theme::window_background(initial.backdrop);
        #[cfg(target_os = "macos")]
        let initial_backdrop = initial.backdrop;
        let initial_clone = initial.clone();

        // The window's build step owns what it uses; the menu's actions below keep their own.
        #[cfg(target_os = "macos")]
        let (menu_action, menu_should_close) = (on_action.clone(), on_should_close.clone());
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(opening_bounds),
                titlebar: Some(TitlebarOptions {
                    title: Some("Guesthouse".into()),
                    appears_transparent: true,
                    #[cfg(target_os = "macos")]
                    traffic_light_position: Some(gpui::point(px(19.0), px(19.0))),
                    #[cfg(not(target_os = "macos"))]
                    traffic_light_position: None,
                }),
                window_background: backdrop,
                display_id,
                window_min_size: Some(Size::new(px(900.0), px(580.0))),
                // The compositor draws no frame: the app draws its own (client_frame.rs).
                #[cfg(target_os = "linux")]
                window_decorations: Some(gpui::WindowDecorations::Client),
                // The GTK app's id, which the desktop file and the icon are named by.
                #[cfg(target_os = "linux")]
                app_id: Some("io.github.xnixy.Guesthouse".into()),
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title("Guesthouse");
                window_placement::place_window_centered_on_cursor_monitor(window, target_w, target_h);
                #[cfg(windows)]
                if let Some(cb) = on_hwnd.take()
                    && let Some(hwnd) = extract_win32_hwnd(window)
                {
                    cb(hwnd);
                }
                let view = cx.new(|cx| {
                    let mut view = GuesthouseView::new(initial_clone, on_action.clone(), cx);
                    view.blur = blur;
                    view.model = view.tidy_model(view.model.clone());
                    #[cfg(target_os = "macos")]
                    {
                        view.on_backdrop = on_backdrop.clone();
                    }
                    view
                });
                #[cfg(target_os = "macos")]
                if let Some(cb) = &on_backdrop {
                    cb(initial_backdrop);
                }
                #[cfg(target_os = "linux")]
                follow_button_layout(&view, cx);
                let focus = view.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
                // The desktop's light or dark comes from the settings portal after the first
                // frame, and again whenever it changes: the System theme has to draw again then.
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                view.update(cx, |_, cx| {
                    cx.observe_window_appearance(window, |_, window, _| window.refresh()).detach();
                });
                #[cfg(target_os = "linux")]
                if let Some(report) = on_window_bounds.clone() {
                    let remembered = std::rc::Rc::new(std::cell::Cell::new((
                        target_w.round() as u32,
                        target_h.round() as u32,
                    )));
                    let last_sent = std::rc::Rc::new(std::cell::Cell::new(initial_window));
                    let record = move |window: &gpui::Window| {
                        let saved = snapshot_window_bounds(window, &remembered);
                        if last_sent.get() != Some(saved) {
                            last_sent.set(Some(saved));
                            report(saved);
                        }
                    };
                    let on_resize = record.clone();
                    view.update(cx, |_, cx| {
                        cx.observe_window_bounds(window, move |_, window, _| on_resize(window)).detach();
                    });
                    window.on_window_should_close(cx, move |window, _| {
                        record(window);
                        true
                    });
                }
                #[cfg(target_os = "macos")]
                {
                    if let Some(report) = on_visibility {
                        report(window.is_visible());
                        window
                            .observe_window_visibility(move |state, window, _| {
                                // A decoded image may still be waiting for its first frame.
                                if state.is_visible() {
                                    window.refresh();
                                }
                                report(state.is_visible());
                            })
                            .detach();
                    }
                    let guard = on_should_close.clone();
                    let on_quit = on_action.clone();
                    window.on_window_should_close(cx, move |_, _| {
                        if let Some(guard) = &guard
                            && !guard()
                        {
                            return false;
                        }
                        on_quit(UiAction::CloseWindow);
                        true
                    });
                }
                // Wait for the first update on the Mac, then coalesce queued models on every platform.
                let entity = view.clone();
                window
                    .spawn(cx, async move |cx| {
                        loop {
                            #[cfg(target_os = "macos")]
                            let mut latest = match updates.recv_async().await {
                                Ok(model) => Some(model),
                                Err(_) => break,
                            };
                            #[cfg(not(target_os = "macos"))]
                            let mut latest = None;
                            let mut disconnected = false;
                            loop {
                                match updates.try_recv() {
                                    Ok(model) => latest = Some(model),
                                    Err(mpsc::TryRecvError::Empty) => break,
                                    Err(mpsc::TryRecvError::Disconnected) => {
                                        disconnected = true;
                                        break;
                                    }
                                }
                            }

                            if let Some(next_model) = latest {
                                let _ = cx.update(|window, app| {
                                    entity.update(app, |view, view_cx| {
                                        if view.apply_model(next_model, window, view_cx) {
                                            view_cx.notify();
                                        }
                                    });
                                });
                            }

                            if disconnected {
                                break;
                            }
                            #[cfg(not(target_os = "macos"))]
                            cx.background_executor().timer(Duration::from_millis(16)).await;
                        }
                    })
                    .detach();
                view
            },
        );
        // GPUI opens the window in a task of its own, and picks its GPU then. Where none can draw
        // the window it answers with an error. On Linux the app ends saying why, as `check_window`
        // did when it asked for a device itself. Windows and the Mac draw with Direct3D and Metal,
        // and their apps have no terminal to say it in: there it is a panic, as it was before GPUI
        // answered with an error, which the Windows app's panic file and the Mac's crash report keep.
        cx.spawn(async move |_| {
            if let Err(err) = opening.await {
                #[cfg(target_os = "linux")]
                {
                    eprintln!("The window can't open: {}", NoWindow::NoVulkan(format!("{err:#}")));
                    std::process::exit(1);
                }
                #[cfg(not(target_os = "linux"))]
                panic!("the window can't open: {err:#}");
            }
        })
        .detach();

        #[cfg(target_os = "macos")]
        {
            let guard = menu_should_close;
            let on_quit = menu_action.clone();
            cx.on_action(move |_: &macos_menu::QuitApp, cx| {
                if let Some(guard) = &guard
                    && !guard()
                {
                    return;
                }
                on_quit(UiAction::Dialogs(areas::dialogs::DialogsAction::Key(areas::dialogs::Key::Quit)));
                cx.quit();
            });
            let on_settings = menu_action.clone();
            cx.on_action(move |_: &macos_menu::OpenSettings, _| {
                on_settings(UiAction::OpenSettings);
            });
            let on_new = menu_action.clone();
            cx.on_action(move |_: &macos_menu::NewMachine, _| {
                on_new(UiAction::OpenNewMachine);
            });
            let on_about = menu_action.clone();
            cx.on_action(move |_: &macos_menu::OpenAbout, _| {
                on_about(UiAction::Dialogs(areas::dialogs::DialogsAction::OpenAbout));
            });
            let on_palette = menu_action.clone();
            cx.on_action(move |_: &macos_menu::OpenPalette, _| {
                on_palette(UiAction::OpenPalette);
            });
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
        }

        cx.activate(true);
    });
}

#[cfg(target_os = "macos")]
mod macos_menu {
    use gpui::{App, Menu, MenuItem, OsAction, actions};

    actions!(
        guesthouse_ui,
        [
            QuitApp,
            OpenSettings,
            NewMachine,
            OpenAbout,
            OpenPalette,
            EditCut,
            EditCopy,
            EditPaste,
            EditSelectAll
        ]
    );

    pub fn register(cx: &mut App) {
        cx.set_menus(vec![
            Menu {
                name: "Guesthouse".into(),
                items: vec![
                    MenuItem::action("About Guesthouse", OpenAbout),
                    MenuItem::separator(),
                    MenuItem::action("Settings…", OpenSettings),
                    MenuItem::separator(),
                    MenuItem::action("Quit Guesthouse", QuitApp),
                ],
                disabled: false,
            },
            Menu {
                name: "File".into(),
                items: vec![
                    MenuItem::action("New Machine…", NewMachine),
                    MenuItem::action("Command Palette…", OpenPalette),
                ],
                disabled: false,
            },
            Menu {
                name: "Edit".into(),
                items: vec![
                    MenuItem::os_action("Cut", EditCut, OsAction::Cut),
                    MenuItem::os_action("Copy", EditCopy, OsAction::Copy),
                    MenuItem::os_action("Paste", EditPaste, OsAction::Paste),
                    MenuItem::os_action("Select All", EditSelectAll, OsAction::SelectAll),
                ],
                disabled: false,
            },
        ]);
    }
}

#[cfg(target_os = "macos")]
fn register_macos_menus(cx: &mut gpui::App) {
    macos_menu::register(cx);
}

#[cfg(windows)]
fn extract_win32_hwnd(window: &gpui::Window) -> Option<isize> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

/// The titlebar's buttons follow the desktop's layout, from the Settings portal, and its changes.
/// With no portal, or none within a second, they are minimize, maximize and close on the right.
#[cfg(target_os = "linux")]
fn follow_button_layout(view: &gpui::Entity<GuesthouseView>, cx: &mut gpui::App) {
    use window_buttons::ButtonLayout;
    view.update(cx, |_, cx| {
        cx.spawn(async move |this, cx| {
            desktop::watch_button_layout(|layout| {
                let _ = this.update(cx, |view, cx| {
                    view.buttons = Some(ButtonLayout::parse(&layout));
                    cx.notify();
                });
            })
            .await;
            let _ = this.update(cx, |view, cx| {
                view.buttons.get_or_insert_with(ButtonLayout::default);
                cx.notify();
            });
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

#[cfg(target_os = "linux")]
fn snapshot_window_bounds(window: &gpui::Window, remembered: &std::cell::Cell<(u32, u32)>) -> SavedWindow {
    match window.window_bounds() {
        WindowBounds::Windowed(bounds) => {
            let w = f32::from(bounds.size.width).round().clamp(900.0, 7680.0) as u32;
            let h = f32::from(bounds.size.height).round().clamp(580.0, 4320.0) as u32;
            remembered.set((w, h));
            SavedWindow { width: w, height: h, maximized: false }
        }
        WindowBounds::Maximized(bounds) => {
            let bw = f32::from(bounds.size.width).round() as u32;
            let bh = f32::from(bounds.size.height).round() as u32;
            let (w, h) = if bw >= 900 && bh >= 580 { (bw.min(7680), bh.min(4320)) } else { remembered.get() };
            SavedWindow { width: w, height: h, maximized: true }
        }
        WindowBounds::Fullscreen(_) => {
            let (width, height) = remembered.get();
            SavedWindow { width, height, maximized: false }
        }
    }
}
