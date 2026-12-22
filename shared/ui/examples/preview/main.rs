//! The shared window with made-up machines, for looking at its pages without a host app, a service
//! or a guest. It reads the variables the Windows app's preview reads:
//!
//! ```sh
//! GUESTHOUSE_APP_PREVIEW=running GUESTHOUSE_APP_THEME=light GUESTHOUSE_APP_SECTION=Storage \
//!     cargo run -p guesthouse-ui --example preview
//! ```
//!
//! `GUESTHOUSE_APP_PREVIEW` names the state (`fixture/mod.rs` lists them), `GUESTHOUSE_APP_THEME` is
//! `dark`, `light`, `custom` or `system`, `GUESTHOUSE_APP_SECTION` the tab a machine's page opens on
//! (`Overview`, `Sharing` or `Remote View`, `Hardware`, `Network`, `Storage`, and the Linux app's
//! `Display`, `Devices`, `Apps`, `Advanced`), and
//! `GUESTHOUSE_APP_BACKDROP` `frosted`, `subtle` or `solid`. Whatever is pressed is printed and goes
//! nowhere; the window's own state (tabs, menus, the machine bar) changes as in the app.

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod fixture;

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn main() {
    use std::sync::Arc;

    if let Err(why) = guesthouse_ui::check_window() {
        eprintln!("The window can't open: {why}");
        std::process::exit(1);
    }
    let initial = fixture::model_from_env();
    // The sender stays alive for as long as the window: a closed channel ends the window's updates.
    #[cfg(target_os = "macos")]
    let (_keep, updates) = flume::unbounded();
    #[cfg(not(target_os = "macos"))]
    let (_keep, updates) = std::sync::mpsc::channel();
    let on_action = Arc::new(|action| eprintln!("action: {action:?}"));
    guesthouse_ui::run_window(guesthouse_ui::WindowLaunch {
        initial,
        updates,
        on_action,
        #[cfg(windows)]
        on_hwnd: None,
        #[cfg(target_os = "linux")]
        initial_window: None,
        #[cfg(target_os = "linux")]
        on_window_bounds: None,
        #[cfg(target_os = "macos")]
        on_should_close: None,
        #[cfg(target_os = "macos")]
        on_visibility: None,
        #[cfg(target_os = "macos")]
        on_backdrop: None,
    });
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn main() {
    eprintln!("The shared window runs on Windows, Linux, and macOS only.");
}
