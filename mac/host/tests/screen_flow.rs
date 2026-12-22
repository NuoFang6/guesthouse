// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A Linux machine with stand-ins: its QEMU line has the network and the scale the start asked
//! for, and the size the app wants reaches the graphics process as its mode while the machine
//! runs, through the C function the app calls. A stopped machine is told nothing, and a refusal is
//! said.
#![cfg(target_os = "macos")]

mod support;

use guesthouse_core::agent::{Agent, Config};
use guesthouse_core::guesthouse_string_free;
use guesthouse_core::machines_ffi::guesthouse_machine_set_wanted_screen;
use guesthouse_core::protocol::Response;
use std::ffi::{CStr, CString};
use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(15);

struct Support(PathBuf);

impl Drop for Support {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Support {
    fn new(name: &str) -> Support {
        let path = std::env::temp_dir().join(format!("ghz-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("Machines")).unwrap();
        Support(path)
    }

    fn machine(&self, id: &str, kind: &str) {
        let folder = self.0.join("Machines").join(id);
        fs::create_dir_all(&folder).unwrap();
        for file in ["code.fd", "vars.fd", "disk.img"] {
            fs::write(folder.join(file), b"").unwrap();
        }
        let json = format!(
            r#"{{"name": "{id}", "kind": "{kind}", "cores": 2, "memory_mb": 512,
                "disk": "disk.img", "firmware_code": "code.fd", "firmware_vars": "vars.fd",
                "modes": ["1920x1080@60", "1280x800@60"]}}"#
        );
        fs::write(folder.join("machine.json"), json).unwrap();
    }

    fn agent(&self) -> Agent {
        Agent::new(Config {
            machines: self.0.join("Machines"),
            qemu: None,
            native_vmm: Some(support::vmm_binary(&self.0)),
            rmhost: None,
            pvg_host: Some(support::graphics_process(&self.0)),
            share: None,
            vdec: None,
            install: Default::default(),
            signed: false,
            shutdown_timeout: Duration::from_secs(5),
            second_press_after: Duration::from_millis(300),
            start_timeout: Duration::from_secs(10),
        })
    }

    fn run_file(&self, id: &str, file: &str) -> String {
        fs::read_to_string(self.0.join("Run").join(id).join(file)).unwrap_or_default()
    }
}

/// Runs `work` on a thread of its own and waits `WAIT` for its answer, so a call that blocks
/// fails the test with a sentence instead of holding it for good. The thread is left behind.
fn within<T: Send + 'static>(what: &str, work: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, receiver) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(work());
    });
    receiver
        .recv_timeout(WAIT)
        .unwrap_or_else(|_| panic!("{what} did not answer in {} seconds", WAIT.as_secs()))
}

fn request(agent: &Agent, text: &str) -> Response {
    let (agent, line) = (agent.clone(), text.to_string());
    let answer = within(&format!("the agent, asked {text}"), move || agent.handle(&line));
    serde_json::from_str(&answer).unwrap()
}

