//! Windows' firewall for the plugins' TCP ports, put right at every start once the desktop is up, as
//! anything in Windows can change it: each port a plugin's Windows payload names in its `firewall` is
//! let in from this PC's end of QEMU's network, and a rule for one no plugin has any more goes. A
//! machine that has never had a plugin isn't asked, and one whose last plugin was taken off is, until
//! its payload is out of the guest. Windows is up by now, so what goes wrong is said and doesn't stop
//! the machine.

use super::Task;
use crate::agent::guest_script;
use crate::context::Context;
use crate::failure::{Failure, Result};
use crate::log::write_log;
use crate::plugins::{FirewallRule, firewall_rules, touches_guest};
use crate::text::base64_encode;
use guesthouse_plugins_core::MachinePlugins;

const SCRIPT: &str = "plugin-firewall.ps1";
const SCRIPT_SECONDS: u64 = 60;
const KEPT: &str = "kept";
const CHANGED: &str = "changed ";

/// The script, with the rules as data above it.
fn firewall_script(context: &Context, rules: &[FirewallRule]) -> Result<String> {
    let rules = serde_json::to_string(rules).map_err(|error| Failure(error.to_string()))?;
    let wanted = base64_encode(rules.as_bytes());
    Ok(format!("$wanted = '{wanted}'\n{}", guest_script(context, SCRIPT)?))
}

fn add_note(task: &mut Task, note: &str) {
    task.error = if task.error.is_empty() { note.to_owned() } else { format!("{} {note}", task.error) };
}

pub(super) fn apply_plugin_firewall(task: &mut Task) {
    if !touches_guest(&MachinePlugins::read(&task.machine.folder(task.context))) {
        return;
    }
    let rules = firewall_rules(task.context, &task.machine);
    let script = match firewall_script(task.context, &rules) {
        Ok(script) => script,
        Err(failure) => {
            let _ = write_log(task.context, &format!("plugins: firewall: {}", failure.0));
            return;
        }
    };
    let said = task.ask_guest(&script, SCRIPT_SECONDS);
    let said = said.trim();
    if said == KEPT {
        return;
    }
    if said.is_empty() {
        return add_note(
            task,
            "Windows did not answer about the plugins' firewall rules, so it gets them at the next start.",
        );
    }
    let _ = write_log(task.context, &format!("plugins: firewall: {said}"));
    if !said.starts_with(CHANGED) {
        add_note(task, "Windows' firewall could not be set for the plugins' ports. The log says why.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::tests::{machine, plain_task_context};
    use crate::agent::stand_in::ScriptedAgent;
    use crate::testing::Scratch;
    use crate::vm_host::stand_in::RecordingHost;
    use guesthouse_plugins_core::folder_sha256;
    use std::sync::Arc;

    const MANIFEST: &str = "api = 1\nid = \"bridge\"\nname = \"Bridge\"\nversion = \"1.0.0\"\nrun = \"external\"\n\
        capabilities = [\"guest-port\", \"guest-install\"]\n\
        [[guest_port]]\nname = \"bulk\"\nkind = \"tcp\"\nguest = 43241\n\
        [[guest_port]]\nname = \"quiet\"\nkind = \"tcp\"\nguest = 43242\n\
        [guest.windows]\nversion = \"1.0.0\"\nservice = \"bridge.exe\"\nfirewall = [\"bulk\"]\n\
        [guest.windows.sha256]\n\"bridge.exe\" = \"9df6b026a8c6c26e3c3acd2370a16e93fffdc0015ff5bd879218788025db0280\"\n";

    /// Applies the rules with the guest answering so, and says what the task said and what the guest
    /// was asked.
    fn applied(scratch: &Scratch, plugin: bool, answers: &[&str]) -> (String, Vec<String>) {
        let mut context = plain_task_context(scratch);
        scratch.write("program/guest/plugin-firewall.ps1", "set the rules");
        let agent = Arc::new(ScriptedAgent::answering(answers));
        context.agent = agent.clone();
        let vm = machine(&context);
        crate::agent::make_token(&context, &vm).unwrap();
        if plugin {
            scratch.write("download/plugin.toml", MANIFEST);
            scratch.write("download/guest/windows/bridge.exe", "service");
            let entry = crate::plugins::install(&context, &scratch.path("download")).unwrap();
            let mut record = MachinePlugins::read(&vm.folder(&context));
            record.agree(&entry.manifest, &folder_sha256(&entry.folder).unwrap());
            record.write(&vm.folder(&context)).unwrap();
        }
        let host = RecordingHost::default();
        let mut task = Task::new(&context, &host, "start", vm);
        apply_plugin_firewall(&mut task);
        let asked = agent.requests.lock().unwrap().iter().map(|request| request.2.clone()).collect();
        (task.error, asked)
    }

    #[test]
    fn a_machine_that_never_had_a_plugin_is_not_asked() {
        let scratch = Scratch::new();
        assert_eq!(applied(&scratch, false, &[]), (String::new(), Vec::new()));
    }

    #[test]
    fn the_ports_the_payload_names_go_to_windows_as_data() {
        let scratch = Scratch::new();
        let (said, asked) = applied(&scratch, true, &["changed 1\r\n"]);
        assert_eq!(said, "");
        let wanted = base64_encode(br#"[{"Name":"bridge.bulk","Port":43241}]"#);
        assert_eq!(asked, [format!("$wanted = '{wanted}'\nset the rules")]);
    }

    #[test]
    fn a_failure_or_silence_is_said_and_the_start_goes_on() {
        let scratch = Scratch::new();
        let (said, _) = applied(&scratch, true, &["FAILED plugin firewall: access denied\r\n"]);
        assert_eq!(said, "Windows' firewall could not be set for the plugins' ports. The log says why.");
        let scratch = Scratch::new();
        let (said, _) = applied(&scratch, true, &[""]);
        assert!(said.starts_with("Windows did not answer about the plugins' firewall rules"), "{said}");
    }
}
