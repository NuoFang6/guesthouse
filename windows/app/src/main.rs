//! Guesthouse's app on a Windows host, `guesthouse-app.exe`: a window that lists the machines and
//! starts, stops, makes, changes and deletes them, shows what each is doing, and says how to reach
//! its guest.
//!
//! The Guesthouse service runs machines as system because HCS needs it. This app runs as the
//! signed-in user, communicates with the service over its named pipe via `guesthouse-control`, and
//! renders its interface using the shared `guesthouse-ui` (`shared/ui`) GPUI crate.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod app;
#[cfg(any(windows, test))]
mod assign;
#[cfg(windows)]
mod bridge;
#[cfg(windows)]
mod console;
#[cfg(any(windows, test))]
mod hyper_v;
#[cfg(any(windows, test))]
mod log;
#[cfg(any(windows, test))]
mod pace;
#[cfg(any(windows, test))]
mod palette;
#[cfg(any(windows, test))]
mod preferences;
#[cfg(any(windows, test))]
mod remote_view;
#[cfg(windows)]
mod report;
#[cfg(any(windows, test))]
mod shell;
#[cfg(any(windows, test))]
mod specs;
#[cfg(windows)]
mod system;
#[cfg(any(windows, test))]
mod update;

#[cfg(not(windows))]
fn main() {
    eprintln!(
        "guesthouse-app is Guesthouse's app for a Windows host, and runs only there. On Linux, run guesthouse."
    );
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::thread;

    // Started again, elevated, only to give a machine its owner: see assign.rs.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(assign::HELPER) {
        std::process::exit(assign::helper(&args) as i32);
    }
    // With no console, a panic would otherwise leave nothing behind.
    std::panic::set_hook(Box::new(|info| {
        let path = system::panic_file();
        if let Some(folder) = path.parent() {
            let _ = std::fs::create_dir_all(folder);
        }
        let _ = std::fs::write(path, format!("{info}\n"));
    }));

    let start = app::Start::new();
    let (msg_tx, msg_rx) = mpsc::channel::<app::Message>();
    let (model_tx, model_rx) = mpsc::channel::<guesthouse_ui::AppModel>();
    let hwnd = Arc::new(AtomicIsize::new(0));

    let ctrl_tx = msg_tx.clone();
    let ctrl_hwnd = Arc::clone(&hwnd);
    let controller_handle = thread::Builder::new()
        .name("app-controller".into())
        .spawn(move || {
            let mut controller = app::Main::new(start, bridge::Window(ctrl_tx), ctrl_hwnd);
            if model_tx.send(app::view_model::build(&controller)).is_err() {
                return;
            }
            while let Ok(msg) = msg_rx.recv() {
                if matches!(msg, app::Message::Closed) {
                    controller.update(app::Message::Closed);
                    break;
                }
                controller.update(msg);
                let mut closed = false;
                while let Ok(queued) = msg_rx.try_recv() {
                    if matches!(queued, app::Message::Closed) {
                        controller.update(app::Message::Closed);
                        closed = true;
                        break;
                    }
                    controller.update(queued);
                }
                if closed {
                    break;
                }
                let snapshot = app::view_model::build(&controller);
                if model_tx.send(snapshot).is_err() {
                    break;
                }
            }
        })
        .expect("spawn app-controller thread");

    let initial = model_rx.recv().expect("initial UI snapshot");
    let ui_tx = msg_tx.clone();
    let hwnd_cb = Arc::clone(&hwnd);
    guesthouse_ui::run_window(guesthouse_ui::WindowLaunch {
        initial,
        updates: model_rx,
        on_action: Arc::new(move |action| {
            let _ = ui_tx.send(app::Message::Ui(action));
        }),
        on_hwnd: Some(Box::new(move |h| {
            hwnd_cb.store(h, Ordering::Relaxed);
        })),
    });

    let _ = msg_tx.send(app::Message::Closed);
    let _ = controller_handle.join();
    bridge::close_pairing_left_open();
}
