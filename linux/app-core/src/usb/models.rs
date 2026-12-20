//! The same USB card manages guests running different builds of QEMU.
//! Ask that VM's monitor without opening any input. The relay checks its peer again when it starts.

use super::UsbFunction;
use crate::context::Context;
use crate::machine::Machine;
use crate::macos_part::{MACOS_QEMU, file};
use crate::monitor::{Command, MAIN_SOCKET, ask_with_listener};
use crate::process_stat::Seen;
use crate::processes::running_machine;
use crate::slots;
use serde_json::{Value, json};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gamepad {
    Xusb,
    Hid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub process: Seen,
    pub attach: bool,
    pub camera: bool,
    pub microphone: bool,
    pub gamepad: Option<Gamepad>,
}

impl Capabilities {
    /// Only the roles the relay can turn into guest inputs.
    pub fn model(&self, function: UsbFunction) -> Option<&'static str> {
        match function {
            UsbFunction::Camera if self.camera => Some("camera"),
            UsbFunction::Microphone if self.microphone => Some("mic"),
            UsbFunction::Gamepad => match self.gamepad? {
                Gamepad::Hid => Some("hid-pad"),
                Gamepad::Xusb => Some("pad"),
            },
            _ => None,
        }
    }
}

/// Run on the inventory job. An unanswered request differs from a build with no stream models.
pub fn capabilities(context: &Context, machine: &Machine) -> Option<Capabilities> {
    probe(context, machine, ask_with_listener)
}

