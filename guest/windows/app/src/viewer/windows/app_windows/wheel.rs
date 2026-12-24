// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The host's trackpad: turns of the wheel smaller than a notch, put in where the pointer is.

use super::json::{Value, num};
use super::link::answer;
use super::native::process_out_of_reach;
use super::state::{Helper, Link};
use std::sync::Arc;
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowThreadProcessId, WindowFromPoint};

/// The most one request turns, 50 notches of 120.
const MOST: i64 = 50 * 120;

/// The inputs for a turn, as Windows counts them: away from the user and to the right are positive.
pub fn turns(up: i64, left: i64) -> Option<Vec<(u32, i32)>> {
    if up.abs() > MOST || left.abs() > MOST {
        return None;
    }
    let both = [(MOUSEEVENTF_WHEEL, up as i32), (MOUSEEVENTF_HWHEEL, -(left as i32))];
    Some(both.into_iter().filter(|&(_, turn)| turn != 0).collect())
}

/// Whether the window under the pointer belongs to a program with more rights than this one. Windows
/// drops what is sent to it and says it went well.
fn pointer_out_of_reach() -> bool {
    let mut at = POINT::default();
    let mut pid = 0;
    // SAFETY: both write to locals, and any window handle is taken.
    unsafe {
        if GetCursorPos(&mut at) == 0 {
            return true;
        }
        GetWindowThreadProcessId(WindowFromPoint(at), &mut pid);
    }
    pid != 0 && process_out_of_reach(pid)
}

impl Helper {
    /// Answers a refusal, for the host to turn whole notches instead, and a turn of nothing.
    pub(super) fn turn_wheel(&mut self, link: &Arc<Link>, n: i64, r: &Value) {
        let Some(turns) = turns(num(r, "up", 0), num(r, "left", 0)) else {
            answer(link, n, false, "too far a turn");
            return;
        };
        if turns.is_empty() {
            answer(link, n, true, "");
            return;
        }
        if self.desktop_kind != "normal" || pointer_out_of_reach() {
            answer(link, n, false, "the wheel does not reach that window");
            return;
        }
        let inputs: Vec<INPUT> = turns
            .into_iter()
            .map(|(flags, turn)| INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT { mouseData: turn as u32, dwFlags: flags, ..Default::default() },
                },
            })
            .collect();
        // SAFETY: `inputs` is a contiguous array of initialized Win32 INPUT structs.
        let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
        if sent != inputs.len() as u32 {
            answer(link, n, false, "Windows did not take the turn");
        }
    }
}
