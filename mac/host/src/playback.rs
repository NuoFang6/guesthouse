// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Read and adjust the macOS host mixer belonging to a single VM.
use crate::{control, store};
use serde_json::{Value, json};

pub enum Output {
    Mixer { level: u8, muted: bool },
    LegacyCoreAudio,
}

pub fn update(id: &str, desired: Option<(u8, bool)>) -> Result<Output, String> {
    let machines = store::default_folder().ok_or("The machines folder is unavailable.")?;
    store::find(&machines, id)?;
    let socket = store::run_folder(&machines, id).join("qmp.sock");
    let mut qmp = control::Session::open(&socket).map_err(|_| "The VM sound output is unavailable.")?;
    let property = |name| json!({"path": "/audiodevs/sound", "property": name});
    let get = |qmp: &mut control::Session, name| {
        qmp.call("qom-get", Some(property(name))).map_err(|e| e.to_string())
    };
    let mut level = match get(&mut qmp, "output-volume") {
        Ok(value) => value,
        Err(e) if e.contains("output-volume") && get(&mut qmp, "type")? == "audio-coreaudio" => {
            return Ok(Output::LegacyCoreAudio);
        }
        Err(_) => return Err("This VM has no adjustable playback output.".into()),
    };
    let mut muted = get(&mut qmp, "output-muted")?;
    if let Some((new_level, new_mute)) = desired {
        for (name, old, new) in [
            ("output-volume", &mut level, Value::from(new_level)),
            ("output-muted", &mut muted, Value::from(new_mute)),
        ] {
            if *old != new {
                let mut args = property(name);
                args["value"] = new;
                qmp.call("qom-set", Some(args)).map_err(|e| e.to_string())?;
                *old = get(&mut qmp, name)?;
            }
        }
    }
    let level =
        level.as_u64().and_then(|n| u8::try_from(n).ok()).ok_or("The VM reported an invalid volume.")?;
    let muted = muted.as_bool().ok_or("The VM reported an invalid mute state.")?;
    Ok(Output::Mixer { level, muted })
}
