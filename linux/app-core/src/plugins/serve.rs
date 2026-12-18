//! A plugin's link, from the host's side: who may connect, the hellos, and the answer to each request.
//!
//! Only this user may connect, as the kernel says of the peer, and for a plugin whose program the host
//! started, only that program or one it started, by their process group, so no other program of the
//! user's takes a plugin's place while its own starts again. A connection says who it is within a few
//! seconds, as the plugin of this socket, before anything is sent to it. Then it gets the host's hello:
//! the machine, what the user granted the plugin here, and its settings. A request for a capability the
//! user didn't grant is refused, which doesn't end the link, and every request but `subscribe` counts
//! towards the plugin's most in a minute, as each reaches QEMU's monitor or the desktop. A guest port
//! comes as `ports.rs` makes it: a TCP port's answer says which loopback port reaches it, and a serial
//! port's brings the connection to it. Every other request is `requests.rs`'s.

use super::super::events::present;
use super::super::link::Received;
use super::super::machine::os_word;
use super::super::payloads::read_key;
use super::super::ports::{NEXT_START, left_out, loopback_port, open_serial, plan, started_ports};
use super::super::state::Said;
use super::{Host, Link, Served};
use guesthouse_plugins_core::link::{
    Answer, EventKind, Hello, LinkProblem, Machine as LinkMachine, PluginMessage, Request,
    parse_plugin_packet,
};
use guesthouse_plugins_core::{Capability, PortKind};
use rustix::process::{Pid, getpgid};
use std::collections::BTreeSet;
use std::os::fd::AsFd;
use std::time::Duration;

/// How long a connection has to say who it is.
const HELLO_WAIT: Duration = Duration::from_secs(5);
/// Connections that haven't said who they are, for one plugin, at once.
const MOST_WAITING: usize = 4;
/// Packets read from one link in one turn, so one busy plugin can't keep the others waiting.
const MOST_PACKETS_A_TURN: usize = 64;

