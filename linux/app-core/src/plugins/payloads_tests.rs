use super::*;
use crate::actions::guest_upload::stand_in::FilesGuest;
use crate::agent::GuestAgent;
use crate::agent::stand_in::ScriptedAgent;
use crate::guest_end::GuestEnd;
use crate::processes::stand_in::fake_process;
use crate::testing::{Scratch, scratch_context};
use crate::text::base64_decode;
use guesthouse_plugins_core::folder_sha256;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;

/// The SHA-256 of "svc" and of "setup", the payload's stand-in files.
const SVC: &str = "348c658682ae8701d3e9d21f191872491cf15e6acbb1681770b1cb787c1cf7ff";
const SETUP: &str = "8fb6d5f37e8055ce720bd0b1d56587f88c0071f285966ba17e72b2b12672aa73";

fn manifest() -> String {
    format!(
        "api = 1\nid = \"echo\"\nname = \"Echo\"\nversion = \"1.0.0\"\ncapabilities = [\"guest-install\"]\n\
         [guest.windows]\nversion = \"1.0.0\"\nservice = \"bin/svc.exe\"\n\
         run_once = [{{ program = \"setup.exe\", args = [\"/S\"] }}]\n\
         [guest.windows.sha256]\n\"bin/svc.exe\" = \"{SVC}\"\n\"setup.exe\" = \"{SETUP}\"\n"
    )
}

/// A Windows machine, with the payload's plugin on for it when `with_plugin`.
fn machine(scratch: &Scratch, context: &Context, with_plugin: bool) -> Machine {
    scratch.write("program/guest/plugin-payload.ps1", "the script");
    let machine = Machine::new("win", "Win 11", "/d/win.qcow2", "/v");
    fs::create_dir_all(machine.folder(context)).unwrap();
    machine.save(context).unwrap();
    if with_plugin {
        scratch.write("download/plugin.toml", manifest());
        scratch.write("download/guest/windows/bin/svc.exe", "svc");
        scratch.write("download/guest/windows/setup.exe", "setup");
        let entry = crate::plugins::install(context, &scratch.path("download")).unwrap();
        let mut record = MachinePlugins::read(&machine.folder(context));
        record.agree(&entry.manifest, &folder_sha256(&entry.folder).unwrap());
        record.write(&machine.folder(context)).unwrap();
    }
    machine
}

/// What a script was given, from its first line.
fn given(script: &str) -> Value {
    let data = script.strip_prefix("$payloads = '").unwrap().split('\'').next().unwrap();
    assert!(script.ends_with("\nthe script"), "the script comes after its data");
    serde_json::from_slice(&base64_decode(data).unwrap()).unwrap()
}

/// A guest that takes files a piece at a time and answers the script's two steps as it is told, and
/// what each step was given, with how long it was waited for.
struct Guest {
    files: FilesGuest,
    end: GuestEnd,
    answers: RefCell<VecDeque<&'static str>>,
    asked: RefCell<Vec<(Value, u64)>>,
}

impl Guest {
    fn new(context: &Context, machine: &Machine, answers: &[&'static str]) -> Self {
        Self {
            files: FilesGuest::default(),
            end: GuestEnd::agent(context, machine, None),
            answers: RefCell::new(answers.iter().copied().collect()),
            asked: RefCell::default(),
        }
    }

    fn ask(&self, script: &str, seconds: u64) -> String {
        if script.starts_with("$payloads") {
            self.asked.borrow_mut().push((given(script), seconds));
            return self.answers.borrow_mut().pop_front().unwrap_or_default().to_owned();
        }
        self.files.ask(&self.end, "", script, seconds)
    }

    fn kept(&self, context: &Context, machine: &Machine) -> Vec<String> {
        keep_payloads(context, machine, &context.notes_folder(None), &|script, seconds| {
            self.ask(script, seconds)
        })
    }
}

#[test]
fn a_machine_that_never_had_a_plugin_is_not_asked() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let machine = machine(&scratch, &context, false);
    let guest = Guest::new(&context, &machine, &[]);
    assert!(guest.kept(&context, &machine).is_empty());
    assert!(guest.asked.borrow().is_empty());
}

