// SPDX-License-Identifier: GPL-2.0-or-later

use std::io::{BufRead, BufReader};
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::AtomicUsize;

use super::*;
use crate::traits::{AccelStats, BlockStats, VcpuAccelStats, VcpuExitCounts, VmStatus};

struct FakeTarget {
    running: Mutex<bool>,
    powerdown_called: AtomicBool,
    quit_called: AtomicBool,
    mixer: Mutex<(u8, bool)>,
    accel_stats_calls: AtomicUsize,
    stop_delay: Duration,
    stop_fail_msg: Option<String>,
    sent_keys: Mutex<Vec<String>>,
    sent_inputs: Mutex<Vec<Vec<VmmInputEvent>>>,
}

impl FakeTarget {
    fn new() -> Self {
        Self {
            running: Mutex::new(true),
            powerdown_called: AtomicBool::new(false),
            quit_called: AtomicBool::new(false),
            mixer: Mutex::new((85, false)),
            accel_stats_calls: AtomicUsize::new(0),
            stop_delay: Duration::ZERO,
            stop_fail_msg: None,
            sent_keys: Mutex::new(Vec::new()),
            sent_inputs: Mutex::new(Vec::new()),
        }
    }

    fn take_inputs(&self) -> Vec<Vec<VmmInputEvent>> {
        std::mem::take(&mut *self.sent_inputs.lock().unwrap())
    }
}

impl VmControlTarget for FakeTarget {
    fn status(&self) -> VmStatus {
        let running = *self.running.lock().unwrap();
        VmStatus { running, paused: !running, online_vcpus: 4, total_vcpus: 4, exit_reason: None }
    }
    fn stop(&self) -> Result<(), String> {
        if !self.stop_delay.is_zero() {
            thread::sleep(self.stop_delay);
        }
        if let Some(ref msg) = self.stop_fail_msg {
            return Err(msg.clone());
        }
        *self.running.lock().unwrap() = false;
        Ok(())
    }
    fn cont(&self) -> Result<(), String> {
        *self.running.lock().unwrap() = true;
        Ok(())
    }
    fn powerdown(&self) -> Result<(), String> {
        self.powerdown_called.store(true, Ordering::Release);
        Ok(())
    }
    fn reset(&self) -> Result<(), String> {
        Ok(())
    }
    fn quit(&self) {
        self.quit_called.store(true, Ordering::Release);
    }
    fn send_key(&self, qcode: &str) -> Result<(), String> {
        self.sent_keys.lock().unwrap().push(qcode.to_string());
        Ok(())
    }
    fn send_input(&self, events: &[VmmInputEvent]) -> Result<(), String> {
        self.sent_inputs.lock().unwrap().push(events.to_vec());
        Ok(())
    }
    fn block_stats(&self) -> BlockStats {
        BlockStats { hd_wr_bytes: 99_000, hd_rd_bytes: 44_000, cd_rd_bytes: 0 }
    }
    fn audio_mixer(&self, desired: Option<(u8, bool)>) -> Result<(u8, bool), String> {
        let mut g = self.mixer.lock().unwrap();
        if let Some(d) = desired {
            *g = d;
        }
        Ok(*g)
    }
    fn accel_stats(&self) -> AccelStats {
        self.accel_stats_calls.fetch_add(1, Ordering::Relaxed);
        AccelStats {
            tso_enabled: true,
            online_vcpus: 4,
            total_vcpus: 4,
            wfi_time_ns: 1_234_567,
            psci_suspend_count: 17,
            vcpus: vec![VcpuAccelStats {
                vcpu_index: 0,
                online: true,
                exec_time_ns: 5_000_000,
                wfi_time_ns: 1_234_567,
                thread_cpu_ns: 6_000_000,
                psci_suspend_count: 17,
                tso_enabled: true,
                cntv_ctl_el0: 0,
                cntp_ctl_el0: 0,
                exits: VcpuExitCounts::default(),
            }],
        }
    }
    fn tso_enabled(&self) -> bool {
        true
    }
}

fn read_capped_reply<R: BufRead>(reader: &mut R) -> String {
    let mut buf = Vec::new();
    loop {
        let avail = reader.fill_buf().unwrap();
        if avail.is_empty() {
            break;
        }
        if let Some(nl) = avail.iter().position(|&b| b == b'\n') {
            buf.extend_from_slice(&avail[..=nl]);
            reader.consume(nl + 1);
            break;
        }
        let n = avail.len();
        assert!(buf.len() + n <= MAX_REQUEST_BYTES);
        buf.extend_from_slice(avail);
        reader.consume(n);
    }
    String::from_utf8(buf).unwrap()
}