fn wait_state(agent: &Agent, id: &str, state: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let list = request(agent, r#"{"v":1,"id":1,"op":"list"}"#).machines.unwrap();
        if list.iter().any(|s| s.machine == id && s.state == state) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{id} was not {state} in {} seconds; it is {:?}",
            WAIT.as_secs(),
            list.iter().find(|s| s.machine == id).map(|s| &s.state)
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// The QEMU line's arguments, one a line, as the stand-in wrote them.
fn has_pair(args: &str, first: &str, second: &str) -> bool {
    let args: Vec<&str> = args.lines().collect();
    args.windows(2).any(|pair| pair == [first, second])
}

#[test]
fn a_linux_machine_starts_with_a_network_and_the_scale_it_was_given() {
    let support = Support::new("start");
    support.machine("deb", "linux");
    support.machine("std", "linux");
    support.machine("win", "windows");
    let agent = support.agent();
    let start = |id: &str, scale: &str| {
        request(&agent, &format!(r#"{{"v":1,"id":1,"op":"start","machine":"{id}"{scale}}}"#))
    };
    assert!(start("deb", "").ok);
    assert!(start("std", r#","scale":1"#).ok);
    assert!(start("win", r#","scale":1"#).ok);
    for id in ["deb", "std", "win"] {
        wait_state(&agent, id, "running");
    }
    let deb = support.run_file("deb", "fake-vmm.args");
    assert!(has_pair(&deb, "--mtu", "1500"), "{deb}");
    assert!(has_pair(&deb, "--fw-cfg", "opt/com.ruxn.guesthouse/scale=2"), "{deb}");
    let std = support.run_file("std", "fake-vmm.args");
    assert!(has_pair(&std, "--fw-cfg", "opt/com.ruxn.guesthouse/scale=1"), "{std}");
    let win = support.run_file("win", "fake-vmm.args");
    assert!(has_pair(&win, "--mtu", "1500"), "{win}");
    assert!(!win.contains("--fw-cfg"), "{win}");
    // A scale no guest takes is refused before anything starts.
    support.machine("odd", "linux");
    let odd = start("odd", r#","scale":3"#);
    assert!(!odd.ok && odd.error.unwrap().contains("not a scale"));
    let bad_hz = start("odd", r#","refresh_hz":241"#);
    assert!(!bad_hz.ok && bad_hz.error.unwrap().contains("refresh rate"));
    for id in ["deb", "std", "win"] {
        let off = format!(r#"{{"v":1,"id":2,"op":"force_off","machine":"{id}"}}"#);
        assert!(request(&agent, &off).ok);
        wait_state(&agent, id, "off");
    }
}

/// What the app's C function answers for machine `id` wanting `width` by `height` at `refresh_hz`.
fn want_at(id: &str, width: u32, height: u32, refresh_hz: u32) -> serde_json::Value {
    let name = id.to_string();
    let id = CString::new(id).unwrap();
    within(&format!("the screen size wanted for {name}"), move || {
        // SAFETY: a nul-terminated string; the answer is the core's and is freed by it.
        unsafe {
            let text = guesthouse_machine_set_wanted_screen(id.as_ptr(), width, height, 200, refresh_hz);
            let value = serde_json::from_str(CStr::from_ptr(text).to_str().unwrap()).unwrap();
            guesthouse_string_free(text);
            value
        }
    })
}

fn want(id: &str, width: u32, height: u32) -> serde_json::Value {
    want_at(id, width, height, 60)
}

#[test]
fn the_wanted_size_reaches_a_running_machine_and_nothing_else() {
    let support = Support::new("size");
    // The only test in this program that reads the environment.
    unsafe { std::env::set_var("GUESTHOUSE_SUPPORT_DIR", &support.0) };
    support.machine("deb", "linux");
    support.machine("hostnomodes", "linux");
    // One whose file names no modes, and whose window was small when it was last open.
    support.machine("grown", "windows");
    let folder = support.0.join("Machines/grown");
    let mut settings: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(folder.join("machine.json")).unwrap()).unwrap();
    settings.as_object_mut().unwrap().remove("modes");
    fs::write(folder.join("machine.json"), settings.to_string()).unwrap();
    fs::write(folder.join("screen-mode"), "1280x760@240\n").unwrap();
    let agent = support.agent();

    let stopped = want("deb", 2560, 1440);
    assert_eq!(stopped["applied"], false, "{stopped}");
    assert!(stopped["why"].as_str().unwrap().contains("not running"));

    for id in ["deb", "hostnomodes", "grown"] {
        let start = if id == "deb" {
            format!(r#"{{"v":1,"id":1,"op":"start","machine":"{id}","refresh_hz":240}}"#)
        } else {
            format!(r#"{{"v":1,"id":1,"op":"start","machine":"{id}"}}"#)
        };
        assert!(request(&agent, &start).ok);
        wait_state(&agent, id, "running");
    }
    assert!(support.run_file("deb", "fake-pvg-host.args").contains("@240"));
    let applied = want_at("deb", 2560, 1440, 240);
    assert_eq!(applied["applied"], true, "{applied}");
    assert_eq!(applied["mode"], "2560x1440@240");
    // Its file names its modes: the size alone goes, and the graphics process adds the named ones.
    assert_eq!(support.run_file("deb", "fake-pvg-host.modes"), "2560x1440@240\n");

    // The size it started at has no say in what a larger window offers.
    let started = support.run_file("grown", "fake-pvg-host.args");
    assert!(has_pair(&started, "--modes", "1280x760@240,640x480@240"), "{started}");
    assert_eq!(want_at("grown", 2560, 1520, 120)["mode"], "2560x1520@120");
    assert_eq!(
        support.run_file("grown", "fake-pvg-host.modes"),
        "2560x1520@120,1920x1080@120,1280x800@120,1024x768@120,640x480@120\n"
    );

    let refused = want("hostnomodes", 1280, 800);
    assert!(refused["error"].as_str().unwrap().contains("refused"), "{refused}");

    for id in ["deb", "hostnomodes", "grown"] {
        let off = format!(r#"{{"v":1,"id":2,"op":"force_off","machine":"{id}"}}"#);
        assert!(request(&agent, &off).ok);
        wait_state(&agent, id, "off");
    }
    // A second after the last one, and the machine is off again.
    let after = want("deb", 1280, 800);
    assert_eq!(after["applied"], false, "{after}");
}
