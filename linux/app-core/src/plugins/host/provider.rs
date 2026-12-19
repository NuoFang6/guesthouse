//! Only the local Guesthouse UI may submit a decision. The plugin socket
//! has no request for starting a group, listing devices or choosing a source.
use super::{Host, Listener};
use crate::plugins::FOLDER;
use crate::plugins::link::Received;
use crate::plugins::provider::{CONTROL, Decision, Offer, Pick, fits};
use crate::random::random_hex;
use crate::tasks::State;
use crate::usb::{Found, ReadOnlySelection, UsbDevice, checked_attached_usb, usb_devices};
use guesthouse_plugins_core::usb::{Group, Member};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::time::Duration;

const MAX_WAITING: usize = 4;
/// Why a group ended when the VM did, or started again.
const VM_RESTARTED: &str = "The VM stopped or restarted.";

pub(super) struct Session {
    generation: String,
    active: Option<Active>,
    /// Why the last group ended by itself, for the app to say. A stop the user chose has none.
    ended: Option<&'static str>,
}

struct Active {
    group: Group,
    selected: Vec<ReadOnlySelection>,
    ids: Vec<String>,
}

impl Session {
    pub(super) fn new() -> Self {
        Self { generation: random_hex::<16>(), active: None, ended: None }
    }
    fn end(&mut self, why: Option<&'static str>) -> Option<Vec<u8>> {
        self.generation = random_hex::<16>();
        let mut group = self.active.take()?.group;
        self.ended = why;
        group.members.clear();
        Some(group.packet())
    }
}

fn key(machine: &str, id: &str, profile: &str) -> String {
    let digest = Sha256::digest(format!("usb-profile\0{machine}\0{id}\0{profile}"));
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}

fn select(
    picks: &[Pick],
    devices: &[UsbDevice],
    attached: &BTreeSet<String>,
    mut group: Group,
) -> Option<Active> {
    let mut selected = Vec::new();
    let mut ids = Vec::new();
    for pick in picks {
        let device = devices.iter().find(|device| pick.matches(device))?;
        let mut selection = ReadOnlySelection::select(device);
        let info = selection.refresh(devices, Some(attached))?;
        group.members.push(Member {
            role: pick.role,
            vendor: info.vendor,
            product: info.product,
            interface_classes: info.interface_classes,
        });
        ids.push(pick.id.clone());
        selected.push(selection);
    }
    Some(Active { group, selected, ids })
}

impl Host<'_> {
    fn running(&self) -> bool {
        self.look.as_ref().is_some_and(|look| look.state == State::Running && look.qemu.is_some())
    }

    pub(super) fn offers(&self) -> BTreeMap<String, Offer> {
        if self.usb_listener.is_none() || !self.running() {
            return BTreeMap::new();
        }
        self.plugins
            .iter()
            .filter_map(|(id, served)| {
                let session = served.link.as_ref()?.provider.as_ref()?;
                Some((
                    id.clone(),
                    Offer {
                        generation: session.generation.clone(),
                        profiles: served.run.entry.manifest.usb_profiles.clone(),
                        active: session.active.as_ref().map(|a| a.group.profile.clone()),
                        busy: session.active.as_ref().map(|a| a.ids.clone()).unwrap_or_default(),
                        ended: session.ended.map(str::to_owned),
                    },
                ))
            })
            .collect()
    }

    fn accept_decision(&mut self, d: Decision) -> Option<()> {
        if d.machine != self.machine.id || !self.running() {
            return None;
        }
        let served = self.plugins.get_mut(&d.plugin)?;
        let session = served.link.as_mut()?.provider.as_mut()?;
        if d.generation != session.generation {
            return None;
        }
        let packet = if let Some(profile) = d.profile {
            if session.active.is_some() {
                return None;
            }
            let schema = served.run.entry.manifest.usb_profiles.iter().find(|p| p.id == profile)?;
            if !fits(schema, &d.picks) {
                return None;
            }
            let group =
                Group { key: key(&self.machine.id, &d.plugin, &profile), profile, members: Vec::new() };
            let attached = checked_attached_usb(self.context, &self.machine)?;
            let active = select(&d.picks, &usb_devices(self.context), &attached, group)?;
            let packet = active.group.packet();
            session.generation = random_hex::<16>();
            session.active = Some(active);
            session.ended = None;
            packet
        } else {
            if !d.picks.is_empty() {
                return None;
            }
            let packet = session.end(None)?;
            session.ended = None;
            packet
        };
        self.send(&d.plugin, &packet);
        self.plugins.get(&d.plugin)?.link.as_ref().map(|_| ())
    }

    /// Invalidate outstanding UI decisions on a new boot, even for an idle provider. A group ends
    /// only when a member is known to be gone or attached. A monitor that doesn't answer keeps it, and
    /// the next look checks again.
    pub(super) fn check_usb(&mut self, reset: bool) {
        let mut inventory = None;
        let mut ended = Vec::new();
        for (id, served) in &mut self.plugins {
            let Some(session) = served.link.as_mut().and_then(|l| l.provider.as_mut()) else { continue };
            let why = if reset {
                Some(VM_RESTARTED)
            } else {
                session.active.as_mut().and_then(|active| {
                    let (devices, attached) = inventory.get_or_insert_with(|| {
                        (usb_devices(self.context), checked_attached_usb(self.context, &self.machine))
                    });
                    active.selected.iter_mut().find_map(|s| match s.look(devices, attached.as_ref()) {
                        Found::Ended(why) => Some(why.reason()),
                        Found::Here(_) | Found::Unknown => None,
                    })
                })
            };
            if let Some(why) = why
                && let Some(packet) = session.end(Some(why))
            {
                ended.push((id.clone(), packet));
            }
        }
        for (id, packet) in ended {
            self.send(&id, &packet);
        }
    }

    pub(super) fn control(&mut self, now: Duration) {
        if !self.plugins.values().any(|p| p.link.as_ref().is_some_and(|l| l.provider.is_some())) {
            self.usb_listener = None;
            self.usb_waiting.clear();
            return;
        }
        if self.usb_listener.is_none() {
            self.usb_listener = Listener::bind(&self.notes.join(FOLDER).join(CONTROL)).ok();
        }
        let Some(listener) = self.usb_listener.as_ref() else { return };
        for _ in self.usb_waiting.len()..MAX_WAITING {
            let Ok(Some((peer, connection))) = listener.accept() else { break };
            if peer.uid != self.uid {
                continue;
            }
            let exe = self.context.processes.join(peer.pid.to_string()).join("exe");
            let Ok(client) = fs::metadata(exe) else { continue };
            let Ok(app) = fs::metadata(self.context.paths.binary("guesthouse")) else { continue };
            if (client.dev(), client.ino()) == (app.dev(), app.ino()) {
                self.usb_waiting.push((connection, now + Duration::from_secs(1)));
            }
        }
        let mut requests = Vec::new();
        for (connection, deadline) in std::mem::take(&mut self.usb_waiting) {
            match connection.receive() {
                Ok(Received::Nothing) if now < deadline => self.usb_waiting.push((connection, deadline)),
                Ok(Received::Packet(packet)) => requests.push((connection, packet)),
                _ => {}
            }
        }
        if !requests.is_empty() {
            // Honour a disable, binary replacement or a VM restart before a queued click.
            self.reconcile();
            self.look_again();
            for (connection, packet) in requests {
                let accepted =
                    serde_json::from_slice(&packet).ok().and_then(|d| self.accept_decision(d)).is_some();
                self.write();
                let _ = connection.send(if accepted { b"ok" } else { b"stale" }, &[]);
            }
        }
    }
}