fn rpc_on(stream: &mut UnixStream, req: Value) -> Value {
    writeln!(stream, "{req}").unwrap();
    stream.flush().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let line = read_capped_reply(&mut reader);
    serde_json::from_str(&line).unwrap()
}

fn rpc(sock: &Path, req: Value) -> Value {
    let mut s = UnixStream::connect(sock).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    rpc_on(&mut s, req)
}

#[test]
fn control_server_handles_full_native_control_rpc_over_unix_socket() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let sock = dir.path().join("vmm.sock");
    let target = Arc::new(FakeTarget::new());
    let mut server = ControlServer::start(sock.clone(), target.clone()).unwrap();

    assert_eq!(fs::symlink_metadata(&sock).unwrap().mode() & 0o777, 0o600);

    let st = rpc(&sock, json!({"op": "status"}));
    assert_eq!(
        (&st["ok"], &st["running"], &st["cpus"], &st["tso"]),
        (&json!(true), &json!(true), &json!(4), &json!(true))
    );
    assert_eq!(target.accel_stats_calls.load(Ordering::Relaxed), 0);

    assert_eq!(rpc(&sock, json!({"op": "stop"}))["ok"], true);
    assert_eq!(rpc(&sock, json!({"op": "status"}))["running"], false);
    assert_eq!(rpc(&sock, json!({"op": "cont"}))["ok"], true);
    assert_eq!(rpc(&sock, json!({"op": "status"}))["running"], true);

    let bs = rpc(&sock, json!({"op": "blockstats"}));
    assert_eq!(
        (&bs["ok"], &bs["hd_wr_bytes"], &bs["hd_rd_bytes"], &bs["cd_rd_bytes"]),
        (&json!(true), &json!(99_000), &json!(44_000), &json!(0))
    );

    let acc = rpc(&sock, json!({"op": "accel_stats"}));
    assert_eq!(
        (&acc["ok"], &acc["tso_enabled"], &acc["psci_suspend_count"], &acc["vcpus"][0]["wfi_time_ns"]),
        (&json!(true), &json!(true), &json!(17), &json!(1_234_567))
    );

    let mx = rpc(&sock, json!({"op": "audio_mixer", "level": 204, "muted": true}));
    assert_eq!((&mx["ok"], &mx["level"], &mx["muted"]), (&json!(true), &json!(204), &json!(true)));

    assert_eq!(rpc(&sock, json!({"op": "send_key", "qcode": "spc"}))["ok"], true);
    assert_eq!(target.sent_keys.lock().unwrap().as_slice(), &["spc"]);
    assert_eq!(rpc(&sock, json!({"op": "powerdown"}))["ok"], true);
    assert!(target.powerdown_called.load(Ordering::Acquire));
    assert_eq!(rpc(&sock, json!({"op": "disc_eject"}))["ok"], false);

    assert_eq!(rpc(&sock, json!({"op": "quit"}))["ok"], true);
    let deadline = Instant::now() + Duration::from_secs(1);
    while !target.quit_called.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "quit not delivered");
        thread::sleep(Duration::from_millis(2));
    }

    server.shutdown();
    assert!(!sock.exists());
}

