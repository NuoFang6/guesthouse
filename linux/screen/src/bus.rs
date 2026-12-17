//! Pure-Rust session D-Bus helpers: single-instance claim & `org.freedesktop.Application.Activate`
//! handoff, XDG Desktop Portal settings (dark/light & window buttons), and Mutter DisplayConfig
//! HDR fallback.

use guesthouse_app_core::display::ScreenHdr;
use guesthouse_app_core::screen::{OBJECT_PATH, Showing};
use std::collections::HashMap;
use std::env;
use zbus::blocking::Connection;
use zbus::interface;
use zbus::zvariant::{OwnedValue, Value};

const DO_NOT_QUEUE: u32 = 4;
const PRIMARY_OWNER: u32 = 1;
const ALREADY_OWNER: u32 = 4;
const TOKEN_KEYS: [&str; 2] = ["activation-token", "desktop-startup-id"];
/// What a second start asks of the open screen besides the focus, in `Activate`'s platform data, which
/// the specification leaves open to keys of an application's own.
const FULLSCREEN_KEY: &str = "guesthouse-fullscreen";
const OUTPUT_KEY: &str = "guesthouse-output";

/// Result of attempting to claim a machine's unique screen name on the session bus.
pub enum Claim {
    Ours(Connection),
    Theirs(Connection),
    NoBus,
}

/// Claims `name` on the session bus without queuing.
pub fn claim(name: &str) -> Claim {
    let Ok(bus) = Connection::session() else {
        return Claim::NoBus;
    };
    let reply = bus.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "RequestName",
        &(name, DO_NOT_QUEUE),
    );
    match reply.ok().and_then(|msg| msg.body().deserialize::<u32>().ok()) {
        Some(PRIMARY_OWNER | ALREADY_OWNER) => Claim::Ours(bus),
        Some(_) => Claim::Theirs(bus),
        None => Claim::NoBus,
    }
}

/// Reads this start's activation token from the environment (if any).
pub fn start_token() -> Option<String> {
    env::var("XDG_ACTIVATION_TOKEN")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| env::var("DESKTOP_STARTUP_ID").ok().filter(|s| !s.is_empty()))
}

fn platform_data<'a>(token: Option<&'a str>, showing: &'a Showing) -> HashMap<String, Value<'a>> {
    let mut map = HashMap::new();
    if let Some(token) = token {
        for key in TOKEN_KEYS {
            map.insert(key.to_owned(), Value::from(token));
        }
    }
    if showing.fullscreen {
        map.insert(FULLSCREEN_KEY.to_owned(), Value::from(true));
    }
    if let Some(output) = &showing.output {
        map.insert(OUTPUT_KEY.to_owned(), Value::from(output.as_str()));
    }
    map
}

/// What the open screen is asked when another start hands over to it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Activation {
    /// The desktop's token for the window to take the focus with.
    pub token: Option<String>,
    pub showing: Showing,
}

fn activation(platform_data: &HashMap<String, OwnedValue>) -> Activation {
    let text =
        |key: &str| platform_data.get(key).and_then(|val| String::try_from(val.try_clone().ok()?).ok());
    let fullscreen = platform_data.get(FULLSCREEN_KEY).and_then(|val| bool::try_from(val).ok());
    let showing = Showing { fullscreen: fullscreen.unwrap_or(false), output: text(OUTPUT_KEY) };
    Activation { token: TOKEN_KEYS.iter().find_map(|key| text(key)), showing }
}

/// Asks the already-open screen owning `name` to raise its window with our activation token, and to
/// show the machine as `showing` says.
pub fn present_there(bus: &Connection, name: &str, showing: &Showing) -> Result<(), zbus::Error> {
    let token = start_token();
    let data = platform_data(token.as_deref(), showing);
    bus.call_method(Some(name), OBJECT_PATH, Some("org.freedesktop.Application"), "Activate", &(data,))?;
    Ok(())
}

struct Activator {
    on_activate: calloop::channel::Sender<Activation>,
}

#[interface(name = "org.freedesktop.Application")]
impl Activator {
    fn activate(&self, platform_data: HashMap<String, OwnedValue>) {
        let _ = self.on_activate.send(activation(&platform_data));
    }
}

/// Serves `org.freedesktop.Application.Activate` at `OBJECT_PATH` on the claimed bus connection.
/// Keep the returned `Connection` alive for the lifetime of the window.
pub fn serve_activate(
    bus: Connection,
    on_activate: calloop::channel::Sender<Activation>,
) -> Option<Connection> {
    bus.object_server().at(OBJECT_PATH, Activator { on_activate }).ok()?;
    Some(bus)
}

