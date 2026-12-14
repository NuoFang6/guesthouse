// SPDX-License-Identifier: GPL-2.0-or-later
//! Entry point for `Guesthouse` on macOS: parses launch flags, enforces single instance,
//! runs the sequential `App` event loop, and drives the shared GPUI window.

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("Guesthouse (mac/app) runs on macOS only.");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
fn main() {
    mac_main::run();
}

#[cfg(target_os = "macos")]
mod mac_main {
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, mpsc};
    use std::thread;

    use guesthouse_app_mac::app::App;
    use guesthouse_app_mac::app::message::AppMsg;
    use guesthouse_app_mac::args::LaunchOptions;
    use guesthouse_app_mac::instance;
    use guesthouse_app_mac::shell::native::NativeShell;
    use guesthouse_app_mac::shell::prefs::{Prefs, QuitBehavior};
    use guesthouse_app_mac::shell::{QuitChoice, Shell};
    use guesthouse_core::store;
    use guesthouse_ui::{UiAction, WindowLaunch, run_window};

    pub(super) fn run() {
        let raw_args: Vec<String> = std::env::args().skip(1).collect();
        let refs: Vec<&str> = raw_args.iter().map(String::as_str).collect();
        let opts = match LaunchOptions::parse_from(refs) {
            Ok(o) => o,
            Err(err) => {
                eprintln!("error: {err}\n{}", LaunchOptions::usage());
                std::process::exit(2);
            }
        };
        if opts.show_help {
            println!("{}", LaunchOptions::usage());
            return;
        }

        if opts.unregister_agent {
            let shell = NativeShell;
            match shell.unregister_launch_agent() {
                Ok(()) => println!("LaunchAgent unregistered."),
                Err(err) => {
                    eprintln!("unregister failed: {err}");
                    std::process::exit(1);
                }
            }
            return;
        }

        if let Some(dir) = &opts.support_dir {
            unsafe { std::env::set_var("GUESTHOUSE_SUPPORT_DIR", dir) };
        }
        let custom_support_dir = std::env::var_os("GUESTHOUSE_SUPPORT_DIR").is_some();
        let Some(support_dir) = store::support_folder() else {
            eprintln!("error: cannot locate support folder");
            std::process::exit(1);
        };

        let ask = opts.second_launch_ask();
        match instance::try_forward(&support_dir, &ask) {
            Ok(true) => return,
            Ok(false) => {}
            Err(err) => eprintln!("warning: single-instance handoff failed: {err}"),
        }

        if let Err(err) = guesthouse_ui::check_window() {
            eprintln!("error: window system unavailable: {err}");
            std::process::exit(1);
        }

        let (msg_tx, msg_rx) = mpsc::channel::<AppMsg>();
        let _instance_guard = match instance::claim(&support_dir, {
            let tx = mpsc::channel::<guesthouse_app_mac::args::SecondLaunchAsk>();
            let forward_tx = msg_tx.clone();
            thread::Builder::new()
                .name("instance-forwarder".into())
                .spawn(move || {
                    while let Ok(a) = tx.1.recv() {
                        let _ = forward_tx.send(AppMsg::SecondLaunch(a));
                    }
                })
                .ok();
            tx.0
        }) {
            Ok(g) => Some(g),
            Err(err) => {
                eprintln!("warning: could not claim single-instance socket: {err}");
                None
            }
        };

        let shell: Arc<dyn Shell> = Arc::new(NativeShell);
        let running_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let app = App::new(
            &opts,
            support_dir.clone(),
            custom_support_dir,
            shell.clone(),
            msg_tx.clone(),
            running_count.clone(),
        );
        let working = app.areas.work.holding();
        let initial = app.build_model();
        let closing = app.closing.clone();
        let (ui_tx, ui_rx) = flume::unbounded();
        let quit_after = opts.quit_after_secs;

        let loop_handle = thread::Builder::new()
            .name("app-event-loop".into())
            .spawn(move || {
                app.run_event_loop(msg_rx, ui_tx, quit_after);
            })
            .expect("spawn app-event-loop");

        let tx_actions = msg_tx.clone();
        let on_action = Arc::new(move |action: UiAction| {
            let _ = tx_actions.send(AppMsg::Ui(action));
        });

        let close_shell = shell.clone();
        let close_dir = support_dir.clone();
        let close_tx = msg_tx.clone();
        let on_should_close = Arc::new(move || {
            // A copy or a snapshot cut short leaves half of it behind: the loop says what waits.
            if working.load(Ordering::Relaxed) > 0 && !closing.load(Ordering::Relaxed) {
                let _ = close_tx.send(AppMsg::Work(guesthouse_app_mac::actions::work::Msg::CloseHeld));
                return false;
            }
            let busy = running_count.load(Ordering::Relaxed);
            if busy == 0 || closing.load(Ordering::Relaxed) {
                return true;
            }
            let mut prefs = Prefs::load(&close_dir, close_shell.as_ref(), custom_support_dir);
            match prefs.quit_behavior {
                QuitBehavior::KeepRunning => true,
                QuitBehavior::ShutDownAll => {
                    let _ = close_tx.send(AppMsg::Ui(UiAction::CloseWindow));
                    true
                }
                QuitBehavior::Ask => match close_shell.quit_confirm(busy) {
                    QuitChoice::Cancel => false,
                    QuitChoice::KeepRunning { remember } => {
                        if remember {
                            prefs.quit_behavior = QuitBehavior::KeepRunning;
                            prefs.save(&close_dir, close_shell.as_ref(), custom_support_dir);
                        }
                        true
                    }
                    QuitChoice::ShutDownAll { remember } => {
                        if remember {
                            prefs.quit_behavior = QuitBehavior::ShutDownAll;
                            prefs.save(&close_dir, close_shell.as_ref(), custom_support_dir);
                        }
                        let _ = close_tx.send(AppMsg::Ui(UiAction::CloseWindow));
                        true
                    }
                },
            }
        });

        let blur_shell = shell.clone();
        let on_backdrop = Arc::new(move |mode: guesthouse_ui::BackdropMode| {
            use guesthouse_ui::BackdropMode;
            let radius = match mode {
                BackdropMode::FrostedGlass => 52,
                BackdropMode::Subtle => 18,
                BackdropMode::Solid => 0,
            };
            blur_shell.set_window_blur(radius);
        });

        let visibility_tx = msg_tx.clone();
        run_window(WindowLaunch {
            initial,
            updates: ui_rx,
            on_action,
            on_should_close: Some(on_should_close),
            on_visibility: Some(Arc::new(move |visible| {
                let _ = visibility_tx.send(AppMsg::WindowVisible(visible));
            })),
            on_backdrop: Some(on_backdrop),
        });

        drop(msg_tx);
        let _ = loop_handle.join();
    }
}
