//! What the user is told before a plugin is added to a machine, a sentence each. It is honest about the
//! three things a capability list can't change: a program on this PC runs as the user, what Guesthouse
//! hands a plugin doesn't limit what the system lets that program do, and a service in the guest can
//! run as SYSTEM. Every word of the manifest in it was checked as plain text when it was read.

use crate::capability::Capability;
use crate::manifest::{Manifest, Run};

/// `a`, `a and b`, `a, b and c`.
pub fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Each sentence, in the order the user reads them.
pub fn sentences(manifest: &Manifest) -> Vec<String> {
    let mut said = Vec::new();
    match manifest.run() {
        Run::Program(program) => {
            said.push(format!(
                "Its program, {program}, runs on this PC as you, and can do anything you can."
            ));
        }
        Run::External => said.push(
            "It works with a program you run yourself, which runs as you and can do anything you can."
                .to_owned(),
        ),
        Run::Nothing => said.push("It has no program on this PC.".to_owned()),
    }
    if manifest.run() != Run::Nothing {
        said.push(
            "What you allow here is what Guesthouse hands it. It doesn't limit what its program can do on \
             this PC."
                .to_owned(),
        );
    }
    for capability in manifest.capabilities() {
        said.extend(permission_sentences(manifest, capability));
    }
    said
}

/// The same scope in the full consent and in an individual permission's details.
pub fn permission_sentences(manifest: &Manifest, capability: Capability) -> Vec<String> {
    let mut said = Vec::new();
    let what = capability.what_it_may_do();
    match capability {
        Capability::GuestPort => {
            let ports: Vec<String> = manifest.guest_ports.iter().map(|port| port.described()).collect();
            said.push(format!("It {what}, over {}.", and_list(&ports)));
        }
        Capability::UsbProvider => {
            said.push(format!("It {what}. No media, serial numbers or physical USB access are included."));
            said.extend(manifest.usb_profiles.iter().map(|p| p.description()));
        }
        Capability::UsbDevices => {
            let devices: Vec<String> = manifest.usb_devices.iter().map(|usb| usb.described()).collect();
            said.push(format!("It {what}: {}.", and_list(&devices)));
        }
        Capability::GuestInstall => {
            said.push(format!("It {what}."));
            said.extend(payload_sentences(manifest));
        }
        _ => said.push(format!("It {what}.")),
    }
    said
}

fn payload_sentences(manifest: &Manifest) -> Vec<String> {
    let Some(windows) = &manifest.guest.windows else { return Vec::new() };
    let mut said = Vec::new();
    if let Some(service) = &windows.service {
        said.push(format!("{service} runs as a Windows service, as {}.", windows.account().shown()));
    }
    if let Some(session) = &windows.session {
        said.push(format!("{session} runs as whoever signs in to Windows."));
    }
    if !windows.firewall.is_empty() {
        said.push(format!("Windows' firewall lets this PC reach {}.", and_list(&windows.firewall)));
    }
    for once in &windows.run_once {
        said.push(format!("It runs {} once, as SYSTEM, when it installs.", once.described()));
        if once.may_restart {
            said.push(format!(
                "{} may ask for Windows to restart, which Guesthouse leaves to you.",
                once.program
            ));
        }
    }
    said
}
