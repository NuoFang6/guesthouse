//! What a running Windows guest says about itself, through its agent and `guest/windows/report.ps1`: the logs
//! Guesthouse's guest pieces write, display events, the adapter, the build, and whether a dump was
//! written. Text only, in the agent's answer size and a time limit, and a guest that doesn't answer
//! only costs this part.
//!
//! A Linux guest has no agent the host can ask over the same channel, so nothing comes from inside
//! one here. Android has none either, and its logcat, which it writes to a console of its own, goes
//! in with the run's logs instead.

use super::{Collection, Request};
use crate::agent::guest_script;
use crate::context::Context;
use crate::machine::{Kind, Machine};
use crate::processes::running_machine;
use crate::slots;
use guesthouse_report_core::guest_answer::read_answer;
pub(super) use guesthouse_report_core::guest_answer::{GUEST_PC_MARK, GUEST_USER_MARK};

const SCRIPT: &str = "report.ps1";
/// Long enough for the event log on a slow guest, short enough not to hold up a report for long.
const SECONDS: u64 = 30;
const ANDROID_LOGCAT: &str = "Android has no agent to ask. What its logcat wrote, errors and crashes from every \
                              app, is with the run's logs as logcat.log.";
const NEEDS_RUNNING: &str = "Logs from inside the guest need the machine running, so there are none here.";

pub fn collect(context: &Context, machine: &Machine, request: &Request, found: &mut Collection) {
    let running = running_machine(context, machine);
    found.machine_running = running.is_some();
    if !request.guest_logs {
        found.notes.push("Logs from inside the guest were left out, as asked.".to_owned());
        return;
    }
    if machine.android() {
        found.notes.push(ANDROID_LOGCAT.to_owned());
        return;
    }
    if machine.kind == Kind::Linux || machine.kind == Kind::Plain {
        found.notes.push(format!(
            "A {} has no agent to ask, so there are no logs from inside it.",
            machine.kind_name()
        ));
        return;
    }
    let Some((slot, _)) = running else {
        found.notes.push(NEEDS_RUNNING.to_owned());
        return;
    };
    let script = match guest_script(context, SCRIPT) {
        Ok(script) => script,
        Err(failure) => {
            found.miss(
                "guest/",
                &format!("the guest's report script could not be read: {}", failure.0),
                None,
            );
            return;
        }
    };
    let said = context.ask_guest(machine, &script, SECONDS, Some(slots::number(slot)));
    add_answer(found, &said);
}

