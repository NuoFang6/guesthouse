// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Agent communication over NSXPCConnection (signed/launchd) or Unix socket, plus machine lookup.

use crate::ffi::{
    cstr, gh_screen_activate_pid, gh_screen_is_signed_build, gh_screen_open_main_app, gh_screen_xpc_close,
    gh_screen_xpc_fetch_sync_event, gh_screen_xpc_open, gh_screen_xpc_send, guesthouse_agent_socket_path,
    guesthouse_connection_close, guesthouse_connection_open, guesthouse_connection_receive,
    guesthouse_connection_send, take_core_string,
};
use crate::sizing::{ScreenPrefs, WantedScreen};
use crate::status::{MachineStatus, ShareStatus};
use libc::c_void;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::ffi::CStr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

pub enum Transport {
    Xpc(usize),
    Socket(usize),
}

pub trait AgentEvents: Send + Sync + 'static {
    fn on_list_applied(&self, statuses: HashMap<String, MachineStatus>, shares: HashMap<String, ShareStatus>);
    fn on_state_changed(&self, machine: String, status: MachineStatus);
    fn on_share_changed(&self, machine: String, share: ShareStatus);
    fn on_disconnected(&self);
}

pub struct AgentClient {
    transport: Mutex<Option<Transport>>,
    pending: Mutex<HashMap<u64, mpsc::Sender<Value>>>,
    next_id: AtomicU64,
    events: Arc<dyn AgentEvents>,
    socket_closing: Arc<AtomicBool>,
}

