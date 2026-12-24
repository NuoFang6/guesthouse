// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use std::ffi::OsString;
use std::io::Write;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc;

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
    /// The same for a disc, and how many are being opened.
    opening: Mutex<()>,
    discs: AtomicUsize,
    powerdowns: AtomicUsize,
    by_force: AtomicUsize,
    quits: AtomicUsize,
    input: Mutex<Vec<VmmInputEvent>>,
    typed: Mutex<Option<Duration>>,
    said: Mutex<Option<bool>>,
    /// Refuses input, as with a full queue in the guest.
    full: AtomicBool,
}

impl VmControlTarget for Vm {
    fn status(&self) -> VmStatus {
        let paused = self.paused.load(Ordering::SeqCst);
        VmStatus { running: !paused, paused, online_vcpus: 2, total_vcpus: 2, exit_reason: None }
    }

    fn last_key(&self) -> Option<Duration> {
        *self.typed.lock().unwrap()
    }

    fn system_said(&self) -> Option<bool> {
        *self.said.lock().unwrap()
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

    fn powerdown_by_force(&self) -> Result<(), String> {
        self.by_force.fetch_add(1, Ordering::SeqCst);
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
        if self.full.load(Ordering::SeqCst) {
            return Err("full".to_string());
        }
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

    fn change_disc(&self, _path: Option<&str>, _force: bool) -> Result<(), String> {
        self.discs.fetch_add(1, Ordering::SeqCst);
        drop(self.opening.lock().unwrap());
        Ok(())
    }
}

/// Longer than any test takes, so that no client is idle for too long just because the PC is busy.
const NEVER: Duration = Duration::from_secs(3600);
/// Far more than anything here takes, also on a busy PC.
const LIMIT: Duration = Duration::from_secs(30);

/// A test that fails leaves its server behind. That one's thread may hang, and to end it would then hang the
/// test too.
struct Served(Option<ControlServer>);

impl Drop for Served {
    fn drop(&mut self) {
        if thread::panicking() {
            std::mem::forget(self.0.take());
        }
    }
}

fn serve(idle_timeout: Duration) -> (Arc<Vm>, OsString, Served) {
    let (vm, name) = (Arc::new(Vm::default()), new_name());
    let target = Arc::clone(&vm) as Arc<dyn VmControlTarget>;
    let server = ControlServer::bind(&name).unwrap().start_with_idle_timeout(target, idle_timeout).unwrap();
    (vm, name, Served(Some(server)))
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
        assert!(started.elapsed() < LIMIT);
        thread::sleep(Duration::from_millis(1));
    }
}

/// Connect and ask where idle clients are sent away soon. On a busy PC that may happen before this one has said
/// anything or has read its answer, and then it tries again.
fn ask_in_time(name: &OsString, line: &str) -> (Client, Value) {
    let started = Instant::now();
    loop {
        let mut client = Client::connect(name);
        let _ = client.pipe.write_all(line.as_bytes());
        if let Some(answer) = client.line() {
            return (client, serde_json::from_str(&answer).unwrap());
        }
        assert!(started.elapsed() < LIMIT, "it is always sent away before it gets an answer");
    }
}

#[test]
fn requests_are_answered_as_on_a_socket() {
    let (vm, name, _server) = serve(NEVER);
    let mut client = Client::connect(&name);
    let status = ask(&mut client, &json!({"op": "status"}));
    assert_eq!((&status["ok"], &status["running"], &status["cpus"]), (&json!(true), &json!(true), &json!(2)));
    assert_eq!(status["last_key_ms"], Value::Null, "nobody has typed");
    *vm.typed.lock().unwrap() = Some(Duration::from_millis(1500));
    assert_eq!(ask(&mut client, &json!({"op": "status"}))["last_key_ms"], 1500);
    assert_eq!(status["system_said"], Value::Null, "nobody can tell");
    *vm.said.lock().unwrap() = Some(false);
    assert_eq!(ask(&mut client, &json!({"op": "status"}))["system_said"], false);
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
    assert_eq!(ask(&mut client, &json!({"op": "powerdown", "force": true})), json!({"ok": true}));
    assert_eq!((vm.powerdowns.load(Ordering::SeqCst), vm.by_force.load(Ordering::SeqCst)), (1, 1));

    // What isn't text ends the connection, once that is said.
    client.pipe.write_all(b"\xff\xff\n{\"op\":\"powerdown\"}\n").unwrap();
    assert!(answer(&mut client)["error"].as_str().unwrap().starts_with("invalid utf-8"));
    assert_eq!(vm.powerdowns.load(Ordering::SeqCst), 1);
}

#[test]
fn a_request_without_a_line_end_counts_once_the_client_hangs_up() {
    let (vm, name, _server) = serve(NEVER);
    for count in 1..=2 * MAX_CLIENTS {
        Client::connect(&name).say(r#"{"op":"powerdown"}"#);
        wait_for(|| vm.powerdowns.load(Ordering::SeqCst) == count);
    }
}

#[test]
fn quit_is_answered_before_the_end() {
    let (vm, name, mut server) = serve(NEVER);
    let mut client = Client::connect(&name);
    client.say("{\"op\":\"quit\"}\n");
    wait_for(|| vm.quits.load(Ordering::SeqCst) == 1);
    // As the machine does at its end.
    server.0.as_mut().unwrap().shutdown();
    assert_eq!(answer(&mut client), json!({"ok": true}));
    assert_eq!(client.line(), None);
    assert!(Client::try_connect(&name).is_err());
    ControlServer::bind(&name).unwrap();
}

#[test]
fn a_slow_operation_leaves_the_others_served() {
    let (vm, name, _server) = serve(NEVER);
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
fn a_disc_that_never_opens_does_not_hold_up_the_end() {
    let (vm, name, mut server) = serve(NEVER);
    let mut client = Client::connect(&name);
    let held = vm.opening.lock().unwrap();
    client.say("{\"op\":\"disc_change\",\"path\":\"gone.iso\"}\n");
    wait_for(|| vm.discs.load(Ordering::SeqCst) == 1);
    // On a thread of its own, as one that waits for good can't be ended.
    let (tell, told) = mpsc::channel();
    let end = thread::spawn(move || {
        server.0.as_mut().unwrap().shutdown();
        tell.send(()).unwrap();
    });
    told.recv_timeout(LIMIT).expect("the end waits for the disc");
    end.join().unwrap();
    assert_eq!(client.line(), None);
    ControlServer::bind(&name).unwrap();
    // It does open after all, and then nothing is left of the server.
    drop(held);
    wait_for(|| Arc::strong_count(&vm) == 1);
}

#[test]
fn silent_clients_and_ones_that_never_read_hold_nobody_up() {
    let (_vm, name, server) = serve(NEVER);
    let _silent: Vec<Client> = (0..MAX_CLIENTS / 2).map(|_| Client::connect(&name)).collect();
    let mut half = Client::connect(&name);
    half.say("{\"op\":\"sta");
    // It writes from a thread, as nobody may read that either.
    let mut deaf = Client::connect(&name);
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&asked);
    let flood = thread::spawn(move || {
        let lines = "{\"op\":\"status\"}\n".repeat(1000);
        while deaf.pipe.write_all(lines.as_bytes()).is_ok() {
            counted.fetch_add(1000, Ordering::SeqCst);
        }
    });
    // Whoever waits for one of them waits for good, as none is ever sent away for being idle. So the others are
    // answered on the way to where the deaf one's answers fill all there is for them, and from there on.
    let mut client = Client::connect(&name);
    wait_for(|| {
        assert_eq!(ask(&mut client, &json!({"op": "status"}))["ok"], true);
        asked.load(Ordering::SeqCst) >= 20_000
    });
    for _ in 0..100 {
        assert_eq!(ask(&mut client, &json!({"op": "status"}))["ok"], true);
    }
    // The one that has only said half of it is still heard.
    half.say("tus\"}\n");
    assert_eq!(answer(&mut half)["ok"], true);
    assert!(!flood.is_finished());
    drop(server);
    wait_for(|| flood.is_finished());
}

#[test]
fn idle_clients_are_sent_away() {
    let (_vm, name, _server) = serve(Duration::from_millis(300));
    let (mut silent, mut half) = (Client::connect(&name), Client::connect(&name));
    // On a busy PC it may be gone by now.
    let _ = half.pipe.write_all(b"{\"op\":\"sta");
    assert_eq!((silent.line(), half.line()), (None, None));
}

#[test]
fn a_client_that_never_reads_is_sent_away() {
    let (_vm, name, _server) = serve(Duration::from_millis(300));
    let mut deaf = Client::connect(&name);
    let flood = thread::spawn(move || while deaf.pipe.write_all(b"{\"op\":\"status\"}\n").is_ok() {});
    wait_for(|| flood.is_finished());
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
    assert_eq!(ask_in_time(&name, "{\"op\":\"status\"}\n").1["ok"], true);
    assert!(started.elapsed() >= IDLE);
}

#[test]
fn a_request_that_is_too_long_ends_its_connection() {
    let (_vm, name, _server) = serve(Duration::from_secs(1));
    // One that just fits.
    let mut line = "{\"op\":\"status\"}".to_string();
    line += &" ".repeat(MAX_REQUEST_BYTES - line.len() - 1);
    assert_eq!(ask_in_time(&name, &(line.clone() + "\n")).1["ok"], true);
    // Whether the rest of it is still read isn't promised.
    let (mut client, answer) = ask_in_time(&name, &(line + "xx{\"op\":\"status\"}\n"));
    assert_eq!(answer["error"], "request exceeds maximum line length");
    assert_eq!(client.line(), None);
}

#[test]
fn keys_of_a_client_that_left_are_let_go() {
    let (vm, name, _server) = serve(Duration::from_millis(200));
    let press = json!({"op": "send_input", "events": [{"kind": "key", "code": 30, "down": true}]});
    let (mut client, answer) = ask_in_time(&name, &format!("{press}\n"));
    assert_eq!(answer, json!({"ok": true}));
    // One that sends input may be quiet for as long as it likes, also when others that came later are sent away.
    assert_eq!(Client::connect(&name).line(), None);
    assert_eq!(Client::connect(&name).line(), None);
    assert_eq!(ask(&mut client, &json!({"op": "status"}))["ok"], true);
    let pressed = vm.input.lock().unwrap().len();
    drop(client);
    wait_for(|| vm.input.lock().unwrap().len() > pressed);
    let input = vm.input.lock().unwrap();
    assert!(matches!(input[pressed], VmmInputEvent::Key { code: 30, down: false }), "{input:?}");
}

#[test]
fn a_key_let_go_in_a_batch_that_is_refused_does_not_stay_down() {
    let (vm, name, _server) = serve(NEVER);
    let key = |code, down| json!({"kind": "key", "code": code, "down": down});
    let press = json!({"op": "send_input", "events": [key(30, true)]});
    let (mut client, answer) = ask_in_time(&name, &format!("{press}\n"));
    assert_eq!(answer, json!({"ok": true}));
    vm.input.lock().unwrap().clear();
    vm.full.store(true, Ordering::SeqCst);
    let next = json!({"op": "send_input", "events": [key(30, false), key(31, true)]});
    assert_eq!(ask(&mut client, &next)["ok"], false);
    vm.full.store(false, Ordering::SeqCst);
    wait_for(|| !vm.input.lock().unwrap().is_empty());
    let up = |code| VmmInputEvent::Key { code, down: false };
    assert_eq!(*vm.input.lock().unwrap(), [up(30), VmmInputEvent::Sync]);
}

#[test]
fn a_client_that_stays_after_its_last_answer_is_sent_away() {
    let (_vm, name, _server) = serve(Duration::from_millis(200));
    // As one that sends input it could stay for good.
    let (mut client, answer) = ask_in_time(&name, "{\"op\":\"send_input\",\"events\":[]}\n");
    assert_eq!(answer, json!({"ok": true}));
    client.pipe.write_all(b"\xff\n").unwrap();
    // On a busy PC it may be gone before it has read this.
    if let Some(last) = client.line() {
        assert!(last.contains("invalid utf-8"), "{last}");
        assert_eq!(client.line(), None);
    }
}
