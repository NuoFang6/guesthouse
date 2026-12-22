//! The focus for a program the user has just opened. A desktop gives it to a window that comes up with
//! the token of the click it came from (`xdg_activation_v1`), and holds others back. The click is on
//! an entry that starts `guesthouse --app`, another process, which leaves its token here for the
//! viewer that shows the window: the program's next new window, or the one it brings to the front in
//! Windows when it runs already.

use super::hub::AppWindowsHub;
use guesthouse_app_core::app_windows::rest;
use guesthouse_app_core::context::Context;
use guesthouse_daemon::slot::Slot;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

/// The variables a desktop gives a program it starts, the Wayland one first.
const VARIABLES: [&str; 2] = ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"];
const TOKEN_FILE: &str = "app-activation-token";
/// How long after the opening a window still counts as what was opened. A desktop's token is good for
/// about as long, and a program can take its time.
const GOOD_FOR: Duration = Duration::from_secs(20);
/// Longer than any token a desktop makes.
const MOST_BYTES: usize = 512;

/// The token this process was started with. It is taken out of the environment, so that nothing this
/// process starts uses it again.
pub fn own_token() -> Option<String> {
    let token = VARIABLES.iter().find_map(|name| std::env::var(name).ok()).filter(|token| usable(token));
    for name in VARIABLES {
        // SAFETY: called first thing, before this process has another thread.
        unsafe { std::env::remove_var(name) };
    }
    token
}

fn usable(token: &str) -> bool {
    !token.is_empty() && token.len() <= MOST_BYTES && !token.contains(['\0', '\n'])
}

fn file(context: &Context, slot: Slot) -> PathBuf {
    context.notes_folder(Some(slot)).join(TOKEN_FILE)
}

/// Leaves the token for the viewer of the machine in this slot.
pub fn leave(context: &Context, slot: Slot, token: &str) {
    let _ = fs::write(file(context, slot), token);
}

/// Takes the token that was left, if it is still good.
fn take(context: &Context, slot: Slot) -> Option<String> {
    let path = file(context, slot);
    let token = fs::read_to_string(&path).ok()?;
    let _ = fs::remove_file(&path);
    let fresh = rest::since_opening(context, slot).is_some_and(|since| since <= GOOD_FOR);
    (fresh && usable(&token)).then_some(token)
}

impl AppWindowsHub {
    /// A window has just come up, or was brought to the front in the guest: if a program was opened a
    /// moment ago this is its window, and gets the focus the click was for.
    pub(super) fn activate_opened(&mut self, sid: u32) {
        let Some(manager) = &self.activation else { return };
        let Some(view) = self.views.get(&sid).filter(|view| view.committed && view.is_window()) else {
            return;
        };
        if let Some(token) = take(&self.context, self.run_slot) {
            manager.activate(token, &view.surface);
            self.log(&format!("app windows: {} has the focus the click was for", view.cell_id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use guesthouse_app_core::slots;

    #[test]
    fn a_token_is_one_line_of_a_sane_length() {
        assert!(usable("gnome-shell/Paint/1234-5-host_TIME99"));
        assert!(!usable("") && !usable("a\nb") && !usable(&"x".repeat(MOST_BYTES + 1)));
        let _ = slots::first();
    }
}
