//! Kosmodrom's monitor: how a running 3D program draws, how fast, and what it takes of the
//! machine, in a Linux and in a Windows guest alike. `model` is what is known, `feed` reads the
//! driver's record of a drawing program, `collect` makes snapshots of looks a `Backend` takes
//! (`linux`, `win` with its names in `win_names`), `gpu` reads the Mac's GPU share, `report` says
//! what the measurements mean for how a program runs, `bundle` is the diagnostics package, `page`
//! the window's Monitor page, and `overlay` the pixels published to a game's driver.
//! `hud` manages the publisher's lifetime.

pub mod bundle;
pub mod collect;
pub mod feed;
pub mod gpu;
pub mod hud;
#[cfg(unix)]
pub mod linux;
pub mod model;
#[cfg(any(windows, target_os = "linux"))]
pub mod overlay;
#[cfg(any(windows, target_os = "linux"))]
pub mod page;
pub mod report;
#[cfg(windows)]
pub mod win;
#[cfg(any(windows, test))]
mod win_gpu;
#[cfg(any(windows, test))]
mod win_names;

/// This system's way of looking at the guest.
#[cfg(unix)]
pub fn backend() -> Box<dyn collect::Backend> {
    Box::new(linux::Linux::new())
}

#[cfg(windows)]
pub fn backend() -> Box<dyn collect::Backend> {
    Box::new(win::Windows::new())
}
