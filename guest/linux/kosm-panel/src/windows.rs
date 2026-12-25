//! Kosmodrom inside a Windows guest. Read the actual Plug and Play device, driver and
//! video mode, then hand display changes to the Settings pages that own those choices.

use crate::monitor::page::Monitor;
use crate::performance::page::Performance;
use crate::tabs;
use crate::window::{FirstPage, TITLE, palette};
use gpui::{
    AnyElement, AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, Window, div, px,
};
use guesthouse_ui::components::pill_badge;
use guesthouse_ui::setup::{self, NoticeKind, button, card, notice_banner, plain_row};
use guesthouse_ui::{BackdropMode, Palette};
use serde::Deserialize;
use std::ffi::OsString;
use std::os::windows::{ffi::OsStringExt, process::CommandExt};
use std::path::PathBuf;
use std::process::Command;
use std::ptr::{null, null_mut};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

// The PCI function accepted by ruxnwddm-full.inf. Match the physical device even
// when its miniport is missing, disabled, or Windows has assigned it a basic driver.
const DEVICE_QUERY: &str = r#"
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
$ErrorActionPreference = 'Stop'
try {
    $devices = Get-CimInstance Win32_PnPEntity -Filter "Present = TRUE" -OperationTimeoutSec 10 |
        Where-Object { $_.PNPDeviceID -match '^PCI\\VEN_1AF4&DEV_10F1(&|\\)' }
    $video = @(Get-CimInstance Win32_VideoController -OperationTimeoutSec 10)
    $found = @(foreach ($dev in $devices) {
        $mode = $video | Where-Object { $_.PNPDeviceID -eq $dev.PNPDeviceID } | Select-Object -First 1
        [pscustomobject]@{
            name = $dev.Name; service = $dev.Service; problem = $dev.ConfigManagerErrorCode
            driver = $mode.DriverVersion; width = $mode.CurrentHorizontalResolution
            height = $mode.CurrentVerticalResolution; hz = $mode.CurrentRefreshRate
        }
    })
    ConvertTo-Json -InputObject $found -Compress
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
}
"#;

#[derive(Deserialize)]
struct Adapter {
    name: Option<String>,
    service: Option<String>,
    problem: Option<u32>,
    driver: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    hz: Option<u32>,
}

impl Adapter {
    fn card(&self, p: &Palette) -> AnyElement {
        let service = self.service.as_deref().filter(|service| !service.is_empty());
        let (state, fg, bg) = match self.problem {
            Some(code @ 1..) => (format!("Device error {code}"), p.red, p.red_bg),
            Some(0) if service.is_some_and(|s| s.eq_ignore_ascii_case("ruxnwddm")) => {
                ("Ready".into(), p.green, p.green_bg)
            }
            Some(0) => ("Kosmodrom driver inactive".into(), p.amber, p.amber_bg),
            None => ("Status unavailable".into(), p.subtext, p.surface1),
        };
        let mode = match (self.width, self.height) {
            (Some(w @ 1..), Some(h @ 1..)) => match self.hz {
                Some(hz @ 2..) => format!("{w} × {h} at {hz} Hz"),
                _ => format!("{w} × {h}"),
            },
            _ => "No current mode reported".to_owned(),
        };
        let driver = match (service, self.driver.as_deref()) {
            (Some(service), Some(version)) => format!("{service} · {version}"),
            (Some(service), None) => service.into(),
            (None, _) => "No driver service reported".into(),
        };
        card(
            vec![
                plain_row(
                    self.name.as_deref().unwrap_or("Graphics adapter"),
                    None,
                    Some(pill_badge(&state, fg, bg, true).into_any_element()),
                    p,
                ),
                plain_row("Installed driver", Some(&driver), None, p),
                plain_row("Display mode", Some(&mode), None, p),
            ],
            p,
        )
    }
}

