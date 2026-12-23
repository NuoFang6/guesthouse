// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use std::ffi::OsString;
use std::io::Write;
use std::sync::atomic::AtomicUsize;

use serde_json::{Value, json};
use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;

use super::*;
use crate::control::MAX_REQUEST_BYTES;
use crate::os::pipe_tests::{Client, new_name};
use crate::traits::{AccelStats, BlockStats, VmStatus, VmmInputEvent};

#[derive(Default)]
struct Vm {
    paused: AtomicBool,
    /// Held by a test for as long as a `stop` is to take.
    stopping: Mutex<()>,
    powerdowns: AtomicUsize,
    quits: AtomicUsize,
    input: Mutex<Vec<VmmInputEvent>>,
}

impl VmControlTarget for Vm {
    fn status(&self) -> VmStatus {
        let paused = self.paused.load(Ordering::SeqCst);
        VmStatus { running: !paused, paused, online_vcpus: 2, total_vcpus: 2, exit_reason: None }
    }

    fn refuses(&self, req: &Value) -> Option<&'static str> {
        (req["op"] == "accel_stats").then_some("not there yet")
    }

    fn stop(&self) -> Result<(), String> {
        self.paused.store(true, Ordering::SeqCst);
        drop(self.stopping.lock().unwrap());
        Ok(())
    }

    fn cont(&self) -> Result<(), String> {
        self.paused.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn powerdown(&self) -> Result<(), String> {
        self.powerdowns.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn reset(&self) -> Result<(), String> {
        Err("no reset today".to_string())
    }

    fn quit(&self) {
        self.quits.fetch_add(1, Ordering::SeqCst);
    }

    fn send_key(&self, _qcode: &str) -> Result<(), String> {
        Ok(())
    }

    fn send_input(&self, events: &[VmmInputEvent]) -> Result<(), String> {
        self.input.lock().unwrap().extend_from_slice(events);
        Ok(())
    }

    fn block_stats(&self) -> BlockStats {
        BlockStats { hd_wr_bytes: 1, hd_rd_bytes: 2, cd_rd_bytes: 3 }
    }

    fn audio_mixer(&self, _desired: Option<(u8, bool)>) -> Result<(u8, bool), String> {
        Err("no sound".to_string())
    }

    fn accel_stats(&self) -> AccelStats {
        AccelStats::default()
    }
}

fn serve(idle_timeout: Duration) -> (Arc<Vm>, OsString, ControlServer) {
    let (vm, name) = (Arc::new(Vm::default()), new_name());
    let target = Arc::clone(&vm) as Arc<dyn VmControlTarget>;
    let server = ControlServer::bind(&name).unwrap().start_with_idle_timeout(target, idle_timeout).unwrap();
    (vm, name, server)
}

fn answer(client: &mut Client) -> Value {
    serde_json::from_str(&client.line().expect("an answer")).unwrap()
}

fn ask(client: &mut Client, req: &Value) -> Value {
    client.say(&format!("{req}\n"));
    answer(client)
}

fn wait_for(mut ready: impl FnMut() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(started.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn requests_are_answered_as_on_a_socket() {
    let (vm, name, _server) = serve(CLIENT_IDLE_TIMEOUT);
    let mut client = Client::connect(&name);
    let status = ask(&mut client, &json!({"op": "status"}));
    assert_eq!((&status["ok"], &status["running"], &status["cpus"]), (&json!(true), &json!(true), &json!(2)));
    assert_eq!(ask(&mut client, &json!({"op": "stop"})), json!({"ok": true}));
    assert_eq!(ask(&mut client, &json!({"op": "status"}))["paused"], true);
    assert_eq!(ask(&mut client, &json!({"op": "cont"})), json!({"ok": true}));
    assert_eq!(ask(&mut client, &json!({"op": "reset"})), json!({"ok": false, "error": "no reset today"}));
    assert_eq!(ask(&mut client, &json!({"op": "blockstats"}))["hd_rd_bytes"], 2);
    assert_eq!(
        ask(&mut client, &json!({"op": "accel_stats"})),
        json!({"ok": false, "error": "not there yet"})
    );
    assert_eq!(ask(&mut client, &json!({"op": "fly"})), json!({"ok": false, "error": "unknown op: fly"}));
    client.say("not json\n");
    assert!(answer(&mut client)["error"].as_str().unwrap().starts_with("invalid json"));

    // Several at once, in pieces, are answered in their order.
    client.say("{\"op\":\"stop\"}\n{\"op\":\"status\"}\n\n{\"op\":\"co");
    assert_eq!(answer(&mut client), json!({"ok": true}));
    assert_eq!(answer(&mut client)["paused"], true);
    client.say("nt\"}\n{\"op\":\"powerdown\"}\n");
    assert_eq!(answer(&mut client), json!({"ok": true}));
    assert_eq!(answer(&mut client), json!({"ok": true}));
    assert_eq!(vm.powerdowns.load(Ordering::SeqCst), 1);

    // What isn't text ends the connection, once that is said.
    client.pipe.write_all(b"\xff\xff\n{\"op\":\"powerdown\"}\n").unwrap();
    assert!(answer(&mut client)["error"].as_str().unwrap().starts_with("invalid utf-8"));
    assert_eq!(vm.powerdowns.load(Ordering::SeqCst), 1);
}

#[test]
fn a_request_without_a_line_end_counts_once_the_client_hangs_up() {
    let (vm, name, _server) = serve(CLIENT_IDLE_TIMEOUT);
    for count in 1..=2 * MAX_CLIENTS {
        Client::connect(&name).say(r#"{"op":"powerdown"}"#);
        wait_for(|| vm.powerdowns.load(Ordering::SeqCst) == count);
    }
}

#[test]
fn quit_is_answered_before_the_end() {
    let (vm, name, mut server) = serve(CLIENT_IDLE_TIMEOUT);
    let mut client = Client::connect(&name);
    client.say("{\"op\":\"quit\"}\n");
    wait_for(|| vm.quits.load(Ordering::SeqCst) == 1);
    // As the machine does at its end.
    server.shutdown();
    assert_eq!(answer(&mut client), json!({"ok": true}));
    assert_eq!(client.line(), None);
    assert!(Client::try_connect(&name).is_err());
    ControlServer::bind(&name).unwrap();
}

#[test]
fn a_slow_operation_leaves_the_others_served() {
    let (vm, name, _server) = serve(CLIENT_IDLE_TIMEOUT);
    let (mut slow, mut quick) = (Client::connect(&name), Client::connect(&name));
    let held = vm.stopping.lock().unwrap();
    slow.say("{\"op\":\"stop\"}\n");
    wait_for(|| vm.paused.load(Ordering::SeqCst));
    // The disks aren't there yet, so nobody is told that the guest is paused.
    let status = ask(&mut quick, &json!({"op": "status"}));
    assert_eq!((&status["running"], &status["paused"]), (&Value::Null, &Value::Null));
    drop(held);
    assert_eq!(answer(&mut slow), json!({"ok": true}));
    assert_eq!(ask(&mut quick, &json!({"op": "status"}))["paused"], true);
}

#[test]
fn silent_clients_and_ones_that_never_read_hold_nobody_up() {
    const IDLE: Duration = Duration::from_millis(1500);
    let (_vm, name, _server) = serve(IDLE);
    let _silent: Vec<Client> = (0..MAX_CLIENTS / 2).map(|_| Client::connect(&name)).collect();
    let mut half = Client::connect(&name);
    half.say("{\"op\":\"sta");
    // Its answers fill all there is for them. It writes from a thread, as nobody may read that either.
    let mut deaf = Client::connect(&name);
    let flood = thread::spawn(move || {
        let lines = "{\"op\":\"status\"}\n".repeat(1000);
        while deaf.pipe.write_all(lines.as_bytes()).is_ok() {}
    });
    let mut client = Client::connect(&name);
    let started = Instant::now();
    while started.elapsed() < IDLE / 2 {
        let asked = Instant::now();
        assert_eq!(ask(&mut client, &json!({"op": "status"}))["ok"], true);
        assert!(asked.elapsed() < IDLE / 4, "{:?}", asked.elapsed());
    }
    // They are sent away in the end, both of them.
    wait_for(|| flood.is_finished());
    assert_eq!(half.line(), None);
}

#[test]
fn a_client_that_finds_all_places_taken_gets_one_later() {
    const IDLE: Duration = Duration::from_millis(500);
    let (_vm, name, _server) = serve(IDLE);
    let started = Instant::now();
    let _all: Vec<Client> = (0..MAX_CLIENTS).map(|_| Client::connect(&name)).collect();
    if let Err(busy) = Client::try_connect(&name) {
        assert_eq!(busy.raw_os_error(), Some(ERROR_PIPE_BUSY as i32));
    } else {
        assert!(started.elapsed() >= IDLE, "one more than there are places for");
    }
    assert_eq!(ask(&mut Client::connect(&name), &json!({"op": "status"}))["ok"], true);
    assert!(started.elapsed() >= IDLE);
}

#[test]
fn a_request_that_is_too_long_ends_its_connection() {
    let (_vm, name, _server) = serve(CLIENT_IDLE_TIMEOUT);
    let mut client = Client::connect(&name);
    // One that just fits.
    let mut line = "{\"op\":\"status\"}".to_string();
    line += &" ".repeat(MAX_REQUEST_BYTES - line.len() - 1);
    client.say(&(line.clone() + "\n"));
    assert_eq!(answer(&mut client)["ok"], true);
    // Whether the rest of it is still read isn't promised.
    let _ = client.pipe.write_all((line + "xx{\"op\":\"status\"}\n").as_bytes());
    assert_eq!(answer(&mut client)["error"], "request exceeds maximum line length");
    let asked = Instant::now();
    assert_eq!(client.line(), None);
    assert!(asked.elapsed() < 2 * CLIENT_IDLE_TIMEOUT);
}

#[test]
fn keys_of_a_client_that_left_are_let_go() {
    let (vm, name, _server) = serve(Duration::from_millis(200));
    let mut client = Client::connect(&name);
    let press = json!({"op": "send_input", "events": [{"kind": "key", "code": 30, "down": true}]});
    assert_eq!(ask(&mut client, &press), json!({"ok": true}));
    // One that sends input may be quiet for as long as it likes.
    thread::sleep(Duration::from_millis(600));
    assert_eq!(ask(&mut client, &json!({"op": "status"}))["ok"], true);
    let pressed = vm.input.lock().unwrap().len();
    drop(client);
    wait_for(|| vm.input.lock().unwrap().len() > pressed);
    let input = vm.input.lock().unwrap();
    assert!(matches!(input[pressed], VmmInputEvent::Key { code: 30, down: false }), "{input:?}");
}

#[test]
fn a_client_that_stays_after_its_last_answer_is_sent_away() {
    let (_vm, name, _server) = serve(Duration::from_millis(200));
    let mut client = Client::connect(&name);
    // As one that sends input it could stay for good.
    let nothing = json!({"op": "send_input", "events": []});
    assert_eq!(ask(&mut client, &nothing), json!({"ok": true}));
    client.pipe.write_all(b"\xff\n").unwrap();
    assert!(answer(&mut client)["error"].as_str().unwrap().starts_with("invalid utf-8"));
    assert_eq!(client.line(), None);
}
