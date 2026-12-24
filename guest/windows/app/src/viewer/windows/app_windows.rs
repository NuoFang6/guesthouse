//! App windows (app-windows.ps1 and the C# it compiled): runs in the user's session, as only a program
//! there sees that session's windows, and gives the host the app windows of this machine, one at a time.
//!
//! One topmost, click-through window (the overlay) covers the screen. Every app window has a cell in
//! it, filled with a live DWM thumbnail at 1:1, and the host crops the cells out of the screen's
//! picture. The real window is moved so that its frame sits exactly under its cell ("parked"), so a
//! click at a point of a cell is a click at the same point of the real window. A thumbnail is still
//! what is shown, because a popup of one window can lie over a neighbour's real window.
//!
//! The host talks to it on TCP port 8769: first each end shows the other it has the key its start gave it
//! (as `helper-link.ps1` says, with the proof of [`crate::viewer`]), and then one JSON object a line both
//! ways. The messages are described in the app's notes on app windows. Everything that touches a window
//! runs on the UI thread. The threads that read and write the socket only hand it work.
//!
//! The parts are as the C# was split, by job: form (the overlay and its events), state, scan, place
//! (with cure and work), popups, link (messages, connection and requests), display and apps, with
//! what C#'s library did for it in json, xml, picture and com. It ends, with the port unheard, if it
//! cannot listen, so the next start can try again.

mod apps;
mod com;
mod cure;
mod display;
mod form;
mod json;
mod link;
mod native;
mod picture;
mod place;
mod popups;
mod scan;
pub(super) mod serial;
mod state;
#[cfg(test)]
mod tests;
mod wheel;
mod work;
mod xml;

pub fn run() -> i32 {
    let Some(key) = super::read_key() else { return 1 };
    form::run(key, None)
}