/// The guest's answer, with its names taken out, as files under `guest/`.
fn add_answer(found: &mut Collection, said: &str) {
    if said.trim().is_empty() {
        found.miss("guest/", &format!("the guest's agent gave no answer in {SECONDS} seconds"), None);
        return;
    }
    let answer = read_answer(said);
    for (name, text) in answer.without_names() {
        found.add(&format!("guest/{name}"), text);
    }
    if !answer.whole {
        found.notes.push("The guest's answer stopped before its end, so part of it is missing.".to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::stand_in::ScriptedAgent;
    use crate::testing::{Scratch, scratch_context};
    use std::sync::Arc;

    const ANSWER: &str = "=== names\r\nDESKTOP-QUILL7\r\nquillon\r\nquillon\r\nGuest\r\n\
                          === log nv-files.log\r\nplaced 41 files for quillon\r\n\
                          === log ../../evil\r\nnope\r\n\
                          === events\r\n2026-11-17T10:00:00 Display 4101 Warning: the driver stopped responding\r\n\
                          === windows\r\nMicrosoft Windows 11 Pro 10.0.26100.2314\r\n\
                          === dumps\r\nC:\\Windows\\Minidump\\111726-01.dmp, 2026-11-17T10:00:01, 1234 bytes\r\n\
                          === end\r\n";

    #[test]
    fn an_answer_cut_short_says_so() {
        let mut found = Collection::default();
        add_answer(&mut found, "=== names\nPC\n=== events\nhalf a li");
        assert_eq!(found.names().collect::<Vec<_>>(), ["guest/events.txt"]);
        assert!(found.notes.iter().any(|note| note.contains("stopped before its end")));
    }

    #[test]
    fn the_guests_names_are_taken_out() {
        let mut found = Collection::default();
        add_answer(&mut found, ANSWER);
        let all: String = found.items.iter().map(|item| item.text.as_str()).collect();
        assert!(!all.contains("quillon") && !all.contains("DESKTOP-QUILL7"), "{all}");
        assert!(all.contains("placed 41 files for <guest-user>"));
        assert!(!all.contains("<guest-user>-user"), "a built-in account's name isn't taken out of words");
        assert!(!found.names().any(|name| name.contains("names")), "the names never go in");
    }

    fn windows(context: &Context) -> Machine {
        let machine = Machine::new("w11", "W11", "/d", "/v");
        machine.save(context).unwrap();
        machine
    }

    #[test]
    fn a_machine_that_isnt_running_is_not_asked_and_it_says_why() {
        let scratch = Scratch::new();
        let mut context = scratch_context(&scratch);
        let agent = Arc::new(ScriptedAgent::answering(&[ANSWER]));
        context.agent = agent.clone();
        let mut found = Collection::default();
        let request = Request { guest_logs: true, ..Request::default() };
        collect(&context, &windows(&context), &request, &mut found);
        assert!(agent.requests.lock().unwrap().is_empty());
        assert!(!found.machine_running);
        assert!(found.notes.iter().any(|note| note.contains("need the machine running")));
    }

    #[test]
    fn a_guest_that_gives_no_answer_costs_only_its_part() {
        let mut found = Collection::default();
        add_answer(&mut found, "");
        assert_eq!(found.items.len(), 0);
        assert!(found.missing[0].reason.contains("gave no answer"));
    }

    /// The repo's own script, as no PowerShell runs here to try it: it has to ask for what says why
    /// Windows stopped a display device, which the display stack's own providers in System never do.
    #[test]
    fn the_script_asks_for_why_a_display_device_was_stopped() {
        let script =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../guest/windows/report.ps1"))
                .unwrap();
        for wanted in [
            "'Microsoft-Windows-Kernel-PnP'",
            "@(411, 219)",
            r"'WUDFRd*ROOT\DISPLAY\*0xC0000365'",
            "'Microsoft-Windows-DxgKrnl-Admin'",
            "'Microsoft-Windows-DxgKrnl-Operational'",
            "$lines -join ' | '",
            "Get-PnpDevice -Class Display",
            "DEVPKEY_Device_ProblemStatus",
            "ConfigManagerErrorCode",
        ] {
            assert!(script.contains(wanted), "report.ps1 lacks {wanted}");
        }
        assert!(script.contains("Select-Object -First $mostEvents"), "still bounded");
    }

    /// remoteman's host log says how long each picture took to encode, which a slow stream can't be
    /// read without. Its lines about a device name the device and its address, so the script takes
    /// the stream's and the screens' lines only.
    #[test]
    fn the_script_takes_the_streams_lines_of_remotemans_log_and_none_about_a_device() {
        let script =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../guest/windows/report.ps1"))
                .unwrap();
        assert!(script.contains(r"'C:\ProgramData\remoteman\host\host.log'"), "which file");
        assert!(script.contains("'=== log remote-view.log'"), "its part");
        let parts = script.lines().find(|line| line.starts_with("$remoteParts = ")).expect("the lines taken");
        assert_eq!(parts, "$remoteParts = ' remoteman_host::(pipeline|encode|capture|display|awake): '");
        assert!(script.contains("Where-Object { $_ -match $remoteParts }"), "only those lines");
        assert!(script.contains("Select-Object -Last $mostLines"), "still bounded");
        assert_eq!(read_answer("=== log remote-view.log\nx\n").parts[0].0, "remote-view.log");
    }

    #[test]
    fn a_plug_and_play_event_keeps_its_problem_and_the_guests_names_go() {
        let mut found = Collection::default();
        let event = "2026-11-17T19:30:00 Microsoft-Windows-Kernel-PnP 411 Error: Device PCI\\VEN_1414&DEV_008E had a \
                     problem starting. | Driver Name: oem12.inf | Problem: 0x2B | Problem Status: 0xC00000E5 | on DESKTOP-QUILL7";
        add_answer(
            &mut found,
            &format!("=== names\r\nDESKTOP-QUILL7\r\nquillon\r\n=== events\r\n{event}\r\n=== end\r\n"),
        );
        let events = &found.items[0].text;
        assert!(events.contains("Problem Status: 0xC00000E5"), "{events}");
        assert!(!events.contains("QUILL7"), "{events}");
    }
}