fn probe() -> Result<Vec<Adapter>, String> {
    let mut system = [0u16; 260];
    // GetSystemDirectoryW writes at most the supplied length and returns the length without NUL.
    let len = unsafe { GetSystemDirectoryW(system.as_mut_ptr(), system.len() as u32) } as usize;
    if len == 0 || len >= system.len() {
        return Err("Could not locate the Windows system directory.".into());
    }
    let exe =
        PathBuf::from(OsString::from_wide(&system[..len])).join(r"WindowsPowerShell\v1.0\powershell.exe");
    let out = Command::new(exe)
        .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", DEVICE_QUERY])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()
        .map_err(|why| format!("Could not start the Windows device query: {why}"))?;
    if !out.status.success() {
        let details = String::from_utf8_lossy(&out.stderr);
        return Err(format!("Windows device query failed ({}). {}", out.status, details.trim()));
    }
    serde_json::from_slice(&out.stdout)
        .map_err(|why| format!("Could not read the Windows device list: {why}"))
}

/// The window's pages.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Graphics,
    Performance,
    Monitor,
}

impl Tab {
    const ALL: [Tab; 3] = [Tab::Graphics, Tab::Performance, Tab::Monitor];

    fn label(self) -> &'static str {
        match self {
            Tab::Graphics => "Graphics",
            Tab::Performance => "Performance",
            Tab::Monitor => "Monitor",
        }
    }
}

pub struct Panel {
    backdrop: BackdropMode,
    tab: Tab,
    /// The Performance page, a view of its own.
    performance: Entity<Performance>,
    /// The Monitor page, a view of its own.
    monitor: Entity<Monitor>,
    devices: Option<Result<Vec<Adapter>, String>>,
    refreshing: bool,
    launch_error: Option<String>,
}

impl Panel {
    /// The window's view, opening on the page asked for on the command line.
    pub fn new(backdrop: BackdropMode, first: FirstPage, cx: &mut Context<Self>) -> Self {
        let performance = cx.new(|cx| Performance::new(backdrop, cx));
        cx.observe(&performance, |_, _, cx| cx.notify()).detach();
        let monitor = cx.new(|cx| Monitor::new(backdrop, cx));
        let tab = match first {
            FirstPage::Default => Tab::Graphics,
            FirstPage::Performance => Tab::Performance,
            FirstPage::Monitor => Tab::Monitor,
        };
        performance.update(cx, |perf, cx| perf.set_visible(tab == Tab::Performance, cx));
        monitor.update(cx, |monitor, cx| monitor.set_visible(tab == Tab::Monitor, cx));
        let mut panel = Self {
            backdrop,
            tab,
            performance,
            monitor,
            devices: None,
            refreshing: false,
            launch_error: None,
        };
        panel.refresh_devices(cx);
        panel
    }

    fn show(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.performance.update(cx, |perf, cx| perf.set_visible(tab == Tab::Performance, cx));
        self.monitor.update(cx, |monitor, cx| monitor.set_visible(tab == Tab::Monitor, cx));
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.tab == Tab::Performance {
            if !self.performance.read(cx).can_refresh() {
                return;
            }
            self.performance.update(cx, |perf, cx| perf.refresh(cx));
            return;
        }
        if self.tab == Tab::Monitor {
            self.monitor.update(cx, |monitor, cx| monitor.look_at_driver(cx));
        }
        self.refresh_devices(cx);
    }

    fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        if self.refreshing {
            return;
        }
        self.refreshing = true;
        self.launch_error = None;
        cx.spawn(async move |this, cx| {
            let devices = cx.background_executor().spawn(async { probe() }).await;
            let _ = this.update(cx, |panel, cx| {
                panel.devices = Some(devices);
                panel.refreshing = false;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Stops any benchmark running on the Performance page before the window closes.
    pub fn stop_benchmark(&mut self, cx: &mut Context<Self>) {
        self.performance.update(cx, |perf, _| perf.stop_run_now());
    }

    fn open_settings(&mut self, uri: &'static str, cx: &mut Context<Self>) {
        let uri: Vec<u16> = uri.encode_utf16().chain([0]).collect();
        // The shell resolves the system Settings URI. A return value <= 32 reports launch failure.
        let result = unsafe { ShellExecuteW(null_mut(), null(), uri.as_ptr(), null(), null(), SW_SHOWNORMAL) }
            as isize;
        self.launch_error =
            (result <= 32).then(|| format!("Windows could not open Settings (shell error {result})."));
        cx.notify();
    }
}

impl Panel {
    /// The Graphics page: the adapter as Windows has it, and the ways into Windows Settings.
    fn graphics(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut parts = vec![setup::heading("Graphics adapter", "Device and driver status from Windows.", p)];
        match &self.devices {
            None => parts.push(setup::caption("Reading the guest’s graphics devices…", p)),
            Some(Err(why)) => {
                parts.push(notice_banner(NoticeKind::Error, Some("Device query failed"), why, p))
            }
            Some(Ok(devices)) if devices.is_empty() => parts.push(notice_banner(
                NoticeKind::Warning,
                Some("No Kosmodrom adapter found"),
                "Check the graphics device selected for this Windows guest in Guesthouse on the Mac.",
                p,
            )),
            Some(Ok(devices)) => parts.extend(devices.iter().map(|device| device.card(p))),
        }
        let settings = [
            (
                "Display",
                "Resolution, scaling and HDR where supported.",
                "display-settings",
                "ms-settings:display",
            ),
            (
                "Graphics",
                "Windows graphics preferences for individual apps.",
                "graphics-settings",
                "ms-settings:display-advancedgraphics",
            ),
        ];
        parts.push(card(
            settings
                .into_iter()
                .map(|(name, detail, id, uri)| {
                    plain_row(
                        name,
                        Some(detail),
                        Some(button(
                            id,
                            "Open settings",
                            false,
                            true,
                            p,
                            cx.listener(move |panel, _, _, cx| panel.open_settings(uri, cx)),
                        )),
                        p,
                    )
                })
                .collect(),
            p,
        ));
        if let Some(why) = &self.launch_error {
            parts.push(notice_banner(NoticeKind::Error, None, why, p));
        }
        parts
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(self.backdrop, window);
        let names = Tab::ALL.map(|tab| (tab.label(), self.tab == tab));
        let strip = tabs::strip("Kosmodrom pages", &names, &p, |at| {
            let tab = Tab::ALL[at];
            cx.listener(move |panel, _, _, cx| panel.show(tab, cx))
        });
        let header = div().flex_shrink_0().child(setup::titlebar(TITLE, &p)).child(strip);
        let parts = match self.tab {
            Tab::Graphics => self.graphics(&p, cx),
            Tab::Performance => vec![self.performance.clone().into_any_element()],
            Tab::Monitor => vec![self.monitor.clone().into_any_element()],
        };
        let body = div().flex_shrink_0().flex().flex_col().gap(px(14.0)).children(parts);
        let (refresh_label, refresh_enabled) = if self.tab == Tab::Performance {
            ("Look again", self.performance.read(cx).can_refresh())
        } else {
            (if self.refreshing { "Reading…" } else { "Look again" }, !self.refreshing)
        };
        let refresh = button(
            "refresh-devices",
            refresh_label,
            false,
            refresh_enabled,
            &p,
            cx.listener(|panel, _, _, cx| panel.refresh(cx)),
        );
        setup::page(header, vec![body.into_any_element()], vec![refresh], &p)
    }
}

/// The Kosmodrom adapter's driver for the Monitor page, from the same device query as the cards:
/// its service and version ("ruxnwddm 0.3.242.0"), its state in the cards' words, and whether that
/// state is the ready one. Waits for PowerShell, so it is asked seldom and off the window's thread.
pub(crate) fn driver_summary() -> (Option<String>, String, bool) {
    let adapters = match probe() {
        Ok(adapters) => adapters,
        Err(_) => return (None, "Device query failed".into(), false),
    };
    let service = |a: &Adapter| a.service.clone().filter(|service| !service.is_empty());
    let ready =
        |a: &Adapter| a.problem == Some(0) && service(a).is_some_and(|s| s.eq_ignore_ascii_case("ruxnwddm"));
    let Some(adapter) = adapters.iter().find(|a| ready(a)).or(adapters.first()) else {
        return (None, "No Kosmodrom adapter found".into(), false);
    };
    let driver_ver = adapter.driver.as_deref().map(str::trim).filter(|v| !v.is_empty());
    let version = match (service(adapter), driver_ver) {
        (Some(service), Some(version)) => Some(format!("{service} {version}")),
        (service, _) => service,
    };
    let state = match adapter.problem {
        Some(code @ 1..) => format!("Device error {code}"),
        Some(0) if ready(adapter) => "Ready".into(),
        Some(0) => "Kosmodrom driver inactive".into(),
        None => "Status unavailable".into(),
    };
    (version, state, ready(adapter))
}
