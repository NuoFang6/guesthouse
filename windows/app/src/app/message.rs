#![allow(dead_code)]

//! Application messages handled by [`super::Main::update`].

use std::net::IpAddr;
use std::path::PathBuf;

use guesthouse_control::client::Unreached;
use guesthouse_control::{Answer, Event, ShareInfo};
use guesthouse_ui::UiAction;

use super::drive_setup::DriveMessage;
use super::{Choice, FolderFor, Layout};
use crate::bridge::{Ended, Job, Seen};
use crate::console;
use crate::hyper_v::Feature;
use crate::palette;
use crate::remote_view::Ask;
use crate::report::Prepared;
use crate::update::{DownloadError, Fetched};

#[derive(Clone)]
pub enum Message {
    Hwnd(isize),
    Status(Seen),
    Answered(Job, Result<Answer, Unreached>),
    /// Events that came close together, oldest first.
    Watched(u64, Vec<Event>),
    WatchEnded(u64, Ended),
    Creating(Event),
    Created(Option<String>),
    /// A machine was chosen in the switcher, by its name, or `NEW_TAG`.
    Navigate(Option<String>),
    /// A machine was opened on its Overview.
    Open(String),
    /// Back out of the current sub-page.
    Back,
    /// A section of the machine's page was chosen, by its name in the bar.
    Section(Option<String>),
    Layout(Layout),
    Focus,
    NewMachine,
    NewMachineAs(Choice),
    OpenReport,
    ReportMachine(Option<usize>),
    ReportKind(Option<usize>),
    ReportWhat(String),
    ReportContact(String),
    ReportPrepare,
    ReportPrepared(Result<Prepared, String>),
    ReportSend,
    ReportSent(Result<String, String>),
    ReportSave,
    ReportSaved(Result<PathBuf, String>),
    ReportIssue,
    ReportStartOver,
    Start,
    Stop,
    Pause,
    Continue,
    More(Option<String>),
    DeleteAnswered(bool),
    ForceStopAnswered(bool),
    SignIn,
    RemoteDesktop,
    /// Open the guest's screen in Guesthouse's own viewer.
    Screen,
    /// Open the selected machine's console, or bring its window to the front.
    Console,
    Reconnect,
    CloseConsole,
    Consoled(u64, console::Event),
    Copy(String),
    WatchAgain,
    Name(String),
    Image(String),
    Choose(Choice),
    Drives(Result<Vec<guesthouse_control::HostDrive>, String>),
    DrivePartition(u32, u32, Option<bool>),
    Drive(DriveMessage),
    Browse,
    Picked(Option<PathBuf>),
    Memory(Option<f64>),
    Processors(Option<f64>),
    Size(Option<f64>),
    Card(Option<usize>),
    Edition(Option<usize>),
    Desktop(Option<usize>),
    User(String),
    Tpm(bool),
    Network(bool),
    ShareFolder(String),
    ShareReadOnly(Option<bool>),
    Location(String),
    MoveDefault,
    BrowseFolder(FolderFor),
    PickedFolder(FolderFor, Option<PathBuf>),
    Create,
    SetMemory(Option<f64>),
    SetProcessors(Option<f64>),
    SetCard(Option<usize>),
    SetDlss(bool),
    SaveSettings,
    BridgeAnswered(bool),
    UndoSettings,
    SetNetworkMode(Option<usize>),
    AddForward,
    RemoveForward(usize),
    SetForwardHost(usize, Option<f64>),
    SetForwardGuest(usize, Option<f64>),
    SetTpm(bool),
    SetNested(bool),
    SetNetwork(bool),
    AddShare,
    RemoveShare(usize),
    SetShareFolder(usize, String),
    SetShareReadOnly(usize, Option<bool>),
    SetSize(Option<f64>),
    Grow,
    SnapshotLabel(String),
    TakeSnapshot,
    RevertSnapshot(u64),
    DeleteSnapshot(u64),
    SnapshotAnswered(bool),
    /// The news of this number has been up for its time.
    NewsDone(u64),
    OpenSettings,
    SetLookByItself(bool),
    SetSignIn(bool),
    Look,
    LookDaily,
    Looked(u64, Fetched),
    SetWhenOut(Option<usize>),
    GetUpdate,
    CancelUpdate,
    UpdateProgress(u64, u64, Option<u64>),
    Downloaded(u64, Result<(), DownloadError>),
    Hashed(u64, Result<String, String>),
    Install,
    InstallAnswered(bool),
    Launched(u64, Result<(), String>),
    InstallerEnded(u64, i32),
    LaterUpdate,
    ReleaseNotes(String),
    Licenses,
    TurnOnFeature(Feature),
    FeatureAnswered(bool),
    FeatureNote,
    FeatureDone(Feature, Option<String>),
    MakeMine,
    MadeMine(String, Result<(), String>),
    RestartWindows,
    RestartAnswered(bool),
    OpenPalette,
    PaletteQuery(String),
    PaletteKey(palette::Key),
    PaletteRun(String),
    PaletteClosed,
    RemoteView(Ask),
    RemoteViewAnswered(u64, Ask, Result<ShareInfo, String>),
    RemoteViewSeen(u64, Result<ShareInfo, String>, Option<IpAddr>),
    RemoveDevice(String),
    RemoveAnswered(bool),
    SetAllowMcp(bool),
    /// User interaction originating from the shared GPUI view.
    Ui(UiAction),
    /// Periodic tick to reload overwriting guest preview thumbnails and refresh stale ones.
    PreviewTick,
    /// The GPUI window closed; terminates the controller loop cleanly.
    Closed,
}
