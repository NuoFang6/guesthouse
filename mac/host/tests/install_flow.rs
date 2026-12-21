// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Installing a guest through the agent, with the stand-in network and guest (`install::fake`):
//! no download and no machine. Covers the steps in order, a failure and what is chosen at it,
//! stopping, and an install found again by a new agent.
#![cfg(target_os = "macos")]

mod support;
use guesthouse_core::agent::{Agent, Config, InstallConfig};
use guesthouse_core::install::plan::{Guest, Plan, Step};
use guesthouse_core::install::state::{self, InstallInfo, Source, StepStatus};
use guesthouse_core::protocol::Response;
use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const PASSWORD: &str = "k7mn-p3xq-ab9d-w4ht";
const WAIT: Duration = Duration::from_secs(20);

struct Support(PathBuf);

impl Drop for Support {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Support {
    fn new(name: &str) -> Support {
        let path = std::env::temp_dir().join(format!("ghi-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("Machines")).unwrap();
        // The driver's files, as its build gathers them, and QEMU's firmware.
        let driver = path.join("driver");
        fs::create_dir_all(&driver).unwrap();
        for name in guesthouse_core::install::driver::REQUIRED {
            fs::write(driver.join(name), "x").unwrap();
        }
        Support(path)
    }

    fn agent(&self) -> Agent {
        Agent::new(Config {
            machines: self.0.join("Machines"),
            qemu: None,
            native_vmm: None,
            rmhost: None,
            pvg_host: None,
            share: None,
            vdec: None,
            install: InstallConfig {
                fake: true,
                driver_dir: Some(self.0.join("driver")),
                firmware_dir: Some(support::firmware_dir(&self.0)),
            },
            signed: false,
            shutdown_timeout: Duration::from_secs(5),
            second_press_after: Duration::from_millis(300),
            start_timeout: Duration::from_secs(10),
        })
    }

    fn iso(&self) -> String {
        let path = self.0.join("Win11_arm64.iso");
        File::create(&path).unwrap().set_len(2_000_000_001).unwrap();
        path.display().to_string()
    }
}

fn request(agent: &Agent, line: &str) -> Response {
    serde_json::from_str(&agent.handle(line)).unwrap()
}

fn status(agent: &Agent, id: &str) -> Option<InstallInfo> {
    request(agent, &format!(r#"{{"v":1,"id":1,"op":"install_status","machine":"{id}"}}"#))
        .installs?
        .into_iter()
        .next()
}

fn wait_for(agent: &Agent, id: &str, what: &str, done: impl Fn(&InstallInfo) -> bool) -> InstallInfo {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(info) = status(agent, id).filter(|i| done(i)) {
            return info;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}: {:?}", status(agent, id));
        thread::sleep(Duration::from_millis(20));
    }
}

fn install_line(name: &str, guest: &str, file: Option<&str>) -> String {
    let file = file.map(|f| format!(r#","file":"{f}""#)).unwrap_or_default();
    format!(
        r#"{{"v":1,"id":1,"op":"install","name":"{name}","guest":"{guest}","password":"{PASSWORD}"{file}}}"#
    )
}

fn choose(agent: &Agent, id: &str, choice: &str, path: Option<&str>) -> Response {
    let path = path.map(|p| format!(r#","path":"{p}""#)).unwrap_or_default();
    request(
        agent,
        &format!(r#"{{"v":1,"id":1,"op":"install_choose","machine":"{id}","choice":"{choice}"{path}}}"#),
    )
}

#[test]
fn ubuntu_installs_to_the_driver_step_and_opens_without_it_and_every_change_is_told() {
    let support = Support::new("ubuntu");
    let agent = support.agent();
    let (sender, events) = mpsc::channel();
    let _keep = agent.subscribe(sender);
    let made = request(&agent, &install_line("Ubuntu", "ubuntu", None));
    assert!(made.ok, "{:?}", made.error);
    let id = made.machine.unwrap();
    assert_eq!(id, "ubuntu");

    // It goes through the download and the install and stops at the driver, whose package the stand-in site does not have.
    let stopped = wait_for(&agent, &id, "the driver step to fail", |i| i.failure.is_some());
    assert_eq!(stopped.failure.as_ref().unwrap().step, Step::InstallDriver);
    assert_eq!(stopped.failure.as_ref().unwrap().code.as_deref(), Some("driver_download"));
    assert_eq!(stopped.status_of(Step::InstallSystem), StepStatus::Done);
    assert!(support.0.join("Downloads/ubuntu/ubuntu-26.04-live-server-arm64.iso").is_file());

    // Open it without the driver: the first start, and it is done.
    assert!(choose(&agent, &id, "open_without_driver", None).ok);
    let done = wait_for(&agent, &id, "the install to finish", |i| i.state == state::Phase::Done);
    assert_eq!(done.status_of(Step::InstallDriver), StepStatus::Skipped);
    // Kept in the machine's folder, and told on the way.
    assert_eq!(state::load(&support.0.join("Machines").join(&id)).unwrap().state, state::Phase::Done);
    let told: Vec<serde_json::Value> = events
        .try_iter()
        .map(|l| serde_json::from_str(&l).unwrap())
        .filter(|v: &serde_json::Value| v["event"] == "install")
        .collect();
    assert!(told.len() > 5, "{}", told.len());
    assert!(told.iter().any(|v| v["failure"]["code"] == "driver_download"));
    // A listing has it too.
    let listed = request(&agent, r#"{"v":1,"id":2,"op":"list"}"#).installs.unwrap();
    assert_eq!(listed[0].machine, id);
}

#[test]
fn debian_installs_to_the_driver_step_and_the_agent_stays_while_nobody_watches() {
    let support = Support::new("debian");
    let agent = support.agent();
    // Nobody subscribed and no machine running yet: the install alone keeps the agent.
    let made = request(&agent, &install_line("Debian", "debian", None));
    assert!(made.ok, "{:?}", made.error);
    let id = made.machine.unwrap();
    assert_eq!(id, "debian");
    assert!(!agent.is_idle(), "the agent would leave in the middle of the download");

    let stopped = wait_for(&agent, &id, "the driver step to fail", |i| i.failure.is_some());
    let failure = stopped.failure.as_ref().unwrap();
    assert_eq!((failure.step, failure.code.as_deref()), (Step::InstallDriver, Some("driver_download")));
    assert!(failure.reason.contains("for Debian"), "{}", failure.reason);
    assert_eq!(stopped.status_of(Step::InstallSystem), StepStatus::Done);
    assert!(support.0.join("Downloads/debian/debian-13-generic-arm64.tar.xz").is_file());
    let machine = support.0.join("Machines").join(&id);
    assert!(machine.join("disk.img").is_file());
    // Waiting for a choice, with the thread done, it may go.
    let deadline = Instant::now() + WAIT;
    while !agent.is_idle() {
        assert!(Instant::now() < deadline, "the agent stays busy after the install stopped");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn windows_asks_for_an_installer_and_goes_on_with_the_one_chosen() {
    let support = Support::new("windows");
    let agent = support.agent();
    let id = request(&agent, &install_line("Windows 11", "windows", None)).machine.unwrap();
    let stopped = wait_for(&agent, &id, "the download step to fail", |i| i.failure.is_some());
    let failure = stopped.failure.unwrap();
    assert_eq!((failure.step, failure.code.as_deref()), (Step::Fetch, Some("choose_installer")));

    // Not offered at another point, and a missing path is refused.
    assert!(!choose(&agent, &id, "open_without_driver", None).ok);
    assert!(!choose(&agent, &id, "choose_installer", None).ok);
    assert!(!choose(&agent, &id, "explode", None).ok);

    assert!(choose(&agent, &id, "choose_installer", Some(&support.iso())).ok);
    let done = wait_for(&agent, &id, "the install to finish", |i| i.state == state::Phase::Done);
    assert_eq!(done.source, Source::File { path: support.iso() });
    assert!(done.steps.iter().all(|s| s.status == StepStatus::Done));
}

#[test]
fn automatic_sign_in_is_opt_in_for_each_unattended_install() {
    let support = Support::new("sign-in");
    let agent = support.agent();
    let mut op = serde_json::json!({"v":1, "id":1, "op":"install", "name":"Test", "guest":"windows",
        "file":support.iso(), "password":PASSWORD, "keep_windows_auto_logon":true});
    let id = request(&agent, &op.to_string()).machine.unwrap();
    let done =
        wait_for(&agent, &id, "unattended setup", |i| i.state == state::Phase::Done && agent.is_idle());
    assert!(done.keep_windows_auto_logon);
    op["op"] = "start_over".into();
    op["machine"] = id.clone().into();
    op.as_object_mut().unwrap().remove("name");
    op.as_object_mut().unwrap().remove("keep_windows_auto_logon");
    let again = request(&agent, &op.to_string());
    assert!(again.ok, "{:?}", again.error);
    let done = wait_for(&agent, &id, "second setup", |i| {
        i.state == state::Phase::Done && agent.is_idle() && !i.keep_windows_auto_logon
    });
    assert!(!done.keep_windows_auto_logon);
    op["keep_windows_auto_logon"] = true.into();
    let automation = request(&agent, &op.to_string());
    assert!(automation.ok, "{:?}", automation.error);
    wait_for(&agent, &id, "automation setup", |i| {
        i.state == state::Phase::Done && agent.is_idle() && i.keep_windows_auto_logon
    });
}

#[test]
fn an_install_can_be_stopped_and_what_it_made_is_kept() {
    let support = Support::new("cancel");
    let agent = support.agent();
    let id = request(&agent, &install_line("Windows 11", "windows", Some(&support.iso()))).machine.unwrap();
    thread::sleep(Duration::from_millis(40));
    assert!(request(&agent, &format!(r#"{{"v":1,"id":1,"op":"install_cancel","machine":"{id}"}}"#)).ok);
    let stopped = wait_for(&agent, &id, "the install to stop", |i| i.state == state::Phase::Cancelled);
    assert!(stopped.seconds_left.is_none());
    assert!(support.0.join("Machines").join(&id).join("machine.json").is_file());
    // Nothing is running to stop any more.
    assert!(
        !request(&agent, &format!(r#"{{"v":1,"id":1,"op":"install_cancel","machine":"{id}"}}"#)).ok
            || status(&agent, &id).is_some()
    );
}

#[test]
fn a_name_that_is_taken_or_a_guest_that_is_not_one_is_refused() {
    let support = Support::new("refused");
    let agent = support.agent();
    assert!(request(&agent, &install_line("Ubuntu", "ubuntu", None)).ok);
    let again = request(&agent, &install_line("Ubuntu", "ubuntu", None));
    assert!(!again.ok);
    assert!(again.error.unwrap().contains("already exists"));
    let wrong = request(&agent, &install_line("Other", "plan9", None));
    assert!(!wrong.ok);
    assert!(wrong.error.unwrap().contains("not a guest"));
}

#[test]
fn a_new_agent_takes_up_an_install_that_was_running_and_does_not_fetch_again() {
    let support = Support::new("resume");
    let machines = support.0.join("Machines");
    let id = guesthouse_core::install::machine::create_machine(&machines, "Ubuntu", Guest::Ubuntu, 4, 4096)
        .unwrap();
    // As the last agent left it: the download and the disk done, the install itself running.
    let mut info = InstallInfo::new(&id, &Plan::for_guest(Guest::Ubuntu), Source::Download);
    for step in [Step::Fetch, Step::MakeDisk] {
        info.start_step(step, 0);
        info.finish_step(step);
    }
    info.start_step(Step::InstallSystem, 0);
    let folder = machines.join(&id);
    state::save(&folder, &info).unwrap();
    // The first steps' files, which the stand-in installer needs from them.
    fs::write(folder.join("disk.img"), b"").unwrap();
    fs::write(folder.join("code.fd"), b"c").unwrap();
    fs::write(folder.join("vars.fd"), b"v").unwrap();

    let agent = support.agent();
    let stopped = wait_for(&agent, &id, "the resumed install to reach the driver", |i| i.failure.is_some());
    // The new agent does not have the password (it is only ever in an agent's memory), so it says
    // so and takes it again with Try Again, which the app does from the Keychain.
    let failure = stopped.failure.unwrap();
    assert_eq!((failure.step, failure.code.as_deref()), (Step::InstallSystem, Some("password_missing")));
    let again = request(
        &agent,
        &format!(
            r#"{{"v":1,"id":1,"op":"install_choose","machine":"{id}","choice":"try_again","password":"{PASSWORD}"}}"#
        ),
    );
    assert!(again.ok, "{:?}", again.error);
    let stopped = wait_for(&agent, &id, "the resumed install to reach the driver", |i| {
        i.failure.as_ref().is_some_and(|f| f.step == Step::InstallDriver)
    });
    assert_eq!(stopped.failure.unwrap().step, Step::InstallDriver);
    assert!(!support.0.join("Downloads").exists(), "the installer was fetched again");
}

#[test]
fn sizes_chosen_with_customise_are_the_machines_sizes() {
    let support = Support::new("sizes");
    let agent = support.agent();
    let line = r#"{"v":1,"id":1,"op":"install","name":"Small","guest":"ubuntu","keychain_id":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1],"cores":2,"memory_mb":3072,"disk_gb":20,"password":"k7mn-p3xq-ab9d-w4ht"}"#;
    let made = request(&agent, line);
    assert!(made.ok, "{:?}", made.error);
    let id = made.machine.unwrap();
    let settings = fs::read_to_string(support.0.join("Machines").join(&id).join("machine.json")).unwrap();
    let settings: serde_json::Value = serde_json::from_str(&settings).unwrap();
    assert_eq!(settings["cores"], 2);
    assert_eq!(settings["memory_mb"], 3072);
    assert_eq!(state::load(&support.0.join("Machines").join(&id)).unwrap().keychain_id, Some([1; 16]));
    // Let the stand-in install reach its end, so the test leaves nothing running.
    wait_for(&agent, &id, "the install to stop", |i| i.failure.is_some());
}

#[test]
fn start_over_erases_the_machine_and_reinstalls_in_place() {
    let support = Support::new("start-over");
    let agent = support.agent();
    let made = request(&agent, &install_line("Reinstallable", "debian", None));
    assert!(made.ok, "{:?}", made.error);
    let id = made.machine.unwrap();
    // The failure is published before the worker exits. Start over requires both.
    wait_for(&agent, &id, "initial install to stop at driver", |i| i.failure.is_some() && agent.is_idle());
    let folder = support.0.join("Machines").join(&id);
    fs::create_dir_all(folder.join("snapshots")).unwrap();
    fs::write(folder.join("snapshots/1.img"), "old snap").unwrap();

    let restarted = request(
        &agent,
        &format!(
            r#"{{"v":1,"id":2,"op":"start_over","machine":"{id}","guest":"ubuntu","desktop":"gnome","account":"reuser","password":"{PASSWORD}","ssh":true}}"#
        ),
    );
    assert!(restarted.ok, "{:?}", restarted.error);
    assert!(!folder.join("snapshots").exists());
    let next = wait_for(&agent, &id, "start_over install to reach driver", |i| {
        i.guest == Guest::Ubuntu && i.failure.is_some()
    });
    assert_eq!(next.account, "reuser");
    assert!(next.ssh);
}

#[test]
fn windows_express_from_the_app_checks_sizes_declines_credentials_and_finishes_without_a_password() {
    let support = Support::new("express");
    let agent = support.agent();
    let mut op = serde_json::json!({"v":1, "id":1, "op":"install", "name":"Express", "guest":"windows",
        "windows_express":true, "file":support.iso(), "memory_mb":2048});
    assert!(!request(&agent, &op.to_string()).ok);
    op["memory_mb"] = 4096.into();
    op["keep_windows_auto_logon"] = true.into();
    assert!(!request(&agent, &op.to_string()).ok);
    op["keep_windows_auto_logon"] = false.into();
    op["account"] = "unexpected".into();
    assert!(!request(&agent, &op.to_string()).ok);
    op["account"] = serde_json::Value::Null;
    let id = request(&agent, &op.to_string()).machine.unwrap();
    let info = wait_for(&agent, &id, "express setup", |info| info.state != state::Phase::Running);
    assert_eq!(info.state, state::Phase::Done, "{:?}", info.failure);
    assert!(info.windows_express && info.account.is_empty());
    assert!(!info.remote_desktop && !info.ssh);
    let folder = support.0.join("Machines").join(id);
    assert!(state::load(&folder).unwrap().windows_express);
    assert!(!folder.join("stick.img").exists());
}