/// Queries the XDG Desktop Portal for `org.freedesktop.appearance` `color-scheme`.
/// Returns `true` for dark (1), `false` for light (2), defaulting to `true` when unavailable.
pub fn portal_prefers_dark() -> bool {
    let Ok(bus) = Connection::session() else { return true };
    let reply = bus.call_method(
        Some("org.freedesktop.portal.Desktop"),
        "/org/freedesktop/portal/desktop",
        Some("org.freedesktop.portal.Settings"),
        "Read",
        &("org.freedesktop.appearance", "color-scheme"),
    );
    let scheme: Option<u32> = reply
        .ok()
        .and_then(|msg| msg.body().deserialize::<OwnedValue>().ok())
        .and_then(|val| match val.downcast_ref::<Value<'_>>() {
            Ok(Value::Value(inner)) => inner.downcast_ref::<u32>().ok(),
            Ok(Value::U32(n)) => Some(n),
            _ => u32::try_from(val).ok(),
        });
    !matches!(scheme, Some(2))
}

/// Queries the XDG Desktop Portal for `org.gnome.desktop.wm.preferences` `button-layout`.
pub fn portal_button_layout() -> Option<String> {
    let bus = Connection::session().ok()?;
    let reply = bus
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Settings"),
            "Read",
            &("org.gnome.desktop.wm.preferences", "button-layout"),
        )
        .ok()?;
    let outer: OwnedValue = reply.body().deserialize().ok()?;
    if let Ok(s) = String::try_from(outer.try_clone().ok()?) {
        return Some(s);
    }
    if let Ok(Value::Value(inner)) = outer.downcast_ref::<Value<'_>>()
        && let Value::Str(s) = inner.as_ref()
    {
        return Some(s.as_str().to_owned());
    }
    None
}

const MUTTER_BUS: &str = "org.gnome.Mutter.DisplayConfig";
const MUTTER_PATH: &str = "/org/gnome/Mutter/DisplayConfig";
const COLOUR_MODE_BT2100: u32 = 1;

/// Fallback HDR probe via Mutter's `DisplayConfig.GetCurrentState` D-Bus method.
pub fn mutter_hdr_now() -> ScreenHdr {
    let Ok(bus) = Connection::session() else { return ScreenHdr::CantTell };
    let Ok(reply) = bus.call_method(Some(MUTTER_BUS), MUTTER_PATH, Some(MUTTER_BUS), "GetCurrentState", &())
    else {
        return ScreenHdr::CantTell;
    };
    type MutterMode = (String, i32, i32, f64, f64, Vec<f64>, HashMap<String, OwnedValue>);
    type MutterMonitor = ((String, String, String, String), Vec<MutterMode>, HashMap<String, OwnedValue>);
    type MutterState = (u32, Vec<MutterMonitor>, Vec<OwnedValue>, HashMap<String, OwnedValue>);
    let Ok((_serial, monitors, _logical, _props)): Result<MutterState, _> = reply.body().deserialize() else {
        return ScreenHdr::CantTell;
    };
    let mut modes = Vec::new();
    for (_, _, props) in monitors {
        if let Some(val) = props.get("color-mode")
            && let Ok(mode) = u32::try_from(val.try_clone().unwrap_or_else(|_| OwnedValue::from(0u32)))
        {
            modes.push(mode);
        }
    }
    if modes.is_empty() {
        ScreenHdr::CantTell
    } else if modes.contains(&COLOUR_MODE_BT2100) {
        ScreenHdr::Shows
    } else {
        ScreenHdr::Cannot
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_data_contains_both_activation_keys_when_present() {
        let plain = Showing::default();
        let data = platform_data(Some("tok-1"), &plain);
        assert_eq!(data.len(), 2);
        assert!(data.contains_key("activation-token"));
        assert!(data.contains_key("desktop-startup-id"));
        assert!(platform_data(None, &plain).is_empty());
    }

    fn owned(data: HashMap<String, Value<'_>>) -> HashMap<String, OwnedValue> {
        data.into_iter().map(|(key, value)| (key, value.try_to_owned().unwrap())).collect()
    }

    #[test]
    fn the_open_screen_hears_the_token_and_the_monitor_to_fill() {
        let showing = Showing { fullscreen: true, output: Some("HDMI-A-1".into()) };
        let heard = activation(&owned(platform_data(Some("tok-2"), &showing)));
        assert_eq!(heard, Activation { token: Some("tok-2".into()), showing });
        let plain = Showing::default();
        assert_eq!(activation(&owned(platform_data(None, &plain))), Activation::default());
    }
}
