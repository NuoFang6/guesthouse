// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A guest that restarts in the cases around the plain one (`agent_flow`): a disc that is still in, an
//! agent that only found the machine, and an app that quits meanwhile. `fake_vmm` stands in for
//! `guesthouse-vmm` and `fake_pvg_host` for the graphics process.
#![cfg(target_os = "macos")]

mod support;

use guesthouse_core::agent::{Agent, Config};
use guesthouse_core::process;
use guesthouse_core::protocol::Response;
use guesthouse_core::vmm::{NativeControl, VmmControl};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(15);

/// A folder with one machine, `vm`, in it.
struct Support(tempfile::TempDir);

impl Support {
    fn new(settings: serde_json::Value) -> Support {
        let support = Support(tempfile::Builder::new().prefix("ghr-").tempdir_in("/tmp").unwrap());
        fs::create_dir_all(support.machine()).unwrap();
        fs::create_dir_all(support.run()).unwrap();
        for file in ["code.fd", "vars.fd", "disk.img"] {
            fs::write(support.machine().join(file), b"").unwrap();
        }
        let mut json = serde_json::json!({"name": "vm", "kind": "windows", "cores": 2, "memory_mb": 512,
            "disk": "disk.img", "firmware_code": "code.fd", "firmware_vars": "vars.fd"});
        json.as_object_mut().unwrap().extend(settings.as_object().unwrap().clone());
        fs::write(support.machine().join("machine.json"), json.to_string()).unwrap();
        support
    }

    fn machine(&self) -> PathBuf {
        self.0.path().join("Machines/vm")
    }

    fn run(&self) -> PathBuf {
        self.0.path().join("Run/vm")
    }

    fn config(&self) -> Config {
        Config {
            machines: self.0.path().join("Machines"),
            qemu: None,
            native_vmm: Some(support::vmm_binary(self.0.path())),
            rmhost: None,
            pvg_host: Some(support::graphics_process(self.0.path())),
            share: None,
            vdec: Some("/usr/bin/true".into()),
            install: Default::default(),
            signed: false,
            shutdown_timeout: Duration::from_secs(5),
            second_press_after: Duration::from_secs(2),
            start_timeout: Duration::from_secs(10),
        }
    }

    fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.0.path().join(name);
        // It may be a link to a stand-in, which is not to be written over.
        let _ = fs::remove_file(&path);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// The VMM of a machine whose agent is gone. This test is its parent, so it collects it.
    fn vmm_without_agent(&self) -> Running {
        let run = self.run();
        let log = fs::File::create(run.join("vmm.log")).unwrap();
        let child = Command::new(support::vmm_binary(self.0.path()))
            .args(["--disk", "disk.img", "--pid-file", "vmm.pid", "--vmm-sock", "vmm.sock"])
            .current_dir(&run)
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        wait_for("the stand-in to start", || run.join("vmm.sock").exists());
        Running(child)
    }

    /// The guest restarts by itself: no one asks the agent.
    fn guest_restarts(&self) {
        NativeControl::new(self.run().join("vmm.sock")).reset().unwrap();
    }

    fn args(&self) -> Vec<String> {
        let args = fs::read_to_string(self.run().join("fake-vmm.args")).unwrap_or_default();
        args.lines().map(String::from).collect()
    }

    fn vmm(&self) -> Option<process::Pid> {
        process::read_file(&self.run().join("machine.pid")).filter(process::is_running)
    }