#[test]
fn a_payload_the_guest_lacks_is_sent_installed_and_given_the_starts_key() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let machine = machine(&scratch, &context, true);
    let guest = Guest::new(
        &context,
        &machine,
        &[
            "send echo\r\nready\r\n",
            "restart echo setup.exe\r\nSTOPPED echo: Cannot start service\r\ninstalled echo\r\napplied\r\n",
        ],
    );
    assert_eq!(
        guest.kept(&context, &machine),
        [
            "setup.exe of Echo asks for Windows to restart, which is left to you.",
            "Echo's service in Windows did not start (Cannot start service). Windows tries it again by itself.",
        ]
    );
    let asked = guest.asked.take();
    let digest = planned_payloads(&context, &machine)[0].windows.digest();
    let payload = json!({
        "Id": "echo", "Name": "Echo", "Digest": digest, "Account": "system", "Service": "bin/svc.exe",
        "Session": null, "RunOnce": [{ "Program": "setup.exe", "Args": ["/S"] }],
        "Files": [{ "Path": "bin/svc.exe", "Sha256": SVC }, { "Path": "setup.exe", "Sha256": SETUP }], "Key": null,
    });
    assert_eq!(asked[0], (json!({ "Step": "ready", "Payloads": [payload], "Sent": [] }), SCRIPT_SECONDS));
    let (apply, seconds) = &asked[1];
    assert_eq!((apply["Step"].as_str(), &apply["Sent"]), (Some("apply"), &json!(["echo"])));
    assert_eq!(*seconds, SCRIPT_SECONDS + INSTALL_SECONDS + INSTALLER_SECONDS, "one installer");
    let key = apply["Payloads"][0]["Key"].as_str().unwrap();
    assert_eq!(key.len(), 64);
    assert_eq!(read_key(&context.notes_folder(None), "echo").as_deref(), Some(key));
    let files = guest.files.files.lock().unwrap();
    let names: Vec<(&str, &[u8])> =
        files.iter().map(|(name, bytes)| (name.as_str(), bytes.as_slice())).collect();
    assert_eq!(
        names,
        [
            (r"C:\ProgramData\Guesthouse Plugins\echo\incoming\bin\svc.exe", &b"svc"[..]),
            (r"C:\ProgramData\Guesthouse Plugins\echo\incoming\setup.exe", &b"setup"[..]),
        ]
    );
}

#[test]
fn what_the_guest_could_not_do_is_said_and_a_payload_left_to_take_out_waits_for_it() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let machine = machine(&scratch, &context, true);
    let silent = Guest::new(&context, &machine, &[""]);
    assert_eq!(silent.kept(&context, &machine), [NO_ANSWER]);
    let folder = machine.folder(&context);
    let mut record = MachinePlugins::read(&folder);
    record.remove_from_guest.push("gone".into());
    record.write(&folder).unwrap();
    let failing = Guest::new(
        &context,
        &machine,
        &["ready\r\n", "FAILED echo: setup.exe ended with 1\r\nFAILED gone: \u{1b}[2Jin use\r\napplied\r\n"],
    );
    assert_eq!(
        failing.kept(&context, &machine),
        [
            "Echo's program could not be installed in Windows (setup.exe ended with 1), so the next start tries again.",
            "gone could not be taken out of Windows (<1b>[2Jin use), so the next start tries again.",
        ]
    );
    assert_eq!(failing.asked.borrow()[1].0["Sent"], json!([]), "nothing to send");
    assert_eq!(MachinePlugins::read(&folder).remove_from_guest, ["gone"]);
    assert_eq!(read_key(&context.notes_folder(None), "echo"), None);
    let kept = Guest::new(&context, &machine, &["ready\r\n", "kept echo\r\nremoved gone\r\napplied\r\n"]);
    assert!(kept.kept(&context, &machine).is_empty());
    assert!(MachinePlugins::read(&folder).remove_from_guest.is_empty());
    assert!(read_key(&context.notes_folder(None), "echo").is_some());
}

