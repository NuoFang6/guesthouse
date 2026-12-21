//! What the host does for a plugin that asks: the machine's mirror, its vCPUs moved, the USB devices
//! of the plugin's list given to it or taken back, and its screen opened. The host checks each operation after
//! `serve.rs` checks the grant for this plugin and machine.
//!
//! The host does one at a time, on its one thread, so a plugin's requests are queued behind each
//! other's and QEMU's monitor has one client from here. A refusal, from QEMU, the kernel or the desktop,
//! is the answer, in words, and the plugin may ask again. A plugin makes at most [`MOST_ASKS`] of these
//! requests and its guest-port ones in a minute, which `serve.rs` counts, so a program that asks in a
//! loop can't keep QEMU's monitor or the desktop busy.
//!
//! - `watch-screen` connects to the machine's `mirror.sock` and hands the plugin that connection. The
//!   daemon serves it for a machine that runs a plugin granted it
//!   ([`super::super::machine::wants_mirror`]). The mirror has one client, and a new one takes the place
//!   of the old, so one plugin holds it at a time, for as long as its link lasts.
//! - `memory-status` reads this run's RAM and the latest guest sample.
//! - `move-vcpus` changes the placement of the running machine's threads.
//! - `usb-list`, `usb-attach` and `usb-detach` apply only to devices the manifest lists.
//!   One this PC is using goes only when the
//!   list names it by its product too, not by its maker alone, as the user agreed to that very device.
//! - `show-screen` starts the machine's screen, or brings the open one forward, as the app does, and
//!   has it fill a monitor when asked.

use super::super::link::Connection;
use super::Host;
use super::serve::shown;
use crate::machine::Kind;
use crate::screen::{Showing, start_showing};
use crate::usb::{UsbDevice, attach_usb, attached_usb, detach_usb, usb_devices};
use crate::vcpu_move::{Target, move_vcpus};
use guesthouse_frame_socket::MIRROR_SOCKET_NAME;
use guesthouse_plugins_core::UsbMatch;
use guesthouse_plugins_core::link::{Answer, Request, UsbDevice as ListedDevice};
use std::os::fd::AsFd;
use std::time::Duration;

/// The most requests a plugin makes that the host acts on, in any [`ASKS_WINDOW`].
pub(super) const MOST_ASKS: usize = 30;
const ASKS_WINDOW: Duration = Duration::from_secs(60);

