//! The displays of this session through Windows' own calls, and what Windows has of our display's
//! device.

use super::{Device, Display, Displays, Size, take_over};
use crate::controller::{CLASS, node, present, problem};
use crate::stamp;
use crate::viewer::windows::window_size::screen::{
    display_device, empty_mode, has_our_monitor, starts_with_ignoring_case, with_end,
};
use std::ptr::{null, null_mut};
use std::time::Duration;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_DRP_HARDWAREID, CM_Get_DevNode_Registry_PropertyW, CM_PROB_DISABLED, CR_SUCCESS,
};
use windows_sys::Win32::Foundation::POINTL;
use windows_sys::Win32::Graphics::Gdi::{
    CDS_NORESET, CDS_SET_PRIMARY, CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW, DEVMODEW,
    DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICE_PRIMARY_DEVICE, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT,
    DM_PELSWIDTH, DM_POSITION, ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW, EnumDisplaySettingsW,
};

/// Our device's hardware ID, as sign-and-install.ps1 makes it.
const HARDWARE_ID: &str = r"Root\GuesthouseDisplay";
/// Windows' class of display adapters.
const DISPLAY_CLASS: &str = "{4d36e968-e325-11ce-bfc1-08002be10318}";

pub fn run(words: &[String]) -> i32 {
    let Some(size) = Size::parse(words) else {
        eprintln!("usage: guesthouse-guest take-over [WIDTH HEIGHT HZ]");
        return 64;
    };
    take_over(&mut Windows, size, |line| println!("{} {line}", stamp::now()));
    0
}

struct Windows;

impl Displays for Windows {
    fn device(&mut self) -> Device {
        let ids = present(DISPLAY_CLASS, CLASS).unwrap_or_default();
        let Some(ours) = ids.iter().filter_map(|id| node(id)).find(|&node| is_ours(node)) else {
            return Device::None;
        };
        match problem(ours) {
            None | Some(0) => Device::Up,
            Some(CM_PROB_DISABLED) => Device::Off,
            Some(number) => Device::Problem(number),
        }
    }

    fn list(&mut self) -> Vec<Display> {
        let mut all = Vec::new();
        for number in 0.. {
            let mut found = display_device();
            // SAFETY: the structure is the size it says.
            if unsafe { EnumDisplayDevicesW(null(), number, &mut found, 0) } == 0 {
                break;
            }
            let name = with_end(&found.DeviceName);
            all.push(Display {
                ours: has_our_monitor(&name),
                name: text(&found.DeviceName),
                adapter: text(&found.DeviceID),
                on: found.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP != 0,
                primary: found.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE != 0,
            });
        }
        all
    }

    fn pause(&mut self, time: Duration) {
        std::thread::sleep(time);
    }

    fn make_primary(&mut self, name: &str, size: Size) -> i32 {
        let name = wide(name);
        let mut mode = empty_mode();
        // What else the display has now, as its depth, stays. A display that is off may not say.
        // SAFETY: the name ends in a NUL and the structure is the size it says.
        unsafe { EnumDisplaySettingsW(name.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) };
        mode.dmPelsWidth = size.width;
        mode.dmPelsHeight = size.height;
        mode.dmDisplayFrequency = size.hz;
        mode.Anonymous1.Anonymous2.dmPosition = POINTL { x: 0, y: 0 };
        mode.dmFields |= DM_POSITION | DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
        change(&name, &mode, CDS_UPDATEREGISTRY | CDS_SET_PRIMARY | CDS_NORESET)
    }

    /// A size of nothing takes a display off the desktop.
    fn turn_off(&mut self, name: &str) -> i32 {
        let mut mode = empty_mode();
        mode.dmFields = DM_POSITION | DM_PELSWIDTH | DM_PELSHEIGHT;
        change(&wide(name), &mode, CDS_UPDATEREGISTRY | CDS_NORESET)
    }

    fn apply(&mut self) -> i32 {
        // SAFETY: with no display and no mode Windows applies what the registry has for all of them.
        unsafe { ChangeDisplaySettingsExW(null(), null(), null_mut(), 0, null()) }
    }
}

fn change(name: &[u16], mode: &DEVMODEW, flags: u32) -> i32 {
    // SAFETY: the name ends in a NUL and the mode is the size it says.
    unsafe { ChangeDisplaySettingsExW(name.as_ptr(), mode, null_mut(), flags, null()) }
}

/// Whether ours is among the device's hardware IDs, a list with a NUL after each and one at its end.
fn is_ours(node: u32) -> bool {
    let mut ids = [0u16; 1024];
    let mut size = size_of_val(&ids) as u32;
    // SAFETY: the buffer is as large as the size says, in bytes.
    let read = unsafe {
        CM_Get_DevNode_Registry_PropertyW(
            node,
            CM_DRP_HARDWAREID,
            null_mut(),
            ids.as_mut_ptr().cast(),
            &mut size,
            0,
        )
    };
    let same = |id: &[u16]| id.len() == HARDWARE_ID.len() && starts_with_ignoring_case(id, HARDWARE_ID);
    read == CR_SUCCESS && ids.split(|&unit| unit == 0).any(same)
}

fn text(field: &[u16]) -> String {
    let end = field.iter().position(|&unit| unit == 0).unwrap_or(field.len());
    String::from_utf16_lossy(&field[..end])
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
