// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What is said on the socket of `qmp_input`, or on Windows the pipe of `qmp_pipe`: as much of QMP as a
//! window needs for its keyboard and pointer. That is the greeting, `qmp_capabilities`, `query-mice`,
//! `input-send-event`, and `mouse_set` through `human-monitor-command`. The guest's restarts are told as
//! QEMU's `RESET` event.
//!
//! What comes is a window's, which is the user's own program, but nothing here counts on that: a line, a
//! batch and what waits to be sent have a most, and commands come no faster than [`MOST_COMMANDS`] a
//! [`WINDOW`].

use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::held::{Held, InputTarget};
use super::input::{
    KOSM_BTN_EXTRA, KOSM_BTN_LEFT, KOSM_BTN_MIDDLE, KOSM_BTN_RIGHT, KOSM_BTN_SIDE, MAX_EVDEV_KEY,
    MAX_INPUT_EVENTS_PER_RPC, qcode_to_evdev,
};
use crate::traits::VmmInputEvent;

/// A batch of the most events, written long, is a small part of this.
const LONGEST_LINE: usize = 64 * 1024;
/// Answers a client has not taken. One that takes none is let go of.
const MOST_UNSENT: usize = 64 * 1024;
/// A window sends a pointer's motion 250 times a second. This leaves room for a fast wheel and typing at
/// the same time, and none for a flood.
pub(super) const MOST_COMMANDS: u32 = 400;
pub(super) const WINDOW: Duration = Duration::from_millis(100);
/// How often, and how long apart, events that let something go are tried when the guest's queue is full.
pub(super) const RELEASE_TRIES: u32 = 20;
pub(super) const RELEASE_WAIT: Duration = Duration::from_millis(1);
const TABLET_RANGE: i64 = 32_767;

/// QEMU's names, which the window tells the two by, and the numbers `mouse_set` takes.
const TABLET: (&str, u64) = ("QEMU HID Tablet", 1);
const MOUSE: (&str, u64) = ("QEMU HID Mouse", 2);

/// Keys whose PC scan code is not their Linux code: the ones with an `E0` before them, which QEMU's
/// numbers write as the high bit. F13 to F24 have no number here that isn't another key's, and go by name.
const EXTENDED_KEYS: [(u64, u16); 37] = [
    (0x90, 165),
    (0x99, 163),
    (0x9c, 96),
    (0x9d, 97),
    (0xa0, 113),
    (0xa1, 140),
    (0xa2, 164),
    (0xa4, 166),
    (0xae, 114),
    (0xb0, 115),
    (0xb2, 172),
    (0xb5, 98),
    (0xb7, 99),
    (0xb8, 100),
    (0xc6, 119),
    (0xc7, 102),
    (0xc8, 103),
    (0xc9, 104),
    (0xcb, 105),
    (0xcd, 106),
    (0xcf, 107),
    (0xd0, 108),
    (0xd1, 109),
    (0xd2, 110),
    (0xd3, 111),
    (0xdb, 125),
    (0xdc, 126),
    (0xdd, 127),
    (0xe5, 217),
    (0xe6, 156),
    (0xe7, 173),
    (0xe8, 128),
    (0xe9, 159),
    (0xea, 158),
    (0xeb, 157),
    (0xec, 155),
    (0xed, 226),
];

/// Who has the input when there is more than one client, the last of these first. A client says it with
/// `qmp_capabilities`, by one of these names in `enable`, as often as it changes. QEMU has no such thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Turn {
    /// It leaves the input to any other, as a window that isn't the one the person types in.
    Later,
    /// It says nothing.
    Usual,
    /// A person types in it. The last to say so has the input.
    Now,
}

const TURNS: [(&str, Turn); 2] =
    [("guesthouse-input-later", Turn::Later), ("guesthouse-input-now", Turn::Now)];

/// The class of the answer to a client without the input. No other refusal here has it.
const NOT_ITS_TURN: &str = "DeviceNotActive";

/// One client, and what was said so far.
pub(super) struct Talk {
    /// What came of a line that hasn't ended.
    unread: Vec<u8>,
    unsent: VecDeque<u8>,
    pub(super) greeted: bool,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) turn: Turn,
    /// It has said [`Turn::Now`] since this was last looked at.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) asked_now: bool,
    /// Whether it has the input. One that is served alone does.
    pub(super) has_input: bool,
    /// It chose the relative mouse.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) has_mouse: bool,
    /// What the client has pressed and not let go.
    pub(super) held: Held,
    window: Instant,
    commands: u32,
}

impl Talk {
    /// With the greeting in it, still to be sent.
    pub(super) fn new() -> Self {
        let mut talk = Self {
            unread: Vec::new(),
            unsent: VecDeque::new(),
            greeted: false,
            turn: Turn::Usual,
            asked_now: false,
            has_input: true,
            has_mouse: false,
            held: Held::default(),
            window: Instant::now(),
            commands: 0,
        };
        talk.say(&json!({"QMP": {
            "version": {"qemu": {"major": 0, "minor": 0, "micro": 0}, "package": "guesthouse-vmm"},
            "capabilities": [],
        }}));
        talk
    }