impl AgentClient {
    pub fn new(events: Arc<dyn AgentEvents>) -> Arc<Self> {
        Arc::new(Self {
            transport: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            events,
            socket_closing: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn is_connected(&self) -> bool {
        self.transport.lock().unwrap().is_some()
    }

    pub fn connect_once(self: &Arc<Self>) -> bool {
        if self.is_connected() {
            return true;
        }
        let signed = unsafe { gh_screen_is_signed_build() };
        let use_launchd =
            signed || guesthouse_core::environment::text("GUESTHOUSE_AGENT").as_deref() != Some("socket");
        if use_launchd && guesthouse_core::environment::isolated() {
            return false;
        }
        if use_launchd {
            self.open_xpc();
            let reply = self.ask(json!({ "op": "list" }), Duration::from_secs(2));
            if reply.get("ok").and_then(Value::as_bool) == Some(true) {
                self.apply_list(&reply);
                return true;
            }
            self.close();
        }
        if signed {
            return false;
        }
        if self.open_socket() {
            let reply = self.ask(json!({ "op": "list" }), Duration::from_secs(2));
            if reply.get("ok").and_then(Value::as_bool) == Some(true) {
                self.apply_list(&reply);
                return true;
            }
            self.close();
        }
        false
    }

    fn open_xpc(self: &Arc<Self>) {
        let ctx = Arc::into_raw(Arc::clone(self)) as *mut c_void;
        let ptr = unsafe { gh_screen_xpc_open(Some(on_xpc_line), Some(on_xpc_close), ctx) };
        *self.transport.lock().unwrap() = Some(Transport::Xpc(ptr as usize));
    }

    fn open_socket(self: &Arc<Self>) -> bool {
        let Some(sock_path) = (unsafe { take_core_string(guesthouse_agent_socket_path()) }) else {
            return false;
        };
        let cpath = cstr(&sock_path);
        let conn = unsafe { guesthouse_connection_open(cpath.as_ptr()) };
        if conn.is_null() {
            return false;
        }
        self.socket_closing.store(false, Ordering::Release);
        *self.transport.lock().unwrap() = Some(Transport::Socket(conn as usize));

        let me = Arc::clone(self);
        let closing = Arc::clone(&self.socket_closing);
        let conn_addr = conn as usize;
        thread::Builder::new()
            .name("guesthouse-screen-agent-sock".into())
            .spawn(move || {
                let ptr = conn_addr as *mut c_void;
                let mut hung_up = false;
                while !closing.load(Ordering::Acquire) {
                    if let Some(line) =
                        unsafe { take_core_string(guesthouse_connection_receive(ptr, 500, &mut hung_up)) }
                    {
                        me.receive_line(&line);
                    } else if hung_up {
                        break;
                    }
                }
                let mut guard = me.transport.lock().unwrap();
                if matches!(*guard, Some(Transport::Socket(addr)) if addr == conn_addr) {
                    *guard = None;
                }
                drop(guard);
                unsafe { guesthouse_connection_close(ptr) };
                if hung_up {
                    me.fail_pending();
                    me.events.on_disconnected();
                }
            })
            .ok();
        true
    }

    pub fn close(&self) {
        self.socket_closing.store(true, Ordering::Release);
        let taken = self.transport.lock().unwrap().take();
        if let Some(Transport::Xpc(addr)) = taken {
            unsafe { gh_screen_xpc_close(addr as *mut c_void) };
        }
        self.fail_pending();
    }

    fn fail_pending(&self) {
        let mut map = self.pending.lock().unwrap();
        for (_, tx) in map.drain() {
            let _ = tx.send(json!({ "ok": false, "error": "The agent closed." }));
        }
    }

    pub fn ask(&self, mut fields: Value, timeout: Duration) -> Value {
        let Some(id) = self.send_request(&mut fields) else {
            return json!({ "ok": false, "error": "The agent is not running." });
        };
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap().insert(id, tx);
        if let Ok(line) = serde_json::to_string(&fields) {
            self.send_raw(&line);
        }
        match rx.recv_timeout(timeout) {
            Ok(val) => val,
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                json!({ "ok": false, "error": "The agent did not answer." })
            }
        }
    }

    fn send_request(&self, fields: &mut Value) -> Option<u64> {
        if self.transport.lock().unwrap().is_none() {
            return None;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if let Some(obj) = fields.as_object_mut() {
            obj.insert("v".into(), json!(1));
            obj.insert("id".into(), json!(id));
        }
        Some(id)
    }

    fn send_raw(&self, line: &str) {
        let guard = self.transport.lock().unwrap();
        let cline = cstr(line);
        match *guard {
            Some(Transport::Xpc(addr)) => unsafe { gh_screen_xpc_send(addr as *mut c_void, cline.as_ptr()) },
            Some(Transport::Socket(addr)) => unsafe {
                let _ = guesthouse_connection_send(addr as *mut c_void, cline.as_ptr());
            },
            None => {}
        }
    }

    pub fn fetch_frame_sync_event(
        &self,
        service: &str,
        cb: unsafe extern "C" fn(*mut c_void, *mut c_void),
        ctx: *mut c_void,
    ) {
        let guard = self.transport.lock().unwrap();
        if let Some(Transport::Xpc(addr)) = *guard {
            let csvc = cstr(service);
            unsafe { gh_screen_xpc_fetch_sync_event(addr as *mut c_void, csvc.as_ptr(), Some(cb), ctx) };
        } else {
            unsafe { cb(ctx, std::ptr::null_mut()) };
        }
    }

    fn receive_line(&self, line: &str) {
        let Ok(obj) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if let Some(ev) = obj.get("event").and_then(Value::as_str) {
            let Some(machine) = obj.get("machine").and_then(Value::as_str).map(str::to_string) else {
                return;
            };
            if ev == "state"
                && let Some(status) = MachineStatus::from_line(&obj)
            {
                self.events.on_state_changed(machine, status);
                return;
            }
            if ev == "share"
                && let Some(state) = obj.get("state").and_then(Value::as_str)
            {
                let viewer = obj.get("viewer").and_then(Value::as_str).map(str::to_string);
                self.events.on_share_changed(machine, ShareStatus { state: state.into(), viewer });
                return;
            }
        }
        if let Some(id) = obj.get("id").and_then(Value::as_u64)
            && let Some(tx) = self.pending.lock().unwrap().remove(&id)
        {
            let _ = tx.send(obj);
        }
    }

    fn apply_list(&self, obj: &Value) {
        let mut statuses = HashMap::new();
        if let Some(arr) = obj.get("machines").and_then(Value::as_array) {
            for e in arr {
                if let (Some(id), Some(status)) =
                    (e.get("machine").and_then(Value::as_str), MachineStatus::from_line(e))
                {
                    statuses.insert(id.to_string(), status);
                }
            }
        }
        let mut shares = HashMap::new();
        if let Some(arr) = obj.get("shares").and_then(Value::as_array) {
            for e in arr {
                if let (Some(id), Some(state)) =
                    (e.get("machine").and_then(Value::as_str), e.get("state").and_then(Value::as_str))
                {
                    let viewer = e.get("viewer").and_then(Value::as_str).map(str::to_string);
                    shares.insert(id.to_string(), ShareStatus { state: state.into(), viewer });
                }
            }
        }
        self.events.on_list_applied(statuses, shares);
    }
}

unsafe extern "C" fn on_xpc_line(ctx: *mut c_void, line: *const libc::c_char) {
    if ctx.is_null() || line.is_null() {
        return;
    }
    let client = unsafe { &*(ctx as *const AgentClient) };
    let text = unsafe { CStr::from_ptr(line) }.to_string_lossy();
    client.receive_line(&text);
}

unsafe extern "C" fn on_xpc_close(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    let client = unsafe { &*(ctx as *const AgentClient) };
    *client.transport.lock().unwrap() = None;
    client.fail_pending();
    client.events.on_disconnected();
}

pub fn open_main_app_or_start(client: &AgentClient, machine_id: &str) -> Option<String> {
    let exe = std::env::current_exe().ok();
    let app_bundle =
        exe.as_deref().and_then(|p| p.parent()).and_then(|p| p.parent()).and_then(|p| p.parent());
    if let Some(bundle) = app_bundle
        && bundle.extension().is_some_and(|e| e == "app")
    {
        let cbundle = cstr(&bundle.to_string_lossy());
        if unsafe { gh_screen_open_main_app(cbundle.as_ptr()) } {
            return None;
        }
    }
    let suite = ScreenPrefs::shared_suite().map(cstr);
    let sp = suite.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
    let sharp = unsafe {
        crate::ffi::gh_screen_prefs_bool(sp, cstr(&ScreenPrefs::sharp_key(machine_id)).as_ptr(), true)
    };
    let follows = unsafe {
        crate::ffi::gh_screen_prefs_bool(sp, cstr(&ScreenPrefs::follows_key(machine_id)).as_ptr(), true)
    };
    let hz = if follows {
        WantedScreen::DEFAULT_REFRESH_HZ
    } else {
        let fixed_hz = unsafe {
            crate::ffi::gh_screen_prefs_int(
                sp,
                cstr(&ScreenPrefs::fixed_refresh_hz_key(machine_id)).as_ptr(),
                WantedScreen::DEFAULT_REFRESH_HZ,
            )
        };
        WantedScreen::clamped_fixed_refresh_hz(fixed_hz)
    };
    let mut req = json!({
        "op": "start",
        "machine": machine_id,
        "scale": if sharp { 2 } else { 1 },
        "refresh_hz": hz,
    });
    if let Some(helpers) = exe.as_deref().and_then(|p| p.parent()) {
        for (key, name) in [
            ("qemu", "qemu-system-aarch64"),
            ("pvg_host", "guesthouse-pvg-host"),
            ("rmhost", "rmhost"),
            ("share_program", "guesthouse-share"),
        ] {
            let cand: PathBuf = helpers.join(name);
            if cand.is_file() {
                req[key] = json!(cand.to_string_lossy());
            }
        }
    }
    let reply = client.ask(req, Duration::from_secs(5));
    reply.get("error").and_then(Value::as_str).map(str::to_string)
}

pub fn claim_single_instance(agent_id: &str) -> Option<PathBuf> {
    let support = guesthouse_core::store::support_folder()?;
    let run_dir = support.join("Run").join(agent_id);
    let _ = std::fs::create_dir_all(&run_dir);
    let pid_path = run_dir.join("screen.pid");
    if let Ok(existing) = std::fs::read_to_string(&pid_path)
        && let Ok(pid) = existing.trim().parse::<i32>()
        && pid > 1
        && pid != unsafe { libc::getpid() }
        && unsafe { libc::kill(pid, 0) } == 0
    {
        let bid = cstr("com.ruxn.guesthouse.screen");
        if unsafe { gh_screen_activate_pid(pid, bid.as_ptr()) } {
            std::process::exit(0);
        }
    }
    let _ = std::fs::write(&pid_path, format!("{}\n", unsafe { libc::getpid() }));
    Some(pid_path)
}
