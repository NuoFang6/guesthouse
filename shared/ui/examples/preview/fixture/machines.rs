//! The made-up machines: what every host says of a machine.

use super::windows;
use guesthouse_ui::{
    CredentialsVm, GuestKind, MachineGlyph, MachineIcon, MachineStatus, MachineTint, MachineVm, UiImage,
    areas::dialogs::PowerAsk,
    model::{MemoryShareVm, PowerEntryVm, SpecsVm},
};
use std::sync::Arc;

const GB: u64 = 1024;

/// `one`, `many`, or else `several` machines, the first running.
pub fn library(how_many: &str) -> Vec<MachineVm> {
    let mut all = vec![
        icon(
            windows_machine("Windows 11", MachineStatus::Running),
            MachineGlyph::Gamepad,
            MachineTint::Mauve,
        ),
        linux("Ubuntu", MachineStatus::Running),
        windows_machine("Test Bench", MachineStatus::Off),
        linux("Build Server", MachineStatus::Off),
    ];
    match how_many {
        "one" => all.truncate(1),
        "many" => {
            let more =
                ["Photo Editing", "Old Accounting PC", "Router Lab", "Debian Sid", "Family", "Release Tests"];
            all.extend(more.into_iter().enumerate().map(|(n, name)| {
                if n % 2 == 0 {
                    windows_machine(name, MachineStatus::Off)
                } else {
                    linux(name, MachineStatus::Off)
                }
            }));
        }
        _ => {}
    }
    all
}

fn icon(mut m: MachineVm, glyph: MachineGlyph, tint: MachineTint) -> MachineVm {
    m.icon = MachineIcon { glyph, tint };
    m
}

fn base(name: &str, status: MachineStatus, memory: u64) -> MachineVm {
    let on = status.is_active() || status == MachineStatus::Paused;
    let power = |label: &str, ask| PowerEntryVm { label: label.to_owned(), ask, enabled: true };
    let pause = if status == MachineStatus::Paused {
        power("Continue", PowerAsk::Continue)
    } else {
        power("Pause", PowerAsk::Pause)
    };
    MachineVm {
        name: name.to_owned(),
        can_start: status == MachineStatus::Off,
        can_stop: on,
        stop_label: "Shut Down".to_owned(),
        can_screen: on || status == MachineStatus::Stopping,
        can_delete: !on,
        preview_image: on.then(|| desktop(name)),
        specs: SpecsVm {
            graphics: "M5 Pro, shared".to_owned(),
            processor: "8 cores".to_owned(),
            memory: format!("{memory} GB"),
            disk: "41 of 128 GB".to_owned(),
            network: "Shared".to_owned(),
        },
        memory: Some(MemoryShareVm {
            total: 48 * GB,
            host: 11 * GB + 300,
            others: if on { 4 * GB } else { 14 * GB },
            machine: if on { memory * GB * 6 / 10 } else { memory * GB },
        }),
        activity_lines: [
            "12:40:02 Started with 8 cores and 16 GB",
            "12:40:09 The screen is 2560 x 1440 at 120 Hz",
            "12:40:31 Guesthouse Tools answered",
        ]
        .map(String::from)
        .to_vec(),
        power_menu: if on {
            vec![
                pause,
                power("Shut Down", PowerAsk::ShutDown),
                power("Restart", PowerAsk::Restart),
                power("Force Restart", PowerAsk::ForceRestart),
                power("Force Off", PowerAsk::ForceOff),
            ]
        } else {
            Vec::new()
        },
        hardware: windows::hardware(),
        network: windows::network(),
        storage: windows::storage(),
        sharing: windows::sharing(),
        status,
        ..MachineVm::default()
    }
}

pub fn windows_machine(name: &str, status: MachineStatus) -> MachineVm {
    let mut m = base(name, status, 16);
    m.system_label = "Windows 11 Pro".to_owned();
    m.graphics_summary = "Kosmodrom".to_owned();
    m.icon = MachineIcon::default_for(GuestKind::Windows);
    m.is_windows = true;
    m.can_rdp = m.status.is_active();
    m.rdp_note = "Opens the machine's own session".to_owned();
    m.credentials = Some(CredentialsVm { user: "guest".to_owned(), password: "correct-horse".to_owned() });
    m
}

pub fn linux(name: &str, status: MachineStatus) -> MachineVm {
    let mut m = base(name, status, 8);
    m.system_label = "Ubuntu 26.04".to_owned();
    m.graphics_summary = "Kosmodrom".to_owned();
    m.icon = MachineIcon::default_for(GuestKind::Linux);
    m.ssh_lines = vec![("SSH".to_owned(), "ssh -p 2222 guest@localhost".to_owned())];
    m.no_account = true;
    m
}

/// A stand-in for a machine's screen: a desktop with a window and a bar.
fn desktop(name: &str) -> Arc<UiImage> {
    let hue = name.bytes().map(u32::from).sum::<u32>() * 47 % 360;
    let svg = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='1280' height='800'>\
         <defs><linearGradient id='g' x1='0' y1='0' x2='1' y2='1'>\
         <stop offset='0' stop-color='hsl({hue},45%,30%)'/><stop offset='1' stop-color='hsl({},55%,58%)'/>\
         </linearGradient></defs>\
         <rect width='1280' height='800' fill='url(#g)'/>\
         <rect x='250' y='130' width='700' height='450' rx='10' fill='#f6f7fa'/>\
         <rect x='250' y='130' width='170' height='450' rx='10' fill='#e4e7ee'/>\
         <g fill='#c9ceda'><rect x='272' y='170' width='110' height='14' rx='7'/>\
         <rect x='272' y='206' width='90' height='14' rx='7'/><rect x='272' y='242' width='120' height='14' rx='7'/>\
         <rect x='456' y='176' width='300' height='20' rx='10'/><rect x='456' y='226' width='440' height='12' rx='6'/>\
         <rect x='456' y='254' width='400' height='12' rx='6'/><rect x='456' y='282' width='420' height='12' rx='6'/></g>\
         <rect y='748' width='1280' height='52' fill='#10131c' fill-opacity='.72'/>\
         <g fill='#fff' fill-opacity='.85'><rect x='560' y='762' width='24' height='24' rx='6'/>\
         <rect x='600' y='762' width='24' height='24' rx='6'/><rect x='640' y='762' width='24' height='24' rx='6'/>\
         <rect x='680' y='762' width='24' height='24' rx='6'/></g></svg>",
        (hue + 50) % 360
    );
    Arc::new(UiImage::from_bytes(gpui::ImageFormat::Svg, svg.into_bytes()))
}