impl Host<'_> {
    pub(super) fn serve(&mut self, id: &str, now: Duration) {
        self.take_connections(id, now);
        self.hear_hellos(id, now);
        self.hear_link(id);
    }

    /// Whether a connection's peer may speak for this plugin.
    fn may_connect(&self, served: &Served, pid: u32, uid: u32) -> Result<(), &'static str> {
        if uid != self.uid {
            return Err("another user's process connected, and was refused");
        }
        if served.program().is_none() {
            return Ok(());
        }
        let group = Pid::from_raw(pid as i32).and_then(|pid| getpgid(Some(pid)).ok());
        let own = served.companion.as_ref().map(|companion| companion.pid);
        match (group, own) {
            (Some(group), Some(own)) if group.as_raw_nonzero().get() as u32 == own => Ok(()),
            _ => Err("a process that isn't its program connected, and was refused"),
        }
    }

    fn take_connections(&mut self, id: &str, now: Duration) {
        loop {
            let Some(served) = self.plugins.get(id) else { return };
            let Some(listener) = &served.listener else { return };
            let (peer, connection) = match listener.accept() {
                Ok(Some(taken)) => taken,
                Ok(None) => return,
                Err(error) => return self.log(id, &format!("its socket failed: {error}")),
            };
            if let Err(why) = self.may_connect(served, peer.pid, peer.uid) {
                self.log(id, why);
                continue;
            }
            let served = self.plugins.get_mut(id).expect("served");
            if served.waiting.len() < MOST_WAITING {
                served.waiting.push((connection, now + HELLO_WAIT));
            }
        }
    }

    /// The first packet on each new connection must be the plugin's hello, with its own id. The first
    /// connection that says so has the link while it lasts.
    fn hear_hellos(&mut self, id: &str, now: Duration) {
        let Some(served) = self.plugins.get_mut(id) else { return };
        let mut heard = None;
        let mut refused = Vec::new();
        for (connection, until) in std::mem::take(&mut served.waiting) {
            match connection.receive() {
                Ok(Received::Nothing) if until > now => served.waiting.push((connection, until)),
                Ok(Received::Nothing) => refused.push("a connection said nothing in time".to_owned()),
                Ok(Received::Packet(packet)) => match parse_plugin_packet(&packet) {
                    Ok(PluginMessage::Hello { plugin }) if plugin == id && heard.is_none() => {
                        heard = Some(connection)
                    }
                    Ok(PluginMessage::Hello { plugin }) if plugin != id => {
                        refused.push(format!("a connection said it was {}, and was refused", shown(&plugin)));
                    }
                    Ok(PluginMessage::Hello { .. }) => {
                        refused.push("a second connection was refused".to_owned())
                    }
                    Ok(_) => refused.push("a connection spoke before its hello, and was refused".to_owned()),
                    Err(problem) => refused.push(format!("a connection sent {problem}, and was refused")),
                },
                Ok(Received::Gone) | Err(_) => {}
            }
        }
        let linked = served.link.is_some();
        for why in refused {
            self.log(id, &why);
        }
        let Some(connection) = heard else { return };
        if linked {
            return self.log(id, "a second connection was refused while the first is open");
        }
        let served = self.plugins.get_mut(id).expect("served");
        served.link = Some(Link {
            connection,
            subscribed: BTreeSet::new(),
            watches_screen: false,
            provider: served
                .run
                .granted
                .contains(&Capability::UsbProvider)
                .then(super::provider::Session::new),
        });
        served.state.connected = true;
        let hello = Hello {
            plugin: id.to_owned(),
            machine: LinkMachine {
                id: self.machine.id.clone(),
                name: self.machine.name.clone(),
                os: os_word(&self.machine).to_owned(),
            },
            granted: served.run.granted.iter().map(|capability| capability.word().to_owned()).collect(),
            settings: served.run.settings.clone(),
            key: if served.run.granted.contains(&Capability::GuestInstall) {
                read_key(&self.notes, id)
            } else {
                None
            },
        };
        self.send(id, &hello.packet());
        self.log(id, "its program connected");
    }

    fn hear_link(&mut self, id: &str) {
        for _ in 0..MOST_PACKETS_A_TURN {
            let Some(link) = self.plugins.get(id).and_then(|served| served.link.as_ref()) else { return };
            match link.connection.receive() {
                Ok(Received::Nothing) => return,
                Ok(Received::Packet(packet)) => self.hear(id, &packet),
                Ok(Received::Gone) | Err(_) => {
                    let served = self.plugins.get_mut(id).expect("served");
                    served.link = None;
                    served.state.connected = false;
                    return self.log(id, "its program's link closed");
                }
            }
        }
    }

    fn hear(&mut self, id: &str, packet: &[u8]) {
        match parse_plugin_packet(packet) {
            Ok(PluginMessage::Status { level, text }) => {
                if let Some(served) = self.plugins.get_mut(id) {
                    served.state.said = Some(Said { level, text });
                }
            }
            Ok(PluginMessage::Request { id: asked, request }) => self.answer(id, asked, &request),
            Ok(PluginMessage::UnknownRequest { id: asked, kind }) => {
                let said = format!("This Guesthouse doesn't know the request {}.", shown(&kind));
                self.send(id, &Answer::refused(asked, said).packet());
            }
            Ok(PluginMessage::Hello { .. } | PluginMessage::Other(_)) => {}
            Err(problem) => self.refuse_unread(id, packet, &problem),
        }
    }

    /// A packet that couldn't be read is answered when it has an id to answer, so its program isn't left
    /// waiting, and logged either way.
    fn refuse_unread(&mut self, id: &str, packet: &[u8], problem: &LinkProblem) {
        self.log(id, &format!("its program sent {problem}"));
        let asked = serde_json::from_slice::<serde_json::Value>(packet)
            .ok()
            .and_then(|value| value.get("id").and_then(serde_json::Value::as_u64));
        if let Some(asked) = asked {
            let said = format!("Guesthouse could not read it: {problem}.");
            self.send(id, &Answer::refused(asked, said).packet());
        }
    }

    fn answer(&mut self, id: &str, asked: u64, request: &Request) {
        let Some(served) = self.plugins.get_mut(id) else { return };
        let capability = request.capability();
        if !served.run.granted.contains(&capability) {
            let said = format!("The plugin was not granted {} on this machine.", capability.word());
            return self.send(id, &Answer::refused(asked, said).packet());
        }
        if let Request::Subscribe { kinds } = request {
            return self.subscribe(id, asked, kinds);
        }
        // Each of the others reaches QEMU's monitor or the desktop, a guest port's too.
        if let Err(said) = self.within_asks(id) {
            return self.send(id, &Answer::refused(asked, said).packet());
        }
        match request {
            Request::GuestPort { name } => self.give_port(id, asked, name),
            _ => self.act(id, asked, request),
        }
    }

    fn subscribe(&mut self, id: &str, asked: u64, kinds: &[String]) {
        let mut wanted = BTreeSet::new();
        for word in kinds {
            let Some(kind) = EventKind::from_word(word) else {
                let said = format!("{} is not an event this Guesthouse sends.", shown(word));
                return self.send(id, &Answer::refused(asked, said).packet());
            };
            wanted.insert(kind);
        }
        if let Some(link) = self.plugins.get_mut(id).and_then(|served| served.link.as_mut()) {
            link.subscribed.extend(wanted.iter().copied());
        }
        self.send(id, &Answer::done(asked).packet());
        let now: Vec<_> = self.look.as_ref().map(present).unwrap_or_default();
        for event in now.into_iter().filter(|event| wanted.contains(&event.kind)) {
            self.send(id, &event.packet());
        }
    }
}

