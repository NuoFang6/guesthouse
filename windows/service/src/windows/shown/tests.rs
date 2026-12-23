//! Windows' own `ping.exe` stands in for a viewer.

use super::*;
use std::process::{Child, Command, Stdio};

struct Viewer(Child);

impl Viewer {
    fn new() -> Self {
        let mut ping = Command::new("ping");
        ping.args(["-n", "600", "127.0.0.1"]).stdin(Stdio::null()).stdout(Stdio::null());
        Self(ping.spawn().unwrap())
    }

    fn runs(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Shown {
    /// What stands in the way of `by`, if anything does. Nothing is started.
    fn in_the_way(&self, by: By) -> Option<By> {
        self.begin("win", by, false).err()
    }
}

#[test]
fn a_window_counts_from_before_its_process_is_there() {
    let shown = Shown::new();
    let window = shown.begin("win", By::Window, true).unwrap();
    assert_eq!(shown.in_the_way(By::Preview), Some(By::Window));
    assert_eq!(shown.in_the_way(By::Mcp), Some(By::Window));
    assert!(shown.begin("other", By::Preview, true).is_ok(), "that is another machine's");
    // One that couldn't be started isn't there.
    drop(window);
    assert_eq!(shown.in_the_way(By::Preview), None);

    let window = shown.begin("win", By::Window, true).unwrap();
    let mut viewer = Viewer::new();
    window.started(viewer.0.id()).unwrap();
    drop(window);
    assert_eq!(shown.in_the_way(By::Preview), Some(By::Window));
    assert!(viewer.runs());
    viewer.0.kill().unwrap();
    viewer.0.wait().unwrap();
    assert_eq!(shown.in_the_way(By::Preview), None);
}

#[test]
fn previews_and_mcp_clients_make_way_where_the_screen_is_in_one_place() {
    for by in [By::Preview, By::Mcp] {
        for alone in [true, false] {
            let shown = Shown::new();
            let first = shown.begin("win", by, alone).unwrap();
            let mut viewer = Viewer::new();
            first.started(viewer.0.id()).unwrap();
            assert_eq!(shown.in_the_way(by), Some(by), "there is one already");
            let window = shown.begin("win", By::Window, alone).unwrap();
            assert_eq!(viewer.runs(), !alone, "{by:?}");
            // A second window is the same person's, who asked for it.
            assert!(shown.begin("win", By::Window, alone).is_ok());
            drop(window);
        }
    }
}

#[test]
fn a_preview_that_was_still_starting_as_a_window_came_does_not_run() {
    let shown = Shown::new();
    let preview = shown.begin("win", By::Preview, true).unwrap();
    let window = shown.begin("win", By::Window, true).unwrap();
    let viewer = Viewer::new();
    assert!(preview.started(viewer.0.id()).is_err());
    drop(preview);
    window.started(viewer.0.id()).unwrap();
}

#[test]
fn an_mcp_client_ends_a_preview_and_not_a_window() {
    let shown = Shown::new();
    let preview = shown.begin("win", By::Preview, true).unwrap();
    let mut viewer = Viewer::new();
    preview.started(viewer.0.id()).unwrap();
    let client = shown.begin("win", By::Mcp, true).unwrap();
    assert!(!viewer.runs());
    assert_eq!(shown.in_the_way(By::Preview), Some(By::Mcp));
    drop(client);
}
