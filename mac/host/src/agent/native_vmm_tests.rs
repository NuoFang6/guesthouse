// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::mpsc;

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn wait_for_state(events: &mpsc::Receiver<String>, machine: &str, want: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seen = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Ok(line) = events.recv_timeout(left) else { break };
        let ev: serde_json::Value = serde_json::from_str(&line).unwrap();
        if ev["event"] == "state" && ev["machine"] == machine {
            let st = ev["state"].as_str().unwrap_or_default().to_owned();
            seen.push(st.clone());
            if st == want {
                return;
            }
            assert_ne!(st, "failed", "{machine} failed unexpectedly: {ev}");
        }
    }
    panic!("{machine} never reached {want}; saw {seen:?}");
}

#[test]
fn agent_auto_routes_linux_to_native_guesthouse_vmm_and_runs_full_lifecycle() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let machines = dir.path().join("Machines");
    let vm = machines.join("fed");
    let helpers = dir.path().join("Helpers");
    fs::create_dir_all(&vm).unwrap();
    fs::create_dir_all(&helpers).unwrap();

    fs::write(vm.join("disk.img"), vec![0x33u8; 65_536]).unwrap();
    fs::write(vm.join("code.fd"), b"uefi-code").unwrap();
    fs::write(vm.join("vars.fd"), b"uefi-vars").unwrap();
    fs::write(vm.join("kosmfb.rom"), b"rom").unwrap();
    fs::write(
        vm.join(store::MACHINE_FILE),
        serde_json::json!({
            "name": "Fedora",
            "kind": "linux",
            "cores": 4,
            "memory_mb": 4096,
            "disk": "disk.img",
            "firmware_code": "code.fd",
            "firmware_vars": "vars.fd",
            "tso": true,
            "memory_give_back": true,
            "host_swap_mb": 1024,
            "vmm": "auto"
        })
        .to_string(),
    )
    .unwrap();

    // Fake guesthouse-pvg-host + required sibling libkosm_host.dylib.
    let fake_host = helpers.join("guesthouse-pvg-host");
    fs::write(helpers.join(launch::KOSM_DYLIB), b"dylib").unwrap();
    write_exec(
        &fake_host,
        r#"#!/usr/bin/python3
import os, signal, socket, sys, time
args = sys.argv[1:]
sock_path = args[args.index("--socket") + 1]
if os.path.exists(sock_path):
    os.unlink(sock_path)
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.bind(sock_path)
s.listen(4)
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
while True:
    time.sleep(0.5)
"#,
    );

    // Dummy qemu-system-aarch64 (must NOT be executed when auto picks sibling guesthouse-vmm).
    let dummy_qemu = helpers.join("qemu-system-aarch64");
    write_exec(&dummy_qemu, "#!/bin/sh\necho 'QEMU SHOULD NOT RUN' >&2\nexit 99\n");

    // Fake sibling guesthouse-vmm implementing the frozen CLI flags and vmm.sock JSON RPC.
    let fake_vmm = helpers.join("guesthouse-vmm");
    write_exec(
        &fake_vmm,
        r#"#!/usr/bin/python3
import json, os, signal, socket, sys

args = sys.argv[1:]
with open("fake-vmm.args", "w", encoding="utf-8") as f:
    for a in args:
        f.write(a + "\n")

vmm_sock = args[args.index("--vmm-sock") + 1]
pid_file = args[args.index("--pid-file") + 1]
with open(pid_file, "w", encoding="ascii") as f:
    f.write(f"{os.getpid()}\n")

sys.stderr.write("guesthouse-vmm: started\n")
sys.stderr.flush()

if os.path.exists(vmm_sock):
    os.unlink(vmm_sock)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(vmm_sock)
srv.listen(8)

running = True

def cleanup(code):
    try:
        srv.close()
    except OSError:
        pass
    for p in (vmm_sock, pid_file):
        try:
            os.unlink(p)
        except OSError:
            pass
    sys.exit(code)

signal.signal(signal.SIGTERM, lambda *_: cleanup(0))

while True:
    conn, _ = srv.accept()
    with conn:
        data = b""
        while b"\n" not in data:
            chunk = conn.recv(4096)
            if not chunk:
                break
            data += chunk
        if not data:
            continue
        req = json.loads(data.decode("utf-8"))
        op = req.get("op")
        if op == "status":
            reply = {"ok": True, "running": running}
        elif op == "stop":
            running = False
            reply = {"ok": True}
        elif op == "cont":
            running = True
            reply = {"ok": True}
        elif op == "powerdown":
            conn.sendall((json.dumps({"ok": True}) + "\n").encode("utf-8"))
            cleanup(0)
        elif op == "quit":
            conn.sendall((json.dumps({"ok": True}) + "\n").encode("utf-8"))
            cleanup(0)
        else:
            reply = {"ok": False, "error": f"unknown {op}"}
        conn.sendall((json.dumps(reply) + "\n").encode("utf-8"))
"#,
    );

    let agent = Agent::new(Config {
        machines: machines.clone(),
        qemu: Some(dummy_qemu),
        rmhost: None,
        pvg_host: Some(fake_host),
        share: None,
        vdec: None,
        install: InstallConfig::default(),
        signed: false,
        shutdown_timeout: Duration::from_secs(5),
        second_press_after: Duration::from_secs(2),
        start_timeout: Duration::from_secs(10),
    });
    let (tx, rx) = mpsc::channel();
    let _sub = agent.subscribe(tx);

    // 1. Start Linux machine -> auto selects guesthouse-vmm and reaches Running via vmm.sock.
    let start_reply: serde_json::Value =
        serde_json::from_str(&agent.handle(r#"{"v":1,"id":1,"op":"start","machine":"fed"}"#)).unwrap();
    assert_eq!(start_reply["ok"], true, "{start_reply}");
    wait_for_state(&rx, "fed", "running");

    let run_dir = store::run_folder(&machines, "fed");
    assert_eq!(crate::vmm::detect_kind(&run_dir), crate::vmm::VmmKind::GuesthouseVmm);
    assert!(run_dir.join(crate::vmm::NATIVE_LOG_FILE).is_file());
    assert!(fs::read_to_string(run_dir.join(crate::vmm::NATIVE_LOG_FILE)).unwrap().contains("started"));
    assert!(!run_dir.join(crate::vmm::QEMU_CONTROL_SOCKET).exists());

    let emitted: Vec<String> =
        fs::read_to_string(run_dir.join("fake-vmm.args")).unwrap().lines().map(str::to_owned).collect();
    for pair in [
        ["--guest", "linux"],
        ["--acpi", "0"],
        ["--smbios", "1"],
        ["--cpus", "4"],
        ["--memory-mb", "4096"],
        ["--disk-controller", "nvme"],
        ["--disk-serial", "win0"],
        ["--disk-queues", "4"],
        ["--disk-flush", "barrier"],
        ["--disk-nocache", "0"],
        ["--ram-swap-mb", "1024"],
        ["--tso", "1"],
        ["--balloon", "1"],
        ["--pvg-slot", "0x10"],
        ["--pvg-kosm-only", "1"],
        ["--kosm-bus", "input+stream+audio"],
        ["--audio-rate", "48000"],
    ] {
        assert!(emitted.windows(2).any(|w| w == pair), "missing {pair:?} in {emitted:?}");
    }

    // 2. Live APFS snapshot over vmm.sock (`stop` -> clone `disk.img` & `vars.fd` -> `cont`).
    let snap_reply: serde_json::Value = serde_json::from_str(
        &agent.handle(r#"{"v":1,"id":2,"op":"snapshot","machine":"fed","name":"Live Native"}"#),
    )
    .unwrap();
    assert_eq!(snap_reply["ok"], true, "{snap_reply}");
    let snap_id = snap_reply["snapshot"]["id"].as_u64().unwrap();
    assert!(vm.join("Snapshots").join(snap_id.to_string()).join("disk.img").is_file());
    assert!(vm.join("Snapshots").join(snap_id.to_string()).join("vars.fd").is_file());

    // 3. Pause and continue over vmm.sock.
    assert!(agent.handle(r#"{"v":1,"id":3,"op":"pause","machine":"fed"}"#).contains(r#""ok":true"#));
    wait_for_state(&rx, "fed", "paused");
    assert!(agent.handle(r#"{"v":1,"id":4,"op":"continue","machine":"fed"}"#).contains(r#""ok":true"#));
    wait_for_state(&rx, "fed", "running");

    // 4. Graceful shutdown over vmm.sock (`powerdown`) -> clean `off` transition.
    assert!(agent.handle(r#"{"v":1,"id":5,"op":"shutdown","machine":"fed"}"#).contains(r#""ok":true"#));
    wait_for_state(&rx, "fed", "off");
}

#[test]
fn agent_explicit_native_routes_windows_to_guesthouse_vmm_with_pvg_and_kosm_bus() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let machines = dir.path().join("Machines");
    let win_native = machines.join("win11");
    let win_auto = machines.join("win11-auto");
    let win_tpm = machines.join("win11-tpm");
    let helpers = dir.path().join("Helpers");
    for d in [&win_native, &win_auto, &win_tpm, &helpers] {
        fs::create_dir_all(d).unwrap();
    }

    for (vm_dir, vmm_pref, tpm) in [
        (&win_native, "guesthouse-vmm", false),
        (&win_auto, "auto", false),
        (&win_tpm, "guesthouse-vmm", true),
    ] {
        fs::write(vm_dir.join("disk.img"), vec![0x44u8; 65_536]).unwrap();
        fs::write(vm_dir.join("code.fd"), b"uefi-code").unwrap();
        fs::write(vm_dir.join("vars.fd"), b"uefi-vars").unwrap();
        fs::write(vm_dir.join("kosmfb.rom"), b"rom").unwrap();
        fs::write(
            vm_dir.join(store::MACHINE_FILE),
            serde_json::json!({
                "name": "Windows 11",
                "kind": "windows",
                "cores": 4,
                "memory_mb": 4096,
                "disk": "disk.img",
                "firmware_code": "code.fd",
                "firmware_vars": "vars.fd",
                "tpm": tpm,
                "vmm": vmm_pref
            })
            .to_string(),
        )
        .unwrap();
    }

    let fake_host = helpers.join("guesthouse-pvg-host");
    fs::write(helpers.join(launch::KOSM_DYLIB), b"dylib").unwrap();
    write_exec(
        &fake_host,
        r#"#!/usr/bin/python3
import os, signal, socket, sys, time
args = sys.argv[1:]
sock_path = args[args.index("--socket") + 1]
if os.path.exists(sock_path):
    os.unlink(sock_path)
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.bind(sock_path)
s.listen(4)
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
while True:
    time.sleep(0.5)
"#,
    );

    let dummy_qemu = helpers.join("qemu-system-aarch64");
    write_exec(&dummy_qemu, "#!/bin/sh\necho 'QEMU_SELECTED' >&2\nexit 99\n");

    let fake_vmm = helpers.join("guesthouse-vmm");
    write_exec(
        &fake_vmm,
        r#"#!/usr/bin/python3
import json, os, signal, socket, sys

args = sys.argv[1:]
with open("fake-vmm.args", "w", encoding="utf-8") as f:
    for a in args:
        f.write(a + "\n")

vmm_sock = args[args.index("--vmm-sock") + 1]
pid_file = args[args.index("--pid-file") + 1]
with open(pid_file, "w", encoding="ascii") as f:
    f.write(f"{os.getpid()}\n")

if os.path.exists(vmm_sock):
    os.unlink(vmm_sock)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(vmm_sock)
srv.listen(8)

running = True

def cleanup(code):
    try:
        srv.close()
    except OSError:
        pass
    for p in (vmm_sock, pid_file):
        try:
            os.unlink(p)
        except OSError:
            pass
    sys.exit(code)

signal.signal(signal.SIGTERM, lambda *_: cleanup(0))

while True:
    conn, _ = srv.accept()
    with conn:
        data = b""
        while b"\n" not in data:
            chunk = conn.recv(4096)
            if not chunk:
                break
            data += chunk
        if not data:
            continue
        req = json.loads(data.decode("utf-8"))
        op = req.get("op")
        if op == "status":
            reply = {"ok": True, "running": running}
        elif op == "stop":
            running = False
            reply = {"ok": True}
        elif op == "cont":
            running = True
            reply = {"ok": True}
        elif op == "powerdown" or op == "quit":
            conn.sendall((json.dumps({"ok": True}) + "\n").encode("utf-8"))
            cleanup(0)
        else:
            reply = {"ok": False, "error": f"unknown {op}"}
        conn.sendall((json.dumps(reply) + "\n").encode("utf-8"))
"#,
    );

    let agent = Agent::new(Config {
        machines: machines.clone(),
        qemu: Some(dummy_qemu),
        rmhost: None,
        pvg_host: Some(fake_host),
        share: None,
        vdec: None,
        install: InstallConfig::default(),
        signed: false,
        shutdown_timeout: Duration::from_secs(5),
        second_press_after: Duration::from_secs(2),
        start_timeout: Duration::from_secs(10),
    });
    let (tx, rx) = mpsc::channel();
    let _sub = agent.subscribe(tx);

    // 1. Explicit native Windows 11 starts guesthouse-vmm with Profil B slot 0x06, ACPI,
    //    SMBIOS, NVMe, pvg-host, and kosm-bus.
    let start_reply: serde_json::Value =
        serde_json::from_str(&agent.handle(r#"{"v":1,"id":1,"op":"start","machine":"win11"}"#)).unwrap();
    assert_eq!(start_reply["ok"], true, "{start_reply}");
    wait_for_state(&rx, "win11", "running");

    let run_dir = store::run_folder(&machines, "win11");
    assert_eq!(crate::vmm::detect_kind(&run_dir), crate::vmm::VmmKind::GuesthouseVmm);
    let emitted: Vec<String> =
        fs::read_to_string(run_dir.join("fake-vmm.args")).unwrap().lines().map(str::to_owned).collect();
    for pair in [
        ["--guest", "windows"],
        ["--acpi", "1"],
        ["--smbios", "1"],
        ["--disk-controller", "nvme"],
        ["--disk-serial", "win0"],
        ["--pvg-slot", "0x06"],
        ["--pvg-hostmem-mb", "0"],
        ["--pvg-kosm-only", "1"],
        ["--kosm-bus", "input+stream"],
        ["--tso", "0"],
        ["--balloon", "0"],
    ] {
        assert!(emitted.windows(2).any(|w| w == pair), "missing {pair:?} in {emitted:?}");
    }
    assert!(emitted.windows(2).any(|w| w[0] == "--pvg-socket" && w[1].ends_with("/host.sock")));

    assert!(agent.handle(r#"{"v":1,"id":2,"op":"shutdown","machine":"win11"}"#).contains(r#""ok":true"#));
    wait_for_state(&rx, "win11", "off");

    // 2. Windows with vmm="auto" stays on QEMU (refused by dummy QEMU probe, never hits native).
    let auto_reply: serde_json::Value =
        serde_json::from_str(&agent.handle(r#"{"v":1,"id":3,"op":"start","machine":"win11-auto"}"#)).unwrap();
    assert_eq!(auto_reply["ok"], false, "dummy qemu must reject auto-routed windows: {auto_reply}");
    assert!(!store::run_folder(&machines, "win11-auto").join("fake-vmm.args").exists());

    // 3. Windows with vmm="guesthouse-vmm" and tpm=true is allowed natively (never rejected
    //    with the legacy "Virtual TPM 2.0 requires QEMU." refusal).
    let tpm_reply: serde_json::Value =
        serde_json::from_str(&agent.handle(r#"{"v":1,"id":4,"op":"start","machine":"win11-tpm"}"#)).unwrap();
    if tpm_reply["ok"] == false {
        let err = tpm_reply["error"].as_str().unwrap_or_default();
        assert!(
            err.contains("swtpm was not found"),
            "expected missing swtpm error rather than QEMU-only refusal, got: {err}"
        );
    } else {
        wait_for_state(&rx, "win11-tpm", "running");
        let tpm_run = store::run_folder(&machines, "win11-tpm");
        let tpm_emitted: Vec<String> =
            fs::read_to_string(tpm_run.join("fake-vmm.args")).unwrap().lines().map(str::to_owned).collect();
        assert!(
            tpm_emitted.windows(2).any(|w| w[0] == "--tpm-socket" && w[1].ends_with("/tpm.sock")),
            "expected --tpm-socket in {tpm_emitted:?}"
        );
        assert!(
            agent.handle(r#"{"v":1,"id":5,"op":"shutdown","machine":"win11-tpm"}"#).contains(r#""ok":true"#)
        );
        wait_for_state(&rx, "win11-tpm", "off");
    }
}

#[test]
fn agent_existing_fedora_without_vmm_key_uses_native_and_falls_back_cleanly_to_qemu() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let machines = dir.path().join("Machines");
    let helpers_with_vmm = dir.path().join("HelpersWithVmm");
    let helpers_no_vmm = dir.path().join("HelpersNoVmm");
    for d in [&machines, &helpers_with_vmm, &helpers_no_vmm] {
        fs::create_dir_all(d).unwrap();
    }

    let make_vm = |id: &str, extra: serde_json::Value| {
        let vm = machines.join(id);
        fs::create_dir_all(&vm).unwrap();
        fs::write(vm.join("disk.img"), vec![0x22u8; 65_536]).unwrap();
        fs::write(vm.join("extra.img"), vec![0x11u8; 4_096]).unwrap();
        fs::write(vm.join("code.fd"), b"uefi-code").unwrap();
        fs::write(vm.join("vars.fd"), b"uefi-vars").unwrap();
        fs::write(vm.join("kosmfb.rom"), b"rom").unwrap();
        let mut obj = serde_json::json!({
            "name": id,
            "kind": "linux",
            "cores": 4,
            "memory_mb": 2048,
            "disk": "disk.img",
            "firmware_code": "code.fd",
            "firmware_vars": "vars.fd",
            "tso": true,
            "memory_give_back": true
        });
        if let (Some(base), Some(add)) = (obj.as_object_mut(), extra.as_object()) {
            for (k, v) in add {
                base.insert(k.clone(), v.clone());
            }
        }
        fs::write(vm.join(store::MACHINE_FILE), obj.to_string()).unwrap();
    };

    // Existing Fedora VM with NO "vmm" key at all (implicit "auto", default sound on).
    make_vm("fed-legacy", serde_json::json!({}));
    // Existing Fedora VM with sound explicitly off -> omits Kosm-Audio service.
    make_vm("fed-muted", serde_json::json!({ "sound": false }));
    // Explicit QEMU override even when guesthouse-vmm is bundled.
    make_vm("fed-qemu", serde_json::json!({ "vmm": "qemu" }));
    // Remote View, MCP control, and read-only extra disk now route to native guesthouse-vmm in auto mode.
    make_vm("fed-remote", serde_json::json!({ "allow_remote_view": true }));
    make_vm("fed-mcp", serde_json::json!({ "allow_mcp": true }));
    make_vm(
        "fed-ro-extra",
        serde_json::json!({ "extra_disks": [{ "path": "extra.img", "read_only": true, "controller": "virtio-blk" }] }),
    );
    // Legacy 9p shared folder without "vmm" key -> still falls back to QEMU in auto mode.
    make_vm("fed-9p", serde_json::json!({ "shared_folder": "/tmp", "shared_folder_virtiofs": false }));
    // Legacy 9p shared folder with explicit native -> must be refused with a clear error.
    make_vm(
        "fed-9p-native",
        serde_json::json!({
            "vmm": "guesthouse-vmm",
            "shared_folder": "/tmp",
            "shared_folder_virtiofs": false
        }),
    );

    let fake_host_script = r#"#!/usr/bin/python3
import os, signal, socket, sys, time
args = sys.argv[1:]
sock_path = args[args.index("--socket") + 1]
if os.path.exists(sock_path):
    os.unlink(sock_path)
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.bind(sock_path)
s.listen(4)
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
while True:
    time.sleep(0.5)
"#;
    let fake_vmm_script = r#"#!/usr/bin/python3
import json, os, signal, socket, sys
args = sys.argv[1:]
with open("fake-vmm.args", "w", encoding="utf-8") as f:
    for a in args:
        f.write(a + "\n")
vmm_sock = args[args.index("--vmm-sock") + 1]
pid_file = args[args.index("--pid-file") + 1]
with open(pid_file, "w", encoding="ascii") as f:
    f.write(f"{os.getpid()}\n")
if os.path.exists(vmm_sock):
    os.unlink(vmm_sock)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(vmm_sock)
srv.listen(8)
def cleanup(code):
    try:
        srv.close()
    except OSError:
        pass
    for p in (vmm_sock, pid_file):
        try:
            os.unlink(p)
        except OSError:
            pass
    sys.exit(code)
signal.signal(signal.SIGTERM, lambda *_: cleanup(0))
while True:
    conn, _ = srv.accept()
    with conn:
        data = b""
        while b"\n" not in data:
            chunk = conn.recv(4096)
            if not chunk:
                break
            data += chunk
        if not data:
            continue
        req = json.loads(data.decode("utf-8"))
        op = req.get("op")
        if op == "status":
            conn.sendall(b'{"ok":true,"running":true}\n')
        elif op in ("powerdown", "quit"):
            conn.sendall(b'{"ok":true}\n')
            cleanup(0)
        else:
            conn.sendall(b'{"ok":true}\n')
"#;
    let sentinel_qemu_script = "#!/bin/sh\necho 'QEMU_FALLBACK_PROBE' >&2\nexit 99\n";

    for h in [&helpers_with_vmm, &helpers_no_vmm] {
        fs::write(h.join(launch::KOSM_DYLIB), b"dylib").unwrap();
        write_exec(&h.join("guesthouse-pvg-host"), fake_host_script);
        write_exec(&h.join("qemu-system-aarch64"), sentinel_qemu_script);
    }
    write_exec(&helpers_with_vmm.join("guesthouse-vmm"), fake_vmm_script);

    // A) Bundle WITH guesthouse-vmm:
    let agent_native = Agent::new(Config {
        machines: machines.clone(),
        qemu: Some(helpers_with_vmm.join("qemu-system-aarch64")),
        rmhost: None,
        pvg_host: Some(helpers_with_vmm.join("guesthouse-pvg-host")),
        share: None,
        vdec: None,
        install: InstallConfig::default(),
        signed: false,
        shutdown_timeout: Duration::from_secs(5),
        second_press_after: Duration::from_secs(2),
        start_timeout: Duration::from_secs(10),
    });
    let (tx, rx) = mpsc::channel();
    let _sub = agent_native.subscribe(tx);

    // 1. Existing Fedora without "vmm" key auto-starts on guesthouse-vmm with NVMe default.
    let r: serde_json::Value =
        serde_json::from_str(&agent_native.handle(r#"{"v":1,"id":1,"op":"start","machine":"fed-legacy"}"#))
            .unwrap();
    assert_eq!(r["ok"], true, "{r}");
    wait_for_state(&rx, "fed-legacy", "running");
    let run_dir = store::run_folder(&machines, "fed-legacy");
    assert_eq!(crate::vmm::detect_kind(&run_dir), crate::vmm::VmmKind::GuesthouseVmm);
    let emitted: Vec<String> =
        fs::read_to_string(run_dir.join("fake-vmm.args")).unwrap().lines().map(str::to_owned).collect();
    assert!(emitted.windows(2).any(|w| w == ["--disk-controller", "nvme"]), "{emitted:?}");
    assert!(
        emitted.windows(2).any(|w| w == ["--kosm-bus", "input+stream+audio"]),
        "expected Kosm-Audio enabled when sound is on: {emitted:?}"
    );
    assert!(
        emitted.windows(2).any(|w| w == ["--audio-rate", "48000"]),
        "expected --audio-rate 48000 when sound is on: {emitted:?}"
    );
    assert!(
        agent_native
            .handle(r#"{"v":1,"id":2,"op":"shutdown","machine":"fed-legacy"}"#)
            .contains(r#""ok":true"#)
    );
    wait_for_state(&rx, "fed-legacy", "off");

    // 1b. Fedora with sound=false omits Kosm-Audio.
    let r_muted: serde_json::Value =
        serde_json::from_str(&agent_native.handle(r#"{"v":1,"id":21,"op":"start","machine":"fed-muted"}"#))
            .unwrap();
    assert_eq!(r_muted["ok"], true, "{r_muted}");
    wait_for_state(&rx, "fed-muted", "running");
    let muted_run = store::run_folder(&machines, "fed-muted");
    let muted_emitted: Vec<String> =
        fs::read_to_string(muted_run.join("fake-vmm.args")).unwrap().lines().map(str::to_owned).collect();
    assert!(
        muted_emitted.windows(2).any(|w| w == ["--kosm-bus", "input+stream"]),
        "expected Kosm-Audio omitted when sound is off: {muted_emitted:?}"
    );
    assert!(
        !muted_emitted.iter().any(|a| a == "--audio-rate"),
        "unexpected --audio-rate when sound is off: {muted_emitted:?}"
    );
    assert!(
        agent_native
            .handle(r#"{"v":1,"id":22,"op":"shutdown","machine":"fed-muted"}"#)
            .contains(r#""ok":true"#)
    );
    wait_for_state(&rx, "fed-muted", "off");

    // 2. Remote View, MCP control, and read-only extra disk all auto-route to guesthouse-vmm.
    for (req_id, stop_id, vm_id) in [(4, 40, "fed-remote"), (5, 50, "fed-mcp"), (6, 60, "fed-ro-extra")] {
        let reply: serde_json::Value = serde_json::from_str(
            &agent_native.handle(&format!(r#"{{"v":1,"id":{req_id},"op":"start","machine":"{vm_id}"}}"#)),
        )
        .unwrap();
        assert_eq!(reply["ok"], true, "{vm_id} must auto-start on guesthouse-vmm: {reply}");
        wait_for_state(&rx, vm_id, "running");
        let vm_run = store::run_folder(&machines, vm_id);
        assert_eq!(crate::vmm::detect_kind(&vm_run), crate::vmm::VmmKind::GuesthouseVmm);
        let vm_args: Vec<String> =
            fs::read_to_string(vm_run.join("fake-vmm.args")).unwrap().lines().map(str::to_owned).collect();
        if vm_id == "fed-ro-extra" {
            assert!(
                vm_args.windows(2).any(|w| {
                    w[0] == "--disk-spec"
                        && w[1].contains(r#""read_only":true"#)
                        && w[1].contains(r#""controller":"virtio-blk""#)
                }),
                "fed-ro-extra must emit read-only --disk-spec: {vm_args:?}"
            );
        }
        assert!(
            agent_native
                .handle(&format!(r#"{{"v":1,"id":{stop_id},"op":"shutdown","machine":"{vm_id}"}}"#))
                .contains(r#""ok":true"#)
        );
        wait_for_state(&rx, vm_id, "off");
    }

    // 3. Explicit vmm="qemu" and legacy 9p shared folder route to QEMU
    //    (rejected by sentinel QEMU's pvg-fwd probe, never invoking fake-vmm).
    for (req_id, vm_id) in [(3, "fed-qemu"), (31, "fed-9p")] {
        let reply: serde_json::Value = serde_json::from_str(
            &agent_native.handle(&format!(r#"{{"v":1,"id":{req_id},"op":"start","machine":"{vm_id}"}}"#)),
        )
        .unwrap();
        assert_eq!(reply["ok"], false, "{vm_id} must hit sentinel QEMU probe: {reply}");
        assert!(!store::run_folder(&machines, vm_id).join("fake-vmm.args").exists());
    }

    // 4. Explicit vmm="guesthouse-vmm" with a legacy 9p shared folder is refused with a clear error.
    let ninep_err: serde_json::Value = serde_json::from_str(
        &agent_native.handle(r#"{"v":1,"id":7,"op":"start","machine":"fed-9p-native"}"#),
    )
    .unwrap();
    assert_eq!(ninep_err["ok"], false, "{ninep_err}");
    assert!(
        ninep_err["error"].as_str().unwrap_or_default().contains("9p"),
        "expected legacy 9p blocker: {ninep_err}"
    );

    // B) Bundle WITHOUT guesthouse-vmm: implicit auto on fed-legacy cleanly falls back to QEMU.
    let agent_fallback = Agent::new(Config {
        machines: machines.clone(),
        qemu: Some(helpers_no_vmm.join("qemu-system-aarch64")),
        rmhost: None,
        pvg_host: Some(helpers_no_vmm.join("guesthouse-pvg-host")),
        share: None,
        vdec: None,
        install: InstallConfig::default(),
        signed: false,
        shutdown_timeout: Duration::from_secs(5),
        second_press_after: Duration::from_secs(2),
        start_timeout: Duration::from_secs(10),
    });
    let _ = fs::remove_file(run_dir.join("fake-vmm.args"));
    let fb: serde_json::Value =
        serde_json::from_str(&agent_fallback.handle(r#"{"v":1,"id":8,"op":"start","machine":"fed-legacy"}"#))
            .unwrap();
    assert_eq!(fb["ok"], false, "missing guesthouse-vmm must fall back to sentinel QEMU: {fb}");
    assert!(!run_dir.join("fake-vmm.args").exists());
}

#[test]
fn agent_auto_routes_kosm_bus_ready_windows_webdav_live_disc_and_manual_linux_iso() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let machines = dir.path().join("Support/Machines");
    let helpers = dir.path().join("Helpers");
    let shared = dir.path().join("Shared");
    let win_dir = machines.join("win-ready");
    let iso_dir = machines.join("lin-manual");
    for d in [&helpers, &shared, &win_dir, &iso_dir] {
        fs::create_dir_all(d).unwrap();
    }

    let data_iso = dir.path().join("tools.iso");
    let custom_iso = dir.path().join("custom.iso");
    fs::write(&data_iso, b"iso-data").unwrap();
    fs::write(&custom_iso, b"linux-iso").unwrap();

    for vm_dir in [&win_dir, &iso_dir] {
        fs::write(vm_dir.join("disk.img"), vec![0x55u8; 65_536]).unwrap();
        fs::write(vm_dir.join("code.fd"), b"uefi-code").unwrap();
        fs::write(vm_dir.join("vars.fd"), b"uefi-vars").unwrap();
        fs::write(vm_dir.join("kosmfb.rom"), b"rom").unwrap();
    }
    fs::write(win_dir.join(crate::vmm::VmmRoutingContext::WINDOWS_KOSM_BUS_MARKER), "").unwrap();
    fs::write(
        win_dir.join(store::MACHINE_FILE),
        serde_json::json!({
            "name": "Win11 Ready",
            "kind": "windows",
            "cores": 4,
            "memory_mb": 4096,
            "disk": "disk.img",
            "firmware_code": "code.fd",
            "firmware_vars": "vars.fd",
            "shared_folder": shared.display().to_string(),
            "vmm": "auto"
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        iso_dir.join(store::MACHINE_FILE),
        serde_json::json!({
            "name": "Manual Linux",
            "kind": "linux",
            "cores": 2,
            "memory_mb": 2048,
            "disk": "disk.img",
            "firmware_code": "code.fd",
            "firmware_vars": "vars.fd",
            "manual_linux": true,
            "installer": custom_iso.display().to_string(),
            "vmm": "auto"
        })
        .to_string(),
    )
    .unwrap();

    fs::write(helpers.join(launch::KOSM_DYLIB), b"dylib").unwrap();
    write_exec(
        &helpers.join("guesthouse-pvg-host"),
        r#"#!/usr/bin/python3
import os, signal, socket, sys, time
sock_path = sys.argv[sys.argv.index("--socket") + 1]
if os.path.exists(sock_path): os.unlink(sock_path)
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.bind(sock_path); s.listen(4)
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
while True: time.sleep(0.5)
"#,
    );
    write_exec(
        &helpers.join("guesthouse-share"),
        r#"#!/usr/bin/python3
import os, signal, socket, sys, time
sock_path = sys.argv[sys.argv.index("--socket") + 1]
if os.path.exists(sock_path): os.unlink(sock_path)
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.bind(sock_path); s.listen(4)
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
while True: time.sleep(0.5)
"#,
    );
    write_exec(&helpers.join("qemu-system-aarch64"), "#!/bin/sh\necho 'QEMU_UNEXPECTED' >&2\nexit 99\n");
    write_exec(
        &helpers.join("guesthouse-vmm"),
        r#"#!/usr/bin/python3
import json, os, signal, socket, sys
args = sys.argv[1:]
with open("fake-vmm.args", "w", encoding="utf-8") as f:
    for a in args: f.write(a + "\n")
vmm_sock = args[args.index("--vmm-sock") + 1]
pid_file = args[args.index("--pid-file") + 1]
with open(pid_file, "w", encoding="ascii") as f: f.write(f"{os.getpid()}\n")
if os.path.exists(vmm_sock): os.unlink(vmm_sock)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(vmm_sock); srv.listen(8)
disc_ops = []
def cleanup(code):
    try: srv.close()
    except OSError: pass
    for p in (vmm_sock, pid_file):
        try: os.unlink(p)
        except OSError: pass
    sys.exit(code)
signal.signal(signal.SIGTERM, lambda *_: cleanup(0))
while True:
    conn, _ = srv.accept()
    with conn:
        data = b""
        while b"\n" not in data:
            chunk = conn.recv(4096)
            if not chunk: break
            data += chunk
        if not data: continue
        req = json.loads(data.decode("utf-8"))
        op = req.get("op")
        if op == "status":
            conn.sendall(b'{"ok":true,"running":true}\n')
        elif op == "disc_change":
            disc_ops.append(req.get("path"))
            with open("disc.ops", "w", encoding="utf-8") as f: json.dump(disc_ops, f)
            conn.sendall(b'{"ok":true}\n')
        elif op in ("powerdown", "quit"):
            conn.sendall(b'{"ok":true}\n'); cleanup(0)
        else:
            conn.sendall(b'{"ok":true}\n')
"#,
    );

    let agent = Agent::new(Config {
        machines: machines.clone(),
        qemu: Some(helpers.join("qemu-system-aarch64")),
        rmhost: None,
        pvg_host: Some(helpers.join("guesthouse-pvg-host")),
        share: Some(helpers.join("guesthouse-share")),
        vdec: None,
        install: InstallConfig::default(),
        signed: false,
        shutdown_timeout: Duration::from_secs(5),
        second_press_after: Duration::from_secs(2),
        start_timeout: Duration::from_secs(10),
    });
    let (tx, rx) = mpsc::channel();
    let _sub = agent.subscribe(tx);

    // 1. Kosm-Bus-ready Windows 11 with WebDAV share auto-starts on guesthouse-vmm, emits
    //    --net-guestfwd over virtio-net-pci and NVMe stick --disk-spec, and handles live Op::Disc.
    let r: serde_json::Value =
        serde_json::from_str(&agent.handle(r#"{"v":1,"id":1,"op":"start","machine":"win-ready"}"#)).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    wait_for_state(&rx, "win-ready", "running");

    let win_run = store::run_folder(&machines, "win-ready");
    assert_eq!(crate::vmm::detect_kind(&win_run), crate::vmm::VmmKind::GuesthouseVmm);
    let win_args: Vec<String> =
        fs::read_to_string(win_run.join("fake-vmm.args")).unwrap().lines().map(str::to_owned).collect();
    let expected_fwd = format!("10.0.2.4:80:{}", win_run.join(launch::WEBDAV_SOCKET).display());
    assert!(win_args.windows(2).any(|w| w == ["--kosm-bus", "input+stream"]), "{win_args:?}");
    assert!(
        win_args.windows(2).any(|w| w[0] == "--net-guestfwd" && w[1] == expected_fwd),
        "missing WebDAV --net-guestfwd {expected_fwd} in {win_args:?}"
    );
    assert!(
        win_args.windows(2).any(|w| {
            w[0] == "--disk-spec"
                && w[1].contains(r#""controller":"nvme""#)
                && w[1].contains(r#""serial":"stick""#)
        }),
        "missing NVMe stick --disk-spec in {win_args:?}"
    );

    let insert_req = serde_json::json!({
        "v": 1, "id": 2, "op": "disc", "machine": "win-ready", "path": data_iso.display().to_string()
    })
    .to_string();
    assert!(agent.handle(&insert_req).contains(r#""ok":true"#));
    assert!(agent.handle(r#"{"v":1,"id":3,"op":"disc","machine":"win-ready"}"#).contains(r#""ok":true"#));
    let recorded: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(win_run.join("disc.ops")).unwrap()).unwrap();
    assert_eq!(recorded, serde_json::json!([data_iso.display().to_string(), null]));

    assert!(agent.handle(r#"{"v":1,"id":4,"op":"shutdown","machine":"win-ready"}"#).contains(r#""ok":true"#));
    wait_for_state(&rx, "win-ready", "off");

    // 2. Manual Linux ISO auto-starts on guesthouse-vmm with --cdrom, --boot-order cd,hd,
    //    and --serial-sock (without --console-log).
    let r2: serde_json::Value =
        serde_json::from_str(&agent.handle(r#"{"v":1,"id":5,"op":"start","machine":"lin-manual"}"#)).unwrap();
    assert_eq!(r2["ok"], true, "{r2}");
    wait_for_state(&rx, "lin-manual", "running");

    let iso_run = store::run_folder(&machines, "lin-manual");
    let iso_args: Vec<String> =
        fs::read_to_string(iso_run.join("fake-vmm.args")).unwrap().lines().map(str::to_owned).collect();
    assert!(iso_args.windows(2).any(|w| w[0] == "--cdrom" && w[1] == custom_iso.display().to_string()));
    assert!(iso_args.windows(2).any(|w| w == ["--boot-order", "cd,hd"]));
    assert!(
        iso_args.windows(2).any(|w| w[0] == "--serial-sock" && w[1].ends_with("/serial.sock")),
        "{iso_args:?}"
    );
    assert!(!iso_args.iter().any(|a| a == "--console-log"), "{iso_args:?}");

    assert!(
        agent.handle(r#"{"v":1,"id":6,"op":"shutdown","machine":"lin-manual"}"#).contains(r#""ok":true"#)
    );
    wait_for_state(&rx, "lin-manual", "off");
}