#[test]
fn t_stop_1_control_server_multiclient_idle_slow_stop_and_oversized_line() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let sock = dir.path().join("vmm.sock");
    let mut ft = FakeTarget::new();
    ft.stop_delay = Duration::from_millis(250);
    ft.stop_fail_msg = Some("vcpu stuck".to_string());
    let target = Arc::new(ft);
    let mut server = ControlServer::start(sock.clone(), target.clone()).unwrap();

    // Client 1 connects and stays idle with an incomplete line.
    let mut idle_client = UnixStream::connect(&sock).unwrap();
    idle_client.write_all(b"{\"op\":").unwrap();
    idle_client.flush().unwrap();

    // Client 2 starts a slow failing `stop` RPC on a background thread.
    let sock_stop = sock.clone();
    let stop_handle = thread::spawn(move || rpc(&sock_stop, json!({"op": "stop"})));
    thread::sleep(Duration::from_millis(30));

    // Client 3 must still get an immediate `status` reply while Client 1 is idle and Client 2 is in `stop()`.
    let t0 = Instant::now();
    let st = rpc(&sock, json!({"op": "status"}));
    assert_eq!((&st["ok"], &st["running"]), (&json!(true), &json!(true)));
    assert!(t0.elapsed() < Duration::from_millis(150), "status was starved by idle/stop clients");

    // Client 4 sends an oversized line (> 64 KiB) and must be rejected with valid JSON.
    let mut big_client = UnixStream::connect(&sock).unwrap();
    big_client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut oversized = vec![b'x'; MAX_REQUEST_BYTES + 128];
    oversized.push(b'\n');
    let _ = big_client.write_all(&oversized);
    let mut reader = BufReader::new(big_client);
    let err_val: Value = serde_json::from_str(&read_capped_reply(&mut reader)).unwrap();
    assert_eq!(err_val["ok"], false);
    assert!(err_val["error"].as_str().unwrap_or("").contains("maximum line length"));

    // Client 5 sends `quit` concurrently while Client 1 is still connected idle.
    assert_eq!(rpc(&sock, json!({"op": "quit"}))["ok"], true);
    let deadline = Instant::now() + Duration::from_secs(1);
    while !target.quit_called.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "quit not delivered");
        thread::sleep(Duration::from_millis(2));
    }

    // Client 2's slow `stop` completes with its error reply.
    let stop_reply = stop_handle.join().unwrap();
    assert_eq!((&stop_reply["ok"], &stop_reply["error"]), (&json!(false), &json!("vcpu stuck")));

    // Shutdown must return immediately even though `idle_client` is still open.
    let t_shut = Instant::now();
    server.shutdown();
    assert!(t_shut.elapsed() < Duration::from_secs(1), "shutdown hung on idle client");
    drop(idle_client);
}

#[test]
fn send_input_parses_all_event_kinds_and_enforces_batch_cap() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let sock = dir.path().join("vmm.sock");
    let target = Arc::new(FakeTarget::new());
    let mut server = ControlServer::start(sock.clone(), target.clone()).unwrap();

    // Send a batch covering key (evdev & qcode), btn (evdev BTN_RIGHT & name), rel, abs, wheel, sync.
    let req = json!({
        "op": "send_input",
        "events": [
            {"kind": "key", "code": 30, "down": true},
            {"kind": "key", "qcode": "a", "value": 0},
            {"kind": "btn", "code": 273, "down": true},
            {"kind": "btn", "button": "right", "down": false},
            {"kind": "rel", "axis": "x", "value": -12},
            {"kind": "abs", "code": 0, "value": 40000},
            {"kind": "abs", "axis": "y", "value": -5},
            {"kind": "wheel", "code": 0, "value": -2},
            {"kind": "sync"}
        ]
    });
    assert_eq!(rpc(&sock, req)["ok"], true);

    let batches = target.take_inputs();
    assert_eq!(batches.len(), 1);
    assert_eq!(
        batches[0],
        vec![
            VmmInputEvent::Key { code: 30, down: true },
            VmmInputEvent::Key { code: 30, down: false },
            VmmInputEvent::Button { code: input::KOSM_BTN_RIGHT, down: true },
            VmmInputEvent::Button { code: input::KOSM_BTN_RIGHT, down: false },
            VmmInputEvent::Rel { axis: 0, value: -12 },
            VmmInputEvent::Abs { axis: 0, value: 32767 },
            VmmInputEvent::Abs { axis: 1, value: 0 },
            VmmInputEvent::Wheel { axis: 0, value: -2 },
            VmmInputEvent::Sync,
        ]
    );

    // Oversized events array (> 128) must be rejected cleanly.
    let too_many: Vec<Value> = (0..=MAX_INPUT_EVENTS_PER_RPC).map(|_| json!({"kind": "sync"})).collect();
    let err = rpc(&sock, json!({"op": "send_input", "events": too_many}));
    assert_eq!(err["ok"], false);
    assert!(err["error"].as_str().unwrap_or("").contains("exceeds maximum"));
    assert!(target.take_inputs().is_empty());

    server.shutdown();
}