    /// The guest restarts and its machine runs again.
    fn restart(&self, agent: &Agent) {
        let before = self.vmm();
        self.guest_restarts();
        wait_for("the machine to come back", || {
            assert_ne!(state_of(agent).0, "failed", "{:?}", state_of(agent).1);
            // Asked once: the old one may end at any time.
            let now = self.vmm();
            now.is_some() && now != before && state_of(agent).0 == "running"
        });
    }
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn request(agent: &Agent, op: &str) -> Response {
    // Only `close` reads the last one, as an app sends it that quits with Shut Down All.
    let line = format!(r#"{{"v":1,"id":1,"op":"{op}","machine":"vm","shutdown_by_default":true}}"#);
    serde_json::from_str(&agent.handle(&line)).unwrap()
}

fn ask(agent: &Agent, op: &str) {
    let reply = request(agent, op);
    assert!(reply.ok, "{op}: {:?}", reply.error);
}

fn state_of(agent: &Agent) -> (String, Option<String>) {
    let list = request(agent, "list").machines.unwrap();
    let state = list.into_iter().find(|state| state.machine == "vm").unwrap();
    (state.state, state.reason)
}

fn wait_state(agent: &Agent, state: &str) {
    wait_for(state, || state_of(agent).0 == state);
}

/// The disc stays in until the user ejects it, and would begin the install again.
#[test]
fn a_linux_that_restarts_boots_its_disk_before_the_disc_it_was_installed_from() {
    let support =
        Support::new(serde_json::json!({"kind": "linux", "manual_linux": true, "installer": "any.iso"}));
    fs::write(support.machine().join("any.iso"), [0; 64 << 10]).unwrap();
    let agent = Agent::new(support.config());
    let boots = |order: &str| {
        let args = support.args();
        assert!(args.windows(2).any(|pair| pair == ["--boot-order", order]), "{order}: {args:?}");
        assert!(args.iter().any(|arg| arg == "--cdrom"));
    };
    ask(&agent, "start");
    wait_state(&agent, "running");
    boots("cd,hd");
    support.restart(&agent);
    boots("hd,cd");
    // The user's own start is one from the disc, as ever.
    ask(&agent, "force_off");
    wait_state(&agent, "off");
    ask(&agent, "start");
    wait_state(&agent, "running");
    boots("cd,hd");
    ask(&agent, "force_off");
    wait_state(&agent, "off");
}

/// As in an app without a Developer ID, whose agent knows a graphics process from requests only.
#[test]
fn an_agent_that_found_the_machine_brings_it_back_with_the_graphics_process_it_had() {
    let support = Support::new(serde_json::json!({}));
    let _vmm = support.vmm_without_agent();
    let mut config = support.config();
    let graphics = config.pvg_host.take().unwrap();
    fs::write(support.run().join("host.args"), format!("{}\n--socket\nhost.sock", graphics.display()))
        .unwrap();
    let agent = Agent::new(config);
    assert_eq!(state_of(&agent).0, "running");
    for _ in 0..2 {
        support.restart(&agent);
    }
    ask(&agent, "force_off");
    wait_state(&agent, "off");
}

#[test]
fn a_signed_agent_puts_its_own_graphics_process_in_the_place_of_one_that_ended() {
    let support = Support::new(serde_json::json!({}));
    let run = support.run();
    let _vmm = support.vmm_without_agent();
    let mut host = Running(Command::new("/bin/sleep").arg("60").spawn().unwrap());
    process::write_file(&run.join("host.pid"), &process::identify(host.0.id() as i32).unwrap()).unwrap();
    // What the file names is not the agent's own.
    let other = support.script("other", "touch other-ran\nexec sleep 60");
    let args = format!("{}\n--socket\n{}", other.display(), run.join("host.sock").display());
    fs::write(run.join("host.args"), args).unwrap();
    let _keeper = UnixListener::bind(run.join("host.keep")).unwrap();
    let agent = Agent::new(Config { signed: true, ..support.config() });
    host.0.kill().unwrap();
    host.0.wait().unwrap();
    let there = |file: &str| run.join(file).exists();
    wait_for("another in its place", || there("fake-pvg-host.args") || there("other-ran"));
    assert!(!there("other-ran"));
    assert_eq!(state_of(&agent).0, "running");
    ask(&agent, "force_off");
    wait_state(&agent, "off");
}
