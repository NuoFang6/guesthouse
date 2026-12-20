//! What Guesthouse sends a plugin: its hello, answers, the events the plugin subscribed to, its settings
//! when the user changes one, and a capability the user took back.

use super::{LINK_VERSION, LinkProblem, check_version, malformed, open, packet, read};
use crate::setting::SettingValue;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

/// What happens to a machine, in the order a start, a restart and a stop go through it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EventKind {
    /// QEMU is up for the machine.
    QemuUp,
    /// The start ran QEMU again, as a start can while it sets the machine up.
    QemuReplaced,
    /// The guest agent answers.
    AgentReady,
    /// The machine is up as it will stay, its start done.
    StartFinished,
    GuestRestarting,
    SignedIn,
    NobodySignedIn,
    Stopping,
    /// The machine is off, with the reason in words.
    Stopped,
}

impl EventKind {
    pub const ALL: [Self; 9] = [
        Self::QemuUp,
        Self::QemuReplaced,
        Self::AgentReady,
        Self::StartFinished,
        Self::GuestRestarting,
        Self::SignedIn,
        Self::NobodySignedIn,
        Self::Stopping,
        Self::Stopped,
    ];

    pub fn word(self) -> &'static str {
        match self {
            Self::QemuUp => "qemu-up",
            Self::QemuReplaced => "qemu-replaced",
            Self::AgentReady => "agent-ready",
            Self::StartFinished => "start-finished",
            Self::GuestRestarting => "guest-restarting",
            Self::SignedIn => "signed-in",
            Self::NobodySignedIn => "nobody-signed-in",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
        }
    }

    pub fn from_word(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.word() == word)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    pub id: String,
    pub name: String,
    /// `windows`, `ubuntu`, `macos`, `android` or `plain`.
    pub os: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub plugin: String,
    pub machine: Machine,
    /// The capabilities the plugin may use, by their words.
    pub granted: Vec<String>,
    /// Every setting's value now, by key.
    pub settings: BTreeMap<String, SettingValue>,
    /// Per-start guest authentication key, only for an approved Windows component.
    pub key: Option<String>,
}

/// A USB device plugged into this PC that the plugin's list matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbDevice {
    /// The id `usb-attach` and `usb-detach` take, as `usb-list` reports it.
    pub id: String,
    pub vendor: String,
    pub product: String,
    pub name: String,
    pub attached: bool,
}

/// Figures observed on the host. Boot RAM is the allocation for this run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostMemory {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub boot_bytes: u64,
}

/// Only the guest OS reports these figures. Age is measured from the start of the query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestMemory {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub age_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryStatus {
    pub host: HostMemory,
    /// Absent when there is no recent reading from this guest.
    pub guest: Option<GuestMemory>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answer {
    /// The `id` of the request it answers.
    pub id: u64,
    pub ok: bool,
    /// In words, when `ok` is false. Empty otherwise.
    pub error: String,
    /// Number of resources attached by the host transport. The v1 wire name remains `fds`.
    pub resources: u32,
    /// Only an answer to `guest-port` for a TCP port has it: the port on this PC's loopback.
    pub port: Option<u16>,
    /// Only an answer to `usb-list` has them.
    pub devices: Option<Vec<UsbDevice>>,
    /// Only a successful answer to `memory-status` has this.
    pub memory: Option<MemoryStatus>,
}

impl Answer {
    pub fn done(id: u64) -> Self {
        Self { id, ok: true, ..Self::default() }
    }

    pub fn refused(id: u64, error: impl Into<String>) -> Self {
        Self { id, ok: false, error: error.into(), ..Self::default() }
    }

