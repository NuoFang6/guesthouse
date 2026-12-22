//! The app's life around its window: what it does as it starts and ends, the window opened and
//! closed, a second start, the tray, and the timer.

use super::{App, MainAsk, Message, refresh};
use crate::instance::Asked;
use crate::shell::notify::Notifier;
use crate::shell::prefs;
use crate::shell::sleep::SleepGuard;
use crate::shell::tray::{Tray, TrayAsk};
use guesthouse_app_core::display::SCREEN_HDR_PREF;
use guesthouse_app_core::screen::app_request::AppRequest;
use guesthouse_app_core::{library, machine, remote_view, screen};
use guesthouse_ui::TabId;
use serde_json::json;
use std::sync::mpsc::Sender;

/// How long after a login started the app its machines start, so what's already running is known.
const LOGIN_START_AFTER_TICKS: u32 = 3;

impl App {
    /// What the app does as it starts: read the store, ask about HDR and updates, put up the icon,
    /// and open the window unless a login started it and the icon is there to call it by.
    pub fn start(&mut self) {
        crate::actions::dialogs::started(self);
        if self.look_only {
            self.jobs.spawn("read the store", |context| {
                let (machines, errors) = machine::load_all(context);
                Message::Loaded(machines, errors)
            });
            self.check_for_updates(false);
            self.present();
            return;
        }
        self.jobs.spawn("read the store", |context| {
            let problem = library::import_existing(context).err();
            // A copy or an import cut short, as by a power cut, left a hidden folder its size.
            guesthouse_app_core::duplicate::sweep_abandoned(context);
            let (machines, mut errors) = machine::load_all(context);
            errors.extend(problem.map(|failure| failure.0));
            Message::Loaded(machines, errors)
        });
        self.note_screen_hdr();
        self.check_for_updates(false);
        // Pairing an earlier run left open is closed, and what it held given back.
        self.jobs.spawn("close pairing left open", |context| {
            remote_view::launched(context);
            Message::Done(Ok(()))
        });
        self.sleep_guard = Some(SleepGuard::start(self.context.clone()));
        if prefs::wants_tray(&self.prefs()) {
            self.put_up_tray();
        }
        if !(self.at_login && self.tray.is_some()) {
            self.present();
        }
    }

    /// Asks a screen process whether this PC's screen shows HDR, and leaves the answer for the next
    /// task and the Display settings. A screen that is open says so itself as it changes.
    pub fn note_screen_hdr(&mut self) {
        self.jobs.spawn("probe hdr", |context| {
            let answer = screen::probe_hdr(context);
            // The same answer again is not written again: only a change touches the preferences.
            let known = guesthouse_app_core::settings::read_prefs(context);
            if known.get(SCREEN_HDR_PREF).and_then(|said| said.as_str()) == Some(answer.word()) {
                return Message::Done(Ok(()));
            }
            let fields = json!({ SCREEN_HDR_PREF: answer.word() });
            let saved = match fields {
                serde_json::Value::Object(fields) => {
                    guesthouse_app_core::settings::write_prefs(context, fields)
                }
                _ => Ok(()),
            };
            Message::Done(saved.map_err(|failure| failure.0))
        });
    }

    /// The notifier and the tray hear from threads of their own; they answer here.
    pub fn connect_shell(&mut self, inbox: Sender<Message>) {
        let clicked = inbox.clone();
        self.notifier = Some(Notifier::start(move || {
            let _ = clicked.send(Message::NotificationClicked);
        }));
        self.tray_inbox = Some(inbox);
    }

    pub(crate) fn put_up_tray(&mut self) {
        let Some(inbox) = self.tray_inbox.clone() else { return };
        let icons = self.context.paths.runtime.join("icons");
        if let Err(error) = crate::shell::write_icons(&icons) {
            self.problem(format!("The tray's icon could not be written: {error}"));
        }
        self.tray = Tray::start(icons, self.at_login, move |ask| {
            let _ = inbox.send(Message::Tray(ask));
        });
    }

    /// The app's last acts: the icon taken down, pairing closed, on-close actions started.
    pub fn stop(&mut self) {
        if let Some(guard) = self.sleep_guard.take() {
            guard.stop();
        }
        if let Some(tray) = self.tray.take() {
            tray.stop();
        }
        if !self.look_only {
            for entry in &self.machines {
                guesthouse_app_core::pause::apply_on_close(&self.context, &entry.machine);
            }
            remote_view::quitting(&self.context);
        }
    }

