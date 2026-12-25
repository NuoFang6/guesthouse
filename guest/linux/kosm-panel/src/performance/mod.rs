//! The Performance page: which graphics APIs work in this guest, what it runs on, and how fast it
//! draws. `model` is what the page knows, `support` asks the installed drivers in a process of its
//! own, `system` names the Mac's chip and the guest, `gravitymark` and `times` start an installed
//! copy of the benchmark and read what it wrote, `queue` steps through a "Run all" sequence,
//! `results` keeps this account's results, `reference` holds the results that come with the
//! program, `format`, `chart` and `share` compute texts, comparison bars, driver history and
//! clipboard summaries without GPUI, `cards` renders the page's cards, and `page` is the view both
//! windows show.

#[cfg(any(windows, target_os = "linux"))]
mod cards;
#[cfg(any(windows, target_os = "linux"))]
mod cards_comparison;
pub mod chart;
pub mod format;
pub mod gravitymark;
pub mod model;
#[cfg(any(windows, target_os = "linux"))]
pub mod page;
mod page_state;
pub mod queue;
pub mod reference;
pub mod results;
pub mod share;
#[cfg(any(windows, target_os = "linux", test))]
pub mod support;
#[cfg(any(windows, target_os = "linux", test))]
pub mod system;
mod times;