    pub fn packet(&self) -> Vec<u8> {
        let mut value = json!({"t": "answer", "id": self.id, "ok": self.ok});
        if !self.ok {
            value["error"] = json!(self.error);
        }
        if self.resources > 0 {
            value["fds"] = json!(self.resources);
        }
        if let Some(port) = self.port {
            value["port"] = json!(port);
        }
        if let Some(devices) = &self.devices {
            value["devices"] = json!(devices);
        }
        if let Some(memory) = &self.memory {
            value["memory"] = json!(memory);
        }
        packet(&value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub kind: EventKind,
    /// Only `stopped` has one.
    pub reason: Option<String>,
}

impl Event {
    pub fn packet(&self) -> Vec<u8> {
        let mut value = json!({"t": "event", "kind": self.kind});
        if let Some(reason) = &self.reason {
            value["reason"] = json!(reason);
        }
        packet(&value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuesthouseMessage {
    Hello(Hello),
    Answer(Answer),
    Event(Event),
    /// Metadata only. An empty group ends the previous selection.
    UsbGroup(crate::usb::Group),
    /// Every setting's value, after the user changed one.
    Settings(BTreeMap<String, SettingValue>),
    /// The user took back a capability, by its word. Guesthouse refuses what needs it from now on.
    Revoked(String),
    /// A type this build doesn't know.
    Other(String),
}

impl Hello {
    pub fn packet(&self) -> Vec<u8> {
        let mut value = json!({
            "t": "hello",
            "v": LINK_VERSION,
            "plugin": self.plugin,
            "machine": self.machine,
            "granted": self.granted,
            "settings": self.settings,
        });
        if let Some(key) = &self.key {
            value["key"] = json!(key);
        }
        packet(&value)
    }
}

pub fn settings_packet(settings: &BTreeMap<String, SettingValue>) -> Vec<u8> {
    packet(&json!({"t": "settings", "settings": settings}))
}

pub fn revoked_packet(capability: &str) -> Vec<u8> {
    packet(&json!({"t": "revoked", "capability": capability}))
}

#[derive(Deserialize)]
struct RawHello {
    v: u64,
    plugin: String,
    machine: Machine,
    granted: Vec<String>,
    settings: BTreeMap<String, SettingValue>,
    #[serde(default)]
    key: Option<String>,
}

#[derive(Deserialize)]
struct RawAnswer {
    id: u64,
    ok: bool,
    #[serde(default)]
    error: String,
    #[serde(default)]
    fds: u32,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    devices: Option<Vec<UsbDevice>>,
    #[serde(default)]
    memory: Option<MemoryStatus>,
}

#[derive(Deserialize)]
struct RawEvent {
    kind: EventKind,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
struct RawSettings {
    settings: BTreeMap<String, SettingValue>,
}

#[derive(Deserialize)]
struct RawRevoked {
    capability: String,
}

/// Reads one packet from Guesthouse, for a plugin's program.
pub fn parse_guesthouse_packet(packet: &[u8]) -> Result<GuesthouseMessage, LinkProblem> {
    let (kind, value) = open(packet)?;
    let k = kind.as_str();
    Ok(match k {
        "hello" => {
            let hello: RawHello = read(k, value)?;
            check_version(hello.v)?;
            GuesthouseMessage::Hello(Hello {
                plugin: hello.plugin,
                machine: hello.machine,
                granted: hello.granted,
                settings: hello.settings,
                key: hello.key,
            })
        }
        "answer" => {
            let answer: RawAnswer = read(k, value)?;
            if !answer.ok && answer.error.is_empty() {
                return Err(malformed(k, "a refusal says why, in error"));
            }
            if answer.memory.is_some()
                && (!answer.ok || answer.fds != 0 || answer.port.is_some() || answer.devices.is_some())
            {
                return Err(malformed(k, "memory comes alone in a successful answer"));
            }
            GuesthouseMessage::Answer(Answer {
                id: answer.id,
                ok: answer.ok,
                error: answer.error,
                resources: answer.fds,
                port: answer.port,
                devices: answer.devices,
                memory: answer.memory,
            })
        }
        "usb-group" => {
            let mut value = value;
            if let Some(fields) = value.as_object_mut() {
                fields.remove("t");
            }
            let group: crate::usb::Group = read(k, value)?;
            group.check().map_err(|problem| malformed(k, problem))?;
            GuesthouseMessage::UsbGroup(group)
        }
        "event" => {
            let event: RawEvent = read(k, value)?;
            GuesthouseMessage::Event(Event { kind: event.kind, reason: event.reason })
        }
        "settings" => GuesthouseMessage::Settings(read::<RawSettings>(k, value)?.settings),
        "revoked" => GuesthouseMessage::Revoked(read::<RawRevoked>(k, value)?.capability),
        _ => GuesthouseMessage::Other(kind),
    })
}

/// Decode a complete v1 message and its associated resources as one delivery. The
/// transport supplies its own owned resource type. On error nothing is returned,
/// so an adapter can use normal drop semantics to release mismatched resources.
pub fn parse_delivery<R>(
    packet: &[u8],
    resources: Vec<R>,
) -> Result<(GuesthouseMessage, Vec<R>), LinkProblem> {
    let message = parse_guesthouse_packet(packet)?;
    let count = match &message {
        GuesthouseMessage::Answer(answer) if answer.ok => answer.resources,
        GuesthouseMessage::Answer(answer) if answer.resources != 0 => {
            return Err(malformed("answer", "a refusal cannot deliver resources"));
        }
        _ => 0,
    };
    if usize::try_from(count) != Ok(resources.len()) {
        return Err(malformed(
            "delivery",
            format!("expected {count} resources, received {}", resources.len()),
        ));
    }
    Ok((message, resources))
}
