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
    /// What stands in the way of `by` on Hyper-V, if anything does. Nothing is started.
    fn in_the_way(&self, by: By) -> Option<By> {
        self.begin("win", by, false).err()
    }
}

#[test]
fn a_window_counts_from_before_its_process_is_there() {
    let shown = Shown::new();
    let window = shown.begin("win", By::Window, false).unwrap();
    assert_eq!(shown.in_the_way(By::Preview), Some(By::Window));
    assert_eq!(shown.in_the_way(By::Mcp), Some(By::Window));
    assert!(shown.begin("other", By::Preview, false).is_ok(), "that is another machine's");
    // One that couldn't be started isn't there.
    drop(window);
    assert_eq!(shown.in_the_way(By::Preview), None);

    let window = shown.begin("win", By::Window, false).unwrap();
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
fn the_own_vmm_has_a_place_for_one_of_each_kind_whatever_came_first() {
    let all = [By::Window, By::Mcp, By::Preview];
    for order in [all, [By::Preview, By::Mcp, By::Window], [By::Mcp, By::Window, By::Preview]] {
        let shown = Shown::new();
        let mut viewers = order.map(|by| {
            let viewer = Viewer::new();
            shown.begin("win", by, true).unwrap().started(viewer.0.id()).unwrap();
            viewer
        });
        for by in [By::Mcp, By::Preview] {
            assert_eq!(shown.begin("win", by, true).err(), Some(by), "there is one already");
        }
        assert!(viewers.iter_mut().all(Viewer::runs), "{order:?}");
    }
}

#[test]
fn a_new_window_ends_the_one_before_it_and_no_other_viewer() {
    let shown = Shown::new();
    let mut viewers = [By::Mcp, By::Window].map(|by| {
        let viewer = Viewer::new();
        shown.begin("win", by, true).unwrap().started(viewer.0.id()).unwrap();
        viewer
    });
    let _window = shown.begin("win", By::Window, true).unwrap();
    assert_eq!(viewers.each_mut().map(Viewer::runs), [true, false]);
}

#[test]
fn on_hyper_v_a_window_ends_nothing() {
    for by in [By::Window, By::Mcp, By::Preview] {
        let shown = Shown::new();
        let mut viewer = Viewer::new();
        shown.begin("win", by, false).unwrap().started(viewer.0.id()).unwrap();
        assert!(shown.begin("win", By::Window, false).is_ok());
        assert!(viewer.runs(), "{by:?}");
    }
}

#[test]
fn a_window_that_was_still_starting_as_another_came_does_not_run() {
    let shown = Shown::new();
    let first = shown.begin("win", By::Window, true).unwrap();
    let second = shown.begin("win", By::Window, true).unwrap();
    let viewer = Viewer::new();
    assert!(first.started(viewer.0.id()).is_err());
    drop(first);
    second.started(viewer.0.id()).unwrap();
}