    /// Brings the window up: a new one if none is open. One that is open stays as it is and is asked
    /// forward (`AppModel::attention`). Nothing here closes a window or ends the app.
    pub fn present(&mut self) {
        self.present_with(None);
    }

    /// As `present`, with the desktop's token for a window to take the focus with, as a second start
    /// was given it. On Wayland only such a token brings the open window forward: without one, KWin
    /// and GNOME mark it as wanting attention and leave it where it is, behind what is in front.
    pub fn present_with(&mut self, token: Option<String>) {
        self.window.attention_token = token;
        if self.window.open {
            self.window.attention += 1;
        } else if !self.window.asked {
            self.window.asked = true;
            self.tell_main(MainAsk::Open);
        }
    }

    /// Ends the app. The machines run on.
    pub fn quit(&mut self) {
        self.quitting = true;
        if self.window.open {
            self.window.closing = true;
        } else {
            self.done = true;
            self.tell_main(MainAsk::Quit);
        }
    }

    pub(super) fn window_opened(&mut self) {
        let attention = self.window.attention;
        let attention_token = self.window.attention_token.take();
        self.window = super::WindowState { open: true, attention, attention_token, ..Default::default() };
    }

    /// The window is gone, by its close button or Quit: the app ends unless the tray keeps it.
    pub(super) fn window_closed(&mut self) {
        let attention = self.window.attention;
        self.window = super::WindowState { attention, ..Default::default() };
        self.more_menu_open = false;
        self.drop_unfinished_colors();
        if self.quitting || self.tray.is_none() {
            self.done = true;
            self.tell_main(MainAsk::Quit);
        }
    }

    pub(super) fn asked(&mut self, asked: Asked) {
        self.present_with(asked.token);
        match asked.request {
            AppRequest::Window => {}
            AppRequest::Settings(id) => {
                if self.entry(&id).is_some() {
                    self.show_machine();
                    self.palette = None;
                    self.selected = Some(id);
                    self.tab = TabId::Display;
                }
            }
            AppRequest::Report => {
                self.palette = None;
                crate::actions::dialogs::report_asked(self);
            }
        }
    }

    pub(super) fn tray_asked(&mut self, ask: TrayAsk) {
        match ask {
            TrayAsk::Show => self.present(),
            TrayAsk::Quit => self.quit(),
        }
    }

    pub(super) fn tick(&mut self) {
        if let Some(toast) = self.toast.as_mut() {
            toast.ticks_left = toast.ticks_left.saturating_sub(1);
            if toast.ticks_left == 0 {
                self.toast = None;
            }
        }
        crate::actions::network::tick(self);
        if self.loaded && !self.watch.reading {
            self.look();
        }
        // What an area's rows read from files, for the machine shown.
        crate::actions::display::tick(self);
        crate::actions::devices::tick(self);
        if self.at_login
            && !self.login_started
            && self.watch.looked
            && self.watch.ticks >= LOGIN_START_AFTER_TICKS
        {
            self.login_started = true;
            self.start_machines_for_login();
        }
    }

    /// Starts a look at the machines on a job's thread.
    pub fn look(&mut self) {
        let watch = &mut self.watch;
        watch.reading = true;
        watch.ticks += 1;
        watch.writes_at_look = self.writes;
        let asked = refresh::Asked {
            machines: self.machines.iter().map(|entry| entry.machine.clone()).collect(),
            running_before: watch.running_before.clone(),
            checked: watch.ticks.is_multiple_of(refresh::CHECK_TICKS),
            pictures_before: self
                .machines
                .iter()
                .filter_map(|entry| Some((entry.machine.id.clone(), entry.picture.as_ref()?.0)))
                .collect(),
            writes_at_look: self.writes,
            tidy: !self.look_only,
        };
        self.jobs.spawn("look", move |context| Message::Looked(Box::new(refresh::look(context, asked))));
    }

    /// Sends a notification, unless the window is up or they're turned off. The GTK app also sent
    /// none while its window was in front; GPUI doesn't tell the app that, so here an open window
    /// counts as in front.
    pub fn notify(&self, about: &str, title: &str, body: &str) {
        if self.window.open || !prefs::wants_notifications(&self.prefs()) {
            return;
        }
        if let Some(notifier) = &self.notifier {
            notifier.send(about, title, body);
        }
    }
}