#[test]
fn send_input_releases_only_disconnecting_clients_held_keys_and_buttons() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let sock = dir.path().join("vmm.sock");
    let target = Arc::new(FakeTarget::new());
    let mut server = ControlServer::start(sock.clone(), target.clone()).unwrap();

    // Client A presses KEY_A (30), KEY_LEFTSHIFT (42), and BTN_LEFT (272 -> 0).
    let mut client_a = UnixStream::connect(&sock).unwrap();
    client_a.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    assert_eq!(
        rpc_on(
            &mut client_a,
            json!({
                "op": "send_input",
                "events": [
                    {"kind": "key", "code": 30, "down": true},
                    {"kind": "key", "qcode": "shift", "down": true},
                    {"kind": "btn", "code": 272, "down": true},
                    {"kind": "sync"}
                ]
            })
        )["ok"],
        true
    );

    // Client B presses KEY_B (48) and BTN_RIGHT (273 -> 2).
    let mut client_b = UnixStream::connect(&sock).unwrap();
    client_b.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    assert_eq!(
        rpc_on(
            &mut client_b,
            json!({
                "op": "send_input",
                "events": [
                    {"kind": "key", "code": 48, "down": true},
                    {"kind": "btn", "code": 273, "down": true},
                    {"kind": "sync"}
                ]
            })
        )["ok"],
        true
    );
    let _ = target.take_inputs();

    // Client A disconnects unexpectedly -> ONLY Client A's held keys/buttons must be released.
    drop(client_a);
    let deadline = Instant::now() + Duration::from_secs(2);
    let released_a = loop {
        let batches = target.take_inputs();
        if !batches.is_empty() {
            break batches;
        }
        assert!(Instant::now() < deadline, "Client A disconnect did not release held keys");
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(released_a.len(), 1);
    assert_eq!(
        released_a[0],
        vec![
            VmmInputEvent::Key { code: 30, down: false },
            VmmInputEvent::Key { code: 42, down: false },
            VmmInputEvent::Button { code: input::KOSM_BTN_LEFT, down: false },
            VmmInputEvent::Sync,
        ]
    );

    // Client B's session is still alive and its keys were NOT released.
    assert_eq!(rpc(&sock, json!({"op": "status"}))["ok"], true);
    assert!(target.take_inputs().is_empty());

    // Now Client B disconnects -> Client B's held key/button are released.
    drop(client_b);
    let deadline = Instant::now() + Duration::from_secs(2);
    let released_b = loop {
        let batches = target.take_inputs();
        if !batches.is_empty() {
            break batches;
        }
        assert!(Instant::now() < deadline, "Client B disconnect did not release held keys");
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(released_b.len(), 1);
    assert_eq!(
        released_b[0],
        vec![
            VmmInputEvent::Key { code: 48, down: false },
            VmmInputEvent::Button { code: input::KOSM_BTN_RIGHT, down: false },
            VmmInputEvent::Sync,
        ]
    );

    server.shutdown();
}

#[test]
fn persistent_input_client_survives_idle_timeout_without_blocking_status_or_quit() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let sock = dir.path().join("vmm.sock");
    let target = Arc::new(FakeTarget::new());
    let mut server =
        ControlServer::start_with_idle_timeout(sock.clone(), target.clone(), Duration::from_millis(80))
            .unwrap();

    // Persistent input client (like `rmhost`) opens with empty `send_input` handshake.
    let mut rmhost = UnixStream::connect(&sock).unwrap();
    rmhost.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    assert_eq!(rpc_on(&mut rmhost, json!({"op": "send_input", "events": []}))["ok"], true);

    // Ordinary idle client that never sends `send_input` must be reaped after 80 ms.
    let mut plain_idle = UnixStream::connect(&sock).unwrap();
    plain_idle.set_read_timeout(Some(Duration::from_secs(1))).unwrap();

    thread::sleep(Duration::from_millis(180));

    // Plain idle client should see EOF (reaped by server).
    let mut probe = [0u8; 8];
    let n = plain_idle.read(&mut probe).unwrap_or(0);
    assert_eq!(n, 0, "non-persistent idle client must be reaped");

    // Persistent `rmhost` client is STILL alive and can send input well past idle timeout!
    assert_eq!(
        rpc_on(
            &mut rmhost,
            json!({"op": "send_input", "events": [{"kind": "key", "qcode": "ret", "down": true}]})
        )["ok"],
        true
    );

    // Meanwhile another client can issue `status` and `quit` with zero blocking.
    assert_eq!(rpc(&sock, json!({"op": "status"}))["ok"], true);
    assert_eq!(rpc(&sock, json!({"op": "quit"}))["ok"], true);
    let deadline = Instant::now() + Duration::from_secs(1);
    while !target.quit_called.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "quit not delivered while persistent client open");
        thread::sleep(Duration::from_millis(2));
    }

    server.shutdown();
    drop(rmhost);
}
