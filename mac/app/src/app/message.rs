// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Internal app event-loop messages.

use std::collections::HashMap;

use super::drivers::CachedDriverInfo;
use guesthouse_core::install::plan::Guest;
use guesthouse_core::install::state::InstallInfo;
use guesthouse_core::security::SecurityStatus;
use guesthouse_core::self_update::{InstallOutcome, InstallStep};
use guesthouse_core::telemetry::TelemetrySnapshot;
use guesthouse_ui::UiAction;

use crate::agent::AgentEvent;
use crate::app::updates::UpdateOffer;
use crate::args::SecondLaunchAsk;

/// Every event handled sequentially on the `App` main thread.
pub enum AppMsg {
    Ui(UiAction),
    Agent(AgentEvent),
    SecondLaunch(SecondLaunchAsk),
    MenuBar {
        kind: String,
        id: String,
    },
    WindowVisible(bool),
    Programs(String, Result<Vec<guesthouse_window_cells_core::App>, String>),
    Tick,
    Telemetry(TelemetrySnapshot),
    DriverInfo(HashMap<String, CachedDriverInfo>),
    DriverChecked(Vec<(Guest, Result<String, String>)>),
    SecurityInfo(HashMap<String, SecurityStatus>),
    Thumbnails(Vec<(String, Vec<u8>)>),
    UpdateChecked(Result<Option<UpdateOffer>, String>),
    /// The update being installed began a step, or downloaded more.
    UpdateStep(InstallStep),
    UpdateInstalled(Result<InstallOutcome, String>),
    /// A screen window ended by itself.
    ScreenClosed(super::crash::ScreenClosed),
    QuitAfterFired,
    /// Work run off the loop thread finished, or the window was asked to close meanwhile.
    Work(crate::actions::work::Msg),
    ReportMade(Result<crate::actions::dialogs::SavedReport, String>),
    WindowsProgress(guesthouse_core::install::windows::get::Progress),
    JobFinished {
        label: String,
        machine: Option<String>,
        install_info: Option<Box<InstallInfo>>,
        result: Result<Option<String>, String>,
    },
}
