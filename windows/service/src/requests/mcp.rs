//! Per-machine MCP consent (`mcp.json`) and launching the headless local screen helper.

use super::{Service, Work, no_machine};
use crate::store::Store;
use guesthouse_control::{Answer, vm_id};
use guesthouse_host_windows::machine::Guest;
use guesthouse_host_windows::record::Record;
use serde::{Deserialize, Serialize};
use std::fs;

/// In the machine's own folder, where it stays wherever its disks go.
pub(crate) const MCP_FILE: &str = "mcp.json";

#[derive(Default, Serialize, Deserialize)]
struct McpSwitch {
    #[serde(default)]
    allow_mcp: bool,
}

/// Reads whether `name` allows MCP control from `mcp.json` beside its settings (off by default).
pub fn read_allow_mcp(store: &Store, name: &str) -> bool {
    let path = store.folder(name).join(MCP_FILE);
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<McpSwitch>(&s).ok())
        .is_some_and(|m| m.allow_mcp)
}

fn write_allow_mcp(store: &Store, name: &str, on: bool) -> Result<(), String> {
    let path = store.folder(name).join(MCP_FILE);
    if !on {
        return fs::remove_file(&path)
            .or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
            .map_err(|e| format!("{}: {e}", path.display()));
    }
    guesthouse_basics::json_file::write_json(&path, &McpSwitch { allow_mcp: true })
        .map_err(|e| format!("{}: {e}", path.display()))
}

impl<W: Work> Service<W> {
    pub(super) fn set_allow_mcp(&self, asked: &str, on: bool) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        if let Err(reason) = write_allow_mcp(&self.machines.store, &name, on) {
            return Answer::Refused { reason };
        }
        if let Some(entry) = self.machines.lock().get_mut(&name) {
            entry.allow_mcp = on;
        }
        Answer::Ok
    }

    pub(super) fn mcp_screen(&self, asked: &str) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        let (running, allowed) = {
            let entries = self.machines.lock();
            let Some(entry) = entries.get(&name) else { return no_machine(asked) };
            (entry.stop.is_some(), entry.allow_mcp)
        };
        if !allowed {
            return Answer::Refused {
                reason: format!(
                    "MCP control is off for {name}. Turn on Allow MCP control in {name}'s settings."
                ),
            };
        }
        if !running {
            return Answer::Refused { reason: format!("{name} isn't running.") };
        }
        let record = Record::load(&self.machines.store.disk(&name)).unwrap_or_default();
        let linux = record.guest == Guest::Linux;
        if !linux && !record.installed && !self.is_on_own_vmm(&name) {
            return Answer::Refused {
                reason: format!("{name} is still setting Windows up; its screen isn't ready yet."),
            };
        }
        let card = self.viewer_card(&name);
        match self.work.open_mcp_screen(&vm_id(&name), &name, linux, card.as_deref()) {
            Ok(pipe) => Answer::McpScreen { pipe },
            Err(reason) => Answer::Refused { reason },
        }
    }

    pub(super) fn capture_preview(&self, asked: &str) -> Answer {
        let Some(name) = self.machines.find(asked) else { return no_machine(asked) };
        let running = {
            let entries = self.machines.lock();
            entries.get(&name).is_some_and(|e| e.stop.is_some())
        };
        if !running {
            return Answer::Refused { reason: format!("{name} isn't running.") };
        }
        let record = Record::load(&self.machines.store.disk(&name)).unwrap_or_default();
        let linux = record.guest == Guest::Linux;
        if !linux && !record.installed && !self.is_on_own_vmm(&name) {
            return Answer::Refused {
                reason: format!("{name} is still setting Windows up; its screen isn't ready yet."),
            };
        }
        let card = self.viewer_card(&name);
        match self.work.capture_preview(&vm_id(&name), &name, linux, card.as_deref()) {
            Ok(()) => Answer::Ok,
            Err(reason) => Answer::Refused { reason },
        }
    }
}