impl Host<'_> {
    /// Does what the plugin asked, which the user granted it, and answers.
    pub(super) fn act(&mut self, id: &str, asked: u64, request: &Request) {
        let done = match request {
            Request::WatchScreen => return self.watch_screen(id, asked),
            Request::MemoryStatus => {
                self.memory_status().map(|memory| Answer { memory: Some(memory), ..Answer::done(asked) })
            }
            Request::MoveVcpus { to } => self.move_vcpus(to).map(|()| Answer::done(asked)),
            Request::UsbList => {
                self.usb_list(id).map(|devices| Answer { devices: Some(devices), ..Answer::done(asked) })
            }
            Request::UsbAttach { device } => self.usb_attach(id, device).map(|()| Answer::done(asked)),
            Request::UsbDetach { device } => self.usb_detach(id, device).map(|()| Answer::done(asked)),
            Request::ShowScreen { fullscreen, output } => {
                self.show_screen(*fullscreen, output.as_deref()).map(|()| Answer::done(asked))
            }
            Request::Subscribe { .. } | Request::GuestPort { .. } => {
                Err(format!("This Guesthouse can't do {} here.", request.kind()))
            }
        };
        let answer = done.unwrap_or_else(|said| Answer::refused(asked, said));
        self.send(id, &answer.packet());
    }

    /// Counts the request against the plugin's most in a minute.
    pub(super) fn within_asks(&mut self, id: &str) -> Result<(), String> {
        let now = self.context.clock.now();
        let Some(served) = self.plugins.get_mut(id) else { return Err("The plugin is gone.".to_owned()) };
        while served.asked.front().is_some_and(|at| now.saturating_sub(*at) >= ASKS_WINDOW) {
            served.asked.pop_front();
        }
        if served.asked.len() >= MOST_ASKS {
            return Err(format!(
                "The plugin asked for {MOST_ASKS} things in the last minute, which is the most \
                 Guesthouse does for one, so ask again in a moment."
            ));
        }
        served.asked.push_back(now);
        Ok(())
    }

    fn watch_screen(&mut self, id: &str, asked: u64) {
        let holder = self.plugins.iter().find(|(other, served)| {
            other.as_str() != id && served.link.as_ref().is_some_and(|link| link.watches_screen)
        });
        if let Some((_, served)) = holder {
            let said = format!(
                "{} watches the screen, and one plugin watches it at a time.",
                served.run.entry.manifest.name
            );
            return self.send(id, &Answer::refused(asked, said).packet());
        }
        let socket = self.context.run_folder(None).join(MIRROR_SOCKET_NAME);
        let mirror = match Connection::connect_without_waiting(&socket) {
            Ok(mirror) => mirror,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let said = "The machine's mirror didn't take the connection, so ask again in a moment.";
                return self.send(id, &Answer::refused(asked, said).packet());
            }
            Err(_) if self.machine.kind != Kind::Windows => {
                let said = "Only a Windows machine with GPU-PV has a screen to watch.";
                return self.send(id, &Answer::refused(asked, said).packet());
            }
            Err(_) => {
                let said = "The machine serves its mirror from its next start.";
                return self.send(id, &Answer::refused(asked, said).packet());
            }
        };
        let answer = Answer { resources: 1, ..Answer::done(asked) };
        self.send_with(id, &answer.packet(), &[mirror.as_fd()]);
        let Some(link) = self.plugins.get_mut(id).and_then(|served| served.link.as_mut()) else { return };
        link.watches_screen = true;
        self.log(id, "it was handed the machine's mirror");
    }

    fn move_vcpus(&self, to: &str) -> Result<(), String> {
        let Some(target) = Target::parse(to) else {
            return Err(format!("{} is not CPUs this PC could have.", shown(to)));
        };
        move_vcpus(self.context, &self.machine, &target).map(drop).map_err(|failure| failure.0)
    }

    fn usb_list(&self, id: &str) -> Result<Vec<ListedDevice>, String> {
        let list = self.usb_matches(id);
        let inside = attached_usb(self.context, &self.machine);
        let devices = usb_devices(self.context).into_iter().filter(|device| listed(list, device).is_some());
        Ok(devices
            .map(|device| ListedDevice {
                attached: inside.contains(&device.qemu_id()),
                id: device.qemu_id(),
                vendor: device.vendor,
                product: device.product,
                name: device.name,
            })
            .collect())
    }

    /// The plugged-in device with this id, which must be one the plugin's list matches, and the match.
    fn usb_device(&self, id: &str, word: &str) -> Result<(UsbDevice, UsbMatch), String> {
        let found = usb_devices(self.context).into_iter().find(|device| device.qemu_id() == word);
        let Some(device) = found else {
            return Err(format!("No USB device {} is plugged in.", shown(word)));
        };
        match listed(self.usb_matches(id), &device).cloned() {
            Some(listed) => Ok((device, listed)),
            None => Err(format!(
                "{} ({}:{}) is not on the plugin's list of USB devices.",
                device.name, device.vendor, device.product
            )),
        }
    }

    fn usb_attach(&self, id: &str, word: &str) -> Result<(), String> {
        let (device, listed) = self.usb_device(id, word)?;
        if attached_usb(self.context, &self.machine).contains(&device.qemu_id()) {
            return Ok(());
        }
        if !device.can_open(self.context) {
            return Err(format!(
                "This user cannot open {}. Attach it once on the machine's USB Devices card, which says \
                 how to let it.",
                device.name
            ));
        }
        if !device.roles.is_empty() && listed.pattern.ends_with(":*") {
            return Err(format!(
                "This PC is using {}: {}. The plugin's list names only its maker, {}, so Guesthouse \
                 gives the machine none of that maker's devices this PC is using.",
                device.name,
                device.roles.join(", "),
                listed.pattern
            ));
        }
        attach_usb(self.context, &self.machine, &device).map_err(|failure| failure.0)?;
        self.log(id, &format!("it gave the machine {}", device.qemu_id()));
        Ok(())
    }

    fn usb_detach(&self, id: &str, word: &str) -> Result<(), String> {
        let (device, _) = self.usb_device(id, word)?;
        if !attached_usb(self.context, &self.machine).contains(&device.qemu_id()) {
            return Ok(());
        }
        detach_usb(self.context, &self.machine, &device).map_err(|failure| failure.0)?;
        self.log(id, &format!("it took {} back from the machine", device.qemu_id()));
        Ok(())
    }

    fn usb_matches(&self, id: &str) -> &[UsbMatch] {
        self.plugins.get(id).map_or(&[], |served| &served.run.entry.manifest.usb_devices)
    }

    fn show_screen(&self, fullscreen: bool, output: Option<&str>) -> Result<(), String> {
        if output.is_some() && !fullscreen {
            return Err("output names the monitor the screen fills, so it comes with fullscreen.".to_owned());
        }
        let showing = Showing { fullscreen, output: output.map(str::to_owned) };
        start_showing(self.context, &self.machine.id, None, &showing).map_err(|failure| failure.0)
    }
}

/// The match on the plugin's list that the device is, if any.
fn listed<'a>(list: &'a [UsbMatch], device: &UsbDevice) -> Option<&'a UsbMatch> {
    let vendor = u16::from_str_radix(&device.vendor, 16).ok()?;
    let product = u16::from_str_radix(&device.product, 16).ok()?;
    list.iter().find(|usb| usb.matches(vendor, product))
}