    fn say(&mut self, message: &Value) {
        self.unsent.extend(message.to_string().bytes());
        self.unsent.push_back(b'\n');
    }

    pub(super) fn tell_reset(&mut self) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        self.say(&json!({
            "timestamp": {"seconds": now.as_secs(), "microseconds": now.subsec_micros()},
            "event": "RESET",
            "data": {"guest": true, "reason": "guest-reset"},
        }));
    }

    /// Whether something is left that [`Self::flush`] found no room for.
    pub(super) fn waits_to_send(&self) -> bool {
        !self.unsent.is_empty()
    }

    /// An error is a client to let go of.
    pub(super) fn flush(&mut self, client: &mut impl Write) -> io::Result<()> {
        while !self.unsent.is_empty() {
            match client.write(self.unsent.as_slices().0) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(sent) => {
                    self.unsent.drain(..sent);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        if self.unsent.len() > MOST_UNSENT {
            return Err(io::Error::other("the client takes no answers"));
        }
        Ok(())
    }

    /// Takes what is there, one buffer of it, and does each whole line. The rest is still there after this.
    pub(super) fn read(
        &mut self,
        client: &mut impl Read,
        target: &InputTarget<'_>,
        stop: &AtomicBool,
    ) -> io::Result<()> {
        let mut buffer = [0u8; 8192];
        let read = match client.read(&mut buffer) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(read) => read,
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        self.unread.extend_from_slice(&buffer[..read]);
        let mut done = 0;
        while let Some(length) = self.unread[done..].iter().position(|byte| *byte == b'\n') {
            if stop.load(Ordering::Acquire) {
                return Ok(());
            }
            self.pace()?;
            let line = done..done + length;
            done += length + 1;
            if !self.unread[line.clone()].trim_ascii().is_empty() {
                let answer = match serde_json::from_slice::<Value>(&self.unread[line]) {
                    Ok(request) => self.answer(&request, target),
                    Err(_) => refusal("GenericError", "JSON parse error"),
                };
                self.say(&answer);
            }
        }
        self.unread.drain(..done);
        if self.unread.len() > LONGEST_LINE {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    /// Holds up a client that sends too much. It waits in its socket, and nobody else for this thread. One that
    /// hasn't the input would hold up the one that has, and is let go of.
    fn pace(&mut self) -> io::Result<()> {
        if self.window.elapsed() >= WINDOW {
            (self.window, self.commands) = (Instant::now(), 0);
        }
        self.commands += 1;
        if self.commands > MOST_COMMANDS {
            if !self.has_input {
                return Err(io::Error::other("too much from a client without the input"));
            }
            thread::sleep(WINDOW.saturating_sub(self.window.elapsed()));
            (self.window, self.commands) = (Instant::now(), 1);
        }
        Ok(())
    }

    fn answer(&mut self, request: &Value, target: &InputTarget<'_>) -> Value {
        let mut answer = match self.done(request, target) {
            Ok(value) => json!({"return": value}),
            Err(refused) => refused,
        };
        if let Some(id) = request.get("id") {
            answer["id"] = id.clone();
        }
        answer
    }

    fn done(&mut self, request: &Value, target: &InputTarget<'_>) -> Result<Value, Value> {
        let command = request["execute"].as_str().unwrap_or_default();
        let given = &request["arguments"];
        if command == "qmp_capabilities" {
            self.greeted = true;
            let named =
                |name: &str| given["enable"].as_array().is_some_and(|all| all.iter().any(|one| one == name));
            if let Some((_, turn)) = TURNS.iter().find(|(name, _)| named(name)) {
                self.turn = *turn;
                self.asked_now |= *turn == Turn::Now;
            }
            return Ok(json!({}));
        }
        if !self.greeted {
            return Err(refusal(
                "CommandNotFound",
                "Expecting capabilities negotiation with 'qmp_capabilities'",
            ));
        }
        if !self.has_input && matches!(command, "input-send-event" | "human-monitor-command") {
            return Err(refusal(NOT_ITS_TURN, "another viewer has the keyboard and the pointer"));
        }
        match command {
            "query-mice" => {
                let mouse = |(name, index): (&str, u64), absolute| json!({"name": name, "index": index, "current": absolute, "absolute": absolute});
                let mut mice = vec![mouse(TABLET, true)];
                if target.vm.has_relative_mouse() {
                    mice.push(mouse(MOUSE, false));
                }
                Ok(Value::Array(mice))
            }
            "input-send-event" => self.send(given, target).map(|()| json!({})),
            "human-monitor-command" => {
                let line = given["command-line"].as_str().unwrap_or_default();
                let index: Option<u64> =
                    line.trim().strip_prefix("mouse_set ").and_then(|index| index.trim().parse().ok());
                match index {
                    Some(index) if index == TABLET.1 || index == MOUSE.1 => {
                        target
                            .vm
                            .select_pointer(index == MOUSE.1)
                            .map_err(|why| refusal("GenericError", &why))?;
                        self.has_mouse = index == MOUSE.1;
                        Ok(json!(""))
                    }
                    _ => Err(refusal(
                        "GenericError",
                        "only mouse_set of a mouse query-mice names is known here",
                    )),
                }
            }
            _ => Err(refusal("CommandNotFound", &format!("The command {command:.64} has not been found"))),
        }
    }

    fn send(&mut self, given: &Value, target: &InputTarget<'_>) -> Result<(), Value> {
        let wrong = |why: &str| refusal("GenericError", why);
        let list = given["events"].as_array().ok_or_else(|| wrong("Parameter 'events' is missing"))?;
        if list.len() > MAX_INPUT_EVENTS_PER_RPC {
            return Err(wrong("too many events at once"));
        }
        // All of them are understood before any is sent.
        let mut events = Vec::with_capacity(list.len());
        for event in list {
            events.extend(event_of(event).map_err(wrong)?);
        }
        // QEMU drops what is typed at a paused guest too, which would get it all at once when it goes on.
        // What lets go still goes, or it would find a key held that nobody holds.
        if target.vm.status().paused {
            events.retain(is_letting_go);
        }
        if events.is_empty() {
            return Ok(());
        }
        let released = self.held.clone().take_released(&events);
        // What is refused is not held: the guest never had it, and may have nothing to press it on.
        // A full queue may lose a motion, and the next one says as much. The window takes no notice of an error,
        // and won't say a second time that a key is up.
        let releases = released.releases();
        let tries = if events.iter().any(is_letting_go) { RELEASE_TRIES } else { 0 };
        if let Err(why) = target.send_or_owe(&events, released, tries, RELEASE_WAIT) {
            let _ = self.held.take_released(&releases);
            return Err(wrong(&why));
        }
        self.held.update(&events);
        Ok(())
    }
}

fn is_letting_go(event: &VmmInputEvent) -> bool {
    matches!(event, VmmInputEvent::Key { down: false, .. } | VmmInputEvent::Button { down: false, .. })
}

fn refusal(class: &str, why: &str) -> Value {
    json!({"error": {"class": class, "desc": why}})
}

/// One of QEMU's `InputEvent`s. A wheel is a button there, which turns when it is pressed.
fn event_of(event: &Value) -> Result<Option<VmmInputEvent>, &'static str> {
    let data = &event["data"];
    let down = || data["down"].as_bool().ok_or("an event without 'down'");
    let axis = || match data["axis"].as_str() {
        Some("x") => Ok(0),
        Some("y") => Ok(1),
        _ => Err("an axis that is neither x nor y"),
    };
    let value = || data["value"].as_i64().ok_or("an axis without a value");
    Ok(Some(match event["type"].as_str() {
        Some("key") => {
            VmmInputEvent::Key { code: key_of(&data["key"]).ok_or("an unknown key")?, down: down()? }
        }
        Some("btn") => {
            let down = down()?;
            let turned = |axis, value| down.then_some(VmmInputEvent::Wheel { axis, value });
            let code = match data["button"].as_str() {
                Some("left") => KOSM_BTN_LEFT,
                Some("middle") => KOSM_BTN_MIDDLE,
                Some("right") => KOSM_BTN_RIGHT,
                Some("side") => KOSM_BTN_SIDE,
                Some("extra") => KOSM_BTN_EXTRA,
                Some("wheel-up") => return Ok(turned(0, 1)),
                Some("wheel-down") => return Ok(turned(0, -1)),
                Some("wheel-right") => return Ok(turned(1, 1)),
                Some("wheel-left") => return Ok(turned(1, -1)),
                _ => return Err("an unknown button"),
            };
            VmmInputEvent::Button { code, down }
        }
        Some("abs") => VmmInputEvent::Abs { axis: axis()?, value: value()?.clamp(0, TABLET_RANGE) as i32 },
        Some("rel") => {
            let value = value()?.clamp(-TABLET_RANGE, TABLET_RANGE) as i32;
            VmmInputEvent::Rel { axis: axis()?, value }
        }
        _ => return Err("an unknown kind of event"),
    }))
}

/// A key by its PC scan code, as the window sends it, or by QEMU's name for it.
fn key_of(key: &Value) -> Option<u16> {
    match key["type"].as_str()? {
        "qcode" => qcode_to_evdev(key["data"].as_str()?),
        "number" => {
            let number = key["data"].as_u64()?;
            let extended = EXTENDED_KEYS.iter().find(|(code, _)| *code == number).map(|found| found.1);
            // Of the others, a scan code is the Linux code.
            extended.or_else(|| u16::try_from(number).ok().filter(|code| (1..=MAX_EVDEV_KEY).contains(code)))
        }
        _ => None,
    }
}