#[test]
fn a_plugin_turned_off_while_the_machine_runs_is_taken_out_at_once() {
    let scratch = Scratch::new();
    let mut context = scratch_context(&scratch);
    let agent = Arc::new(ScriptedAgent::answering(&["removed echo\r\napplied\r\n"]));
    context.agent = agent.clone();
    let machine = machine(&scratch, &context, true);
    context.make_run_folder(None).unwrap();
    let qemu = context.paths.qemu.display().to_string();
    let monitor = format!("unix:{}/qmp.sock,server=on", context.run_folder(None).display());
    let disk = format!("file={},format=qcow2", machine.disk);
    fake_process(&context, 4100, &[&qemu, "-qmp", &monitor, &disk], &[], "");
    crate::agent::make_token(&context, &machine).unwrap();
    crate::plugins::disable(&context, &machine, "echo").unwrap();
    let asked: Vec<Value> = agent.requests.lock().unwrap().iter().map(|request| given(&request.2)).collect();
    assert_eq!(asked, [json!({ "Step": "apply", "Payloads": [], "Sent": [] })]);
}

/// The host waits for each installer as long as plugin-payload.ps1 lets it run.
#[test]
fn the_host_waits_for_an_installer_as_long_as_the_script_lets_it_run() {
    let path = format!("{}/../../guest/windows/{SCRIPT}", env!("CARGO_MANIFEST_DIR"));
    let script = fs::read_to_string(path).unwrap();
    assert!(script.contains(&format!("$installerSeconds = {INSTALLER_SECONDS}\n")), "{script}");
}

#[test]
fn a_plugin_that_waits_for_a_yes_keeps_what_the_guest_has() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let machine = machine(&scratch, &context, true);
    let folder = context.paths.your_plugins().join("echo");
    fs::write(folder.join("guest/windows/setup.exe"), "setup, changed").unwrap();
    let guest = Guest::new(&context, &machine, &["send echo\r\nready\r\n", "behind echo\r\napplied\r\n"]);
    assert!(guest.kept(&context, &machine).is_empty());
    let asked = guest.asked.take();
    assert_eq!(asked[1].0["Payloads"][0]["Id"], "echo", "it stays in the guest");
    assert_eq!(asked[1].0["Sent"], json!([]), "and nothing of the changed folder is sent");
    assert!(guest.files.files.lock().unwrap().is_empty());
    assert!(read_key(&context.notes_folder(None), "echo").is_some());
}

#[test]
fn a_host_only_plugin_does_not_contact_the_guest() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let machine = machine(&scratch, &context, false);
    let host = guesthouse_plugins_core::Manifest::parse(
        "api=1\nid='listen'\nname='Listen'\nversion='1.0.0'\nrun='external'\ncapabilities=['events']",
    )
    .unwrap();
    let mut records = MachinePlugins::default();
    records.agree(&host, "host hash");
    records.write(&machine.folder(&context)).unwrap();
    let told = keep_payloads(&context, &machine, &context.notes_folder(None), &|_, _| {
        panic!("host-only plugin contacted Windows")
    });
    assert!(told.is_empty());
}

#[test]
fn a_windows_package_cannot_be_enabled_on_a_different_guest() {
    let scratch = Scratch::new();
    let context = scratch_context(&scratch);
    let mut machine = machine(&scratch, &context, true);
    machine.kind = crate::machine::Kind::Plain;
    assert!(planned_payloads(&context, &machine).is_empty());
    assert!(
        keep_payloads(&context, &machine, &context.notes_folder(None), &|_, _| panic!("wrong guest"))
            .is_empty()
    );
    let result = crate::plugins::enable(&context, &machine, "echo", None);
    assert_eq!(result.unwrap_err().0, "This plugin requires a Windows machine.");
    assert!(crate::plugins::agreed_as_is(&context, &machine).is_empty());
    let available = crate::plugins::on_machine(&context, &machine, &listing(&context));
    assert!(available[0].unfit.is_some());
}