fn probe(
    context: &Context,
    machine: &Machine,
    ask: impl FnOnce(&Path, &Command) -> Option<(u32, Value)>,
) -> Option<Capabilities> {
    // A disk can be selected by more than one VM definition. Check which
    // component is actually running it before interpreting its USB models.
    let expected =
        if machine.macos() { file(&context.paths, MACOS_QEMU) } else { context.paths.qemu.clone() };
    let running = || {
        let (slot, qemu) = running_machine(context, machine)?;
        (qemu.words.first()? == expected.as_os_str().as_encoded_bytes()).then_some((slot, qemu.seen))
    };
    let (slot, process) = running()?;
    let socket = context.run_folder(Some(slots::number(slot))).join(MAIN_SOCKET);
    let command = Command::new("qom-list-types", json!({"implements":"usb-device","abstract":false}));
    let (pid, answer) = ask(&socket, &command)?;
    if pid != process.pid || running()? != (slot, process) || answer.get("error").is_some() {
        return None;
    }
    let mut caps = Capabilities { process, attach: false, camera: false, microphone: false, gamepad: None };
    let (mut standard, mut extra) = (false, false);
    for entry in answer.get("return")?.as_array()? {
        if let Some(abstract_type) = entry.get("abstract")
            && abstract_type.as_bool()?
        {
            continue;
        }
        match entry.get("name")?.as_str()? {
            "usb-host" => caps.attach = true,
            "guesthouse-usb-camera" => caps.camera = true,
            "guesthouse-usb-mic" => caps.microphone = true,
            "guesthouse-usb-hid-pad" => standard = true,
            "guesthouse-usb-pad" => extra = true,
            _ => {}
        }
    }
    // The pad model also supplies the separate extended collection on both guests.
    caps.gamepad = match (machine.macos(), standard, extra) {
        (true, true, true) => Some(Gamepad::Hid),
        (false, _, true) => Some(Gamepad::Xusb),
        _ => None,
    };
    Some(caps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::Kind;
    use crate::process_stat::stand_in::write_stat;
    use crate::processes::stand_in::fake_process;
    use crate::testing::{Scratch, scratch_context};

    const PID: u32 = 42;
    const SLOT: u8 = 1;

    fn mac() -> Machine {
        Machine {
            kind: Kind::Plain,
            opencore: "/boot".to_owned(),
            ..Machine::new("mac", "Mac", "/disk", "/vars")
        }
    }

    fn running_mac(context: &Context) -> Machine {
        let program = file(&context.paths, MACOS_QEMU).display().to_string();
        let run = context.run_folder(Some(slots::number(SLOT)));
        let socket = format!("unix:{}/{MAIN_SOCKET},server=on", run.display());
        fake_process(
            context,
            PID,
            &[&program, "-qmp", &socket, "-drive", "file=/disk,format=qcow2"],
            &[],
            "",
        );
        mac()
    }

    #[test]
    fn only_the_running_machine_is_asked_and_its_own_usb_models_are_used() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        assert!(probe(&context, &mac(), |_, _| panic!("off")).is_none());
        let machine = running_mac(&context);
        let windows = Machine::new("w", "Windows", "/disk", "/vars");
        assert!(probe(&context, &windows, |_, _| panic!("another guest")).is_none());
        let caps = probe(&context, &machine, |socket, command| {
            assert_eq!(socket, context.run_folder(Some(slots::number(SLOT))).join(MAIN_SOCKET));
            assert_eq!(command.name, "qom-list-types");
            assert_eq!(command.arguments, json!({"implements":"usb-device","abstract":false}));
            Some((
                PID,
                json!({"return":[
                    {"name":"usb-host"}, {"name":"usb-audio"}, {"name":"guesthouse-usb-camera"},
                    {"name":"guesthouse-usb-mic","abstract":true}, {"name":"guesthouse-usb-pad"}
                ]}),
            ))
        })
        .unwrap();
        assert_eq!(caps.process, Seen::now(&context, PID).unwrap());
        assert!(caps.attach);
        assert_eq!(caps.model(UsbFunction::Camera), Some("camera"));
        assert!(caps.model(UsbFunction::Microphone).is_none());
        assert!(caps.model(UsbFunction::Gamepad).is_none());
        assert!(caps.model(UsbFunction::AudioInput).is_none());
        assert!(caps.model(UsbFunction::VideoInput).is_none());
    }

    #[test]
    fn a_normal_build_without_the_stream_models_offers_nothing_to_stream() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let machine = running_mac(&context);
        let reply = json!({"return":[{"name":"usb-host"},{"name":"usb-audio"},{"name":"usb-kbd"}]});
        let caps = probe(&context, &machine, |_, _| Some((PID, reply.clone()))).unwrap();
        assert!(caps.attach);
        for function in [UsbFunction::Camera, UsbFunction::Microphone, UsbFunction::Gamepad] {
            assert!(caps.model(function).is_none(), "{function:?}");
        }
    }

    #[test]
    fn both_gamepad_models_are_needed_and_attach_is_independent() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let machine = running_mac(&context);
        let read = |rows| probe(&context, &machine, |_, _| Some((PID, json!({"return":rows})))).unwrap();
        let hid = json!({"name":"guesthouse-usb-hid-pad"});
        assert!(read(json!([hid])).gamepad.is_none());
        let both = read(json!([hid, {"name":"guesthouse-usb-pad"}, {"name":"guesthouse-usb-mic"}]));
        assert_eq!(both.model(UsbFunction::Gamepad), Some("hid-pad"));
        assert_eq!(both.model(UsbFunction::Microphone), Some("mic"));
        assert!(!both.attach && !both.camera);
        let stock = read(json!([{"name":"usb-host"}]));
        assert!(stock.attach && !stock.camera && !stock.microphone && stock.gamepad.is_none());
    }

    #[test]
    fn windows_uses_the_same_probe_and_keeps_xusb_even_when_hid_is_available() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let machine = Machine { kind: Kind::Windows, ..Machine::new("w", "Windows", "/disk", "/vars") };
        let program = context.paths.qemu.display().to_string();
        let run = context.run_folder(Some(slots::number(SLOT)));
        let socket = format!("unix:{}/{MAIN_SOCKET},server=on", run.display());
        fake_process(
            &context,
            PID,
            &[&program, "-qmp", &socket, "-drive", "file=/disk,format=qcow2"],
            &[],
            "",
        );
        let read = |rows| probe(&context, &machine, |_, _| Some((PID, json!({"return":rows})))).unwrap();
        let stock = read(json!([{"name":"usb-host"}]));
        assert!(stock.attach && !stock.camera && !stock.microphone && stock.gamepad.is_none());
        let pad = json!({"name":"guesthouse-usb-pad"});
        for models in [json!([pad]), json!([pad, {"name":"guesthouse-usb-hid-pad"}])] {
            assert_eq!(read(models).model(UsbFunction::Gamepad), Some("pad"));
        }
    }

    #[test]
    fn failed_replies_and_a_reused_pid_never_enable_streaming() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let machine = running_mac(&context);
        let good = json!({"return":[{"name":"guesthouse-usb-camera"}]});
        assert!(probe(&context, &machine, |_, _| None).is_none());
        assert!(probe(&context, &machine, |_, _| Some((PID + 1, good.clone()))).is_none());
        for bad in [json!({"error":{}}), json!({"return":[{"name":"usb-host"},{}]})] {
            assert!(probe(&context, &machine, |_, _| Some((PID, bad))).is_none());
        }
        assert!(
            probe(&context, &machine, |_, _| {
                write_stat(&context, PID, 'S', 999);
                Some((PID, good))
            })
            .is_none()
        );
    }
}