impl Host<'_> {
    /// One of the plugin's guest ports, as this start of the machine has it: only a port the start
    /// gave QEMU for this plugin, as it is declared now.
    fn give_port(&mut self, id: &str, asked: u64, name: &str) {
        let Some(served) = self.plugins.get(id) else { return };
        let Some(port) = served.run.entry.manifest.guest_port(name).cloned() else {
            let said = format!("The plugin declares no guest port called {}.", shown(name));
            return self.send(id, &Answer::refused(asked, said).packet());
        };
        let started = started_ports(&self.notes);
        let Some(mine) = started.iter().find(|planned| planned.plugin == id && planned.port == port) else {
            let planned = plan(self.plugins.values().map(|served| &served.run));
            let held = |planned: &[_]| left_out(planned, id, &port);
            let said = match port.guest {
                Some(guest) if started.iter().any(|other| other.port.guest == Some(guest)) => held(&started),
                _ if !planned.iter().any(|planned| planned.plugin == id && planned.port == port) => {
                    held(&planned)
                }
                _ => NEXT_START.to_owned(),
            };
            return self.send(id, &Answer::refused(asked, said).packet());
        };
        match (port.kind, port.guest) {
            (PortKind::Tcp, Some(guest)) => match loopback_port(self.context, &self.machine, guest) {
                Ok(loopback) => {
                    let answer = Answer { port: Some(loopback), ..Answer::done(asked) };
                    self.send(id, &answer.packet());
                }
                Err(said) => self.send(id, &Answer::refused(asked, said).packet()),
            },
            _ => match open_serial(self.context, &self.machine, mine) {
                Ok(fd) => {
                    let answer = Answer { resources: 1, ..Answer::done(asked) };
                    self.send_with(id, &answer.packet(), &[fd.as_fd()]);
                }
                Err(said) => self.send(id, &Answer::refused(asked, said).packet()),
            },
        }
    }
}

pub(super) fn shown(word: &str) -> String {
    format!("\"{}\"", guesthouse_basics::text::shown(word, false))
}
