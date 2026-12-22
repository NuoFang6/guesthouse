// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Concrete `Shell` backed by `bridge/mac_bridge.m` + `xpc_bridge.m` and a `MockShell` for tests.

use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::sync::Mutex;

use super::{AgentRegistration, BundleInfo, MenuBarCallback, MenuBarItem, MetalGpuInfo, QuitChoice, Shell};

unsafe extern "C" {
    fn gh_mac_is_signed_build() -> bool;
    fn gh_mac_bundle_info(
        version_buf: *mut c_char,
        version_cap: c_int,
        build_buf: *mut c_char,
        build_cap: c_int,
        bundle_buf: *mut c_char,
        bundle_cap: c_int,
        exe_buf: *mut c_char,
        exe_cap: c_int,
    );
    fn gh_mac_launched_as_login_item() -> bool;

    fn gh_mac_keychain_save(
        service: *const c_char,
        account: *const c_char,
        label: *const c_char,
        password: *const c_char,
    ) -> bool;
    fn gh_mac_keychain_read(service: *const c_char, account: *const c_char) -> *mut c_char;
    fn gh_mac_keychain_delete(service: *const c_char, account: *const c_char);

    fn gh_mac_defaults_get_bool(suite: *const c_char, key: *const c_char, fallback: bool) -> bool;
    fn gh_mac_defaults_set_bool(suite: *const c_char, key: *const c_char, value: bool);
    fn gh_mac_defaults_get_string(suite: *const c_char, key: *const c_char) -> *mut c_char;
    fn gh_mac_defaults_set_string(suite: *const c_char, key: *const c_char, value: *const c_char);
    fn gh_mac_defaults_get_int(suite: *const c_char, key: *const c_char, fallback: i64) -> i64;
    fn gh_mac_defaults_set_int(suite: *const c_char, key: *const c_char, value: i64);
    fn gh_mac_defaults_get_string_array(suite: *const c_char, key: *const c_char) -> *mut c_char;
    fn gh_mac_defaults_set_string_array(suite: *const c_char, key: *const c_char, json_array: *const c_char);

    fn gh_mac_metal_gpu_info(
        name_buf: *mut c_char,
        name_cap: c_int,
        budget_out: *mut u64,
        alloc_out: *mut u64,
    ) -> bool;
    fn gh_mac_screen_names() -> *mut c_char;

    fn gh_mac_show_in_finder(path: *const c_char);
    fn gh_mac_move_to_trash(path: *const c_char) -> bool;
    fn gh_mac_open_url(url: *const c_char);
    fn gh_mac_activate_app();
    fn gh_mac_activate_pid(pid: c_int) -> bool;
    fn gh_mac_request_redraw();
    fn gh_mac_set_window_blur(blur_radius: c_int);
    fn gh_mac_notify(identifier: *const c_char, title: *const c_char, body: *const c_char);
    fn gh_mac_set_menu_bar_items(
        show: bool,
        json_items: *const c_char,
        on_action: Option<extern "C" fn(*mut c_void, *const c_char, *const c_char)>,
        ctx: *mut c_void,
    );
    fn gh_mac_quit_confirm(running_count: c_int) -> c_int;

    pub(crate) fn gh_mac_xpc_connect(
        on_line: Option<extern "C" fn(*mut c_void, *const c_char)>,
        on_close: Option<extern "C" fn(*mut c_void)>,
        ctx: *mut c_void,
    ) -> *mut c_void;
    pub(crate) fn gh_mac_xpc_send(conn: *mut c_void, line: *const c_char);
    pub(crate) fn gh_mac_xpc_peer_pid(conn: *mut c_void) -> i32;
    pub(crate) fn gh_mac_xpc_close(conn: *mut c_void);
    fn gh_mac_agent_checks_out(pid: i32) -> c_int;

    fn gh_mac_sm_register_agent(err_buf: *mut c_char, err_cap: c_int) -> c_int;
    fn gh_mac_sm_unregister_agent(err_buf: *mut c_char, err_cap: c_int) -> bool;
    fn gh_mac_free(ptr: *mut c_char);
}

static MENU_CB: Mutex<Option<MenuBarCallback>> = Mutex::new(None);

extern "C" fn menu_trampoline(_ctx: *mut c_void, kind: *const c_char, id: *const c_char) {
    let cb = MENU_CB.lock().ok().and_then(|g| g.clone());
    let Some(cb) = cb else { return };
    let kind_s = unsafe { c_to_str(kind) };
    let id_s = unsafe { c_to_str(id) };
    cb(&kind_s, &id_s);
}

unsafe fn c_to_str(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
}

unsafe fn take_c_string(ptr: *mut c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let out = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
    unsafe { gh_mac_free(ptr) };
    Some(out)
}

fn cstr(s: &str) -> Option<CString> {
    CString::new(s).ok()
}

fn cstr_opt(s: Option<&str>) -> Option<CString> {
    s.and_then(cstr)
}

/// macOS `Shell` calling Objective-C helpers in `mac/app/bridge/`.
#[derive(Default)]
pub struct NativeShell;

impl Shell for NativeShell {
    fn is_signed_build(&self) -> bool {
        unsafe { gh_mac_is_signed_build() }
    }

    fn bundle_info(&self) -> BundleInfo {
        let mut ver = vec![0i8; 64];
        let mut bld = vec![0i8; 64];
        let mut bundle = vec![0i8; 1024];
        let mut exe = vec![0i8; 1024];
        unsafe {
            gh_mac_bundle_info(
                ver.as_mut_ptr(),
                ver.len() as c_int,
                bld.as_mut_ptr(),
                bld.len() as c_int,
                bundle.as_mut_ptr(),
                bundle.len() as c_int,
                exe.as_mut_ptr(),
                exe.len() as c_int,
            );
            BundleInfo {
                version: c_to_str(ver.as_ptr()),
                build: c_to_str(bld.as_ptr()),
                bundle_path: c_to_str(bundle.as_ptr()),
                exe_path: c_to_str(exe.as_ptr()),
            }
        }
    }

    fn launched_as_login_item(&self) -> bool {
        unsafe { gh_mac_launched_as_login_item() }
    }

    fn keychain_save(&self, service: &str, account: &str, label: &str, password: &str) -> bool {
        let (Some(s), Some(a), Some(l), Some(p)) =
            (cstr(service), cstr(account), cstr(label), cstr(password))
        else {
            return false;
        };
        unsafe { gh_mac_keychain_save(s.as_ptr(), a.as_ptr(), l.as_ptr(), p.as_ptr()) }
    }

    fn keychain_read(&self, service: &str, account: &str) -> Option<String> {
        let (Some(s), Some(a)) = (cstr(service), cstr(account)) else {
            return None;
        };
        unsafe { take_c_string(gh_mac_keychain_read(s.as_ptr(), a.as_ptr())) }
    }

    fn keychain_delete(&self, service: &str, account: &str) {
        let (Some(s), Some(a)) = (cstr(service), cstr(account)) else {
            return;
        };
        unsafe { gh_mac_keychain_delete(s.as_ptr(), a.as_ptr()) };
    }

    fn defaults_get_bool(&self, suite: Option<&str>, key: &str, fallback: bool) -> bool {
        let Some(k) = cstr(key) else { return fallback };
        let s = cstr_opt(suite);
        unsafe {
            gh_mac_defaults_get_bool(
                s.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
                k.as_ptr(),
                fallback,
            )
        }
    }

    fn defaults_set_bool(&self, suite: Option<&str>, key: &str, value: bool) {
        let Some(k) = cstr(key) else { return };
        let s = cstr_opt(suite);
        unsafe {
            gh_mac_defaults_set_bool(s.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()), k.as_ptr(), value);
        }
    }

    fn defaults_get_string(&self, suite: Option<&str>, key: &str) -> Option<String> {
        let k = cstr(key)?;
        let s = cstr_opt(suite);
        unsafe {
            take_c_string(gh_mac_defaults_get_string(
                s.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
                k.as_ptr(),
            ))
        }
    }

    fn defaults_set_string(&self, suite: Option<&str>, key: &str, value: Option<&str>) {
        let Some(k) = cstr(key) else { return };
        let s = cstr_opt(suite);
        let v = cstr_opt(value);
        unsafe {
            gh_mac_defaults_set_string(
                s.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()),
                k.as_ptr(),
                v.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()),
            );
        }
    }

    fn defaults_get_int(&self, suite: Option<&str>, key: &str, fallback: i64) -> i64 {
        let Some(k) = cstr(key) else { return fallback };
        let s = cstr_opt(suite);
        unsafe {
            gh_mac_defaults_get_int(s.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()), k.as_ptr(), fallback)
        }
    }

    fn defaults_set_int(&self, suite: Option<&str>, key: &str, value: i64) {
        let Some(k) = cstr(key) else { return };
        let s = cstr_opt(suite);
        unsafe {
            gh_mac_defaults_set_int(s.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()), k.as_ptr(), value);
        }
    }

    fn defaults_get_string_array(&self, suite: Option<&str>, key: &str) -> Vec<String> {
        let Some(k) = cstr(key) else { return Vec::new() };
        let s = cstr_opt(suite);
        let Some(raw) = (unsafe {
            take_c_string(gh_mac_defaults_get_string_array(
                s.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
                k.as_ptr(),
            ))
        }) else {
            return Vec::new();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    fn defaults_set_string_array(&self, suite: Option<&str>, key: &str, values: &[String]) {
        let Some(k) = cstr(key) else { return };
        let s = cstr_opt(suite);
        let json = serde_json::to_string(values).unwrap_or_else(|_| "[]".into());
        let Some(cj) = cstr(&json) else { return };
        unsafe {
            gh_mac_defaults_set_string_array(
                s.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
                k.as_ptr(),
                cj.as_ptr(),
            );
        }
    }

    fn metal_gpu_info(&self) -> Option<MetalGpuInfo> {
        let mut name = vec![0i8; 256];
        let mut budget = 0u64;
        let mut alloc = 0u64;
        let ok =
            unsafe { gh_mac_metal_gpu_info(name.as_mut_ptr(), name.len() as c_int, &mut budget, &mut alloc) };
        if !ok {
            return None;
        }
        Some(MetalGpuInfo {
            name: unsafe { c_to_str(name.as_ptr()) },
            recommended_working_set_bytes: budget,
            current_allocated_bytes: alloc,
        })
    }

    fn screen_names(&self) -> Vec<String> {
        let Some(raw) = (unsafe { take_c_string(gh_mac_screen_names()) }) else {
            return Vec::new();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    fn show_in_finder(&self, path: &str) {
        if let Some(p) = cstr(path) {
            unsafe { gh_mac_show_in_finder(p.as_ptr()) };
        }
    }

    fn move_to_trash(&self, path: &str) -> bool {
        let Some(p) = cstr(path) else { return false };
        unsafe { gh_mac_move_to_trash(p.as_ptr()) }
    }

    fn open_url(&self, url: &str) {
        if let Some(u) = cstr(url) {
            unsafe { gh_mac_open_url(u.as_ptr()) };
        }
    }

    fn open_in_terminal(&self, command: &std::path::Path) -> std::io::Result<()> {
        let status = guesthouse_core::environment::Child::Tool
            .command("/usr/bin/open")
            .args(["-a", "Terminal"])
            .arg(std::path::absolute(command)?)
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(format!("Terminal could not open the console ({status})")))
        }
    }

    fn activate_app(&self) {
        unsafe { gh_mac_activate_app() };
    }

    fn activate_pid(&self, pid: u32) -> bool {
        unsafe { gh_mac_activate_pid(pid as c_int) }
    }

    fn request_redraw(&self) {
        unsafe { gh_mac_request_redraw() };
    }

    fn set_window_blur(&self, blur_radius: i32) {
        unsafe { gh_mac_set_window_blur(blur_radius as c_int) };
    }

    fn notify(&self, identifier: &str, title: &str, body: &str) {
        let (Some(i), Some(t), Some(b)) = (cstr(identifier), cstr(title), cstr(body)) else {
            return;
        };
        unsafe { gh_mac_notify(i.as_ptr(), t.as_ptr(), b.as_ptr()) };
    }

    fn set_menu_bar_items(&self, show: bool, items: &[MenuBarItem], cb: MenuBarCallback) {
        if let Ok(mut guard) = MENU_CB.lock() {
            *guard = Some(cb);
        }
        let json = serde_json::to_string(items).unwrap_or_else(|_| "[]".into());
        let Some(cjson) = cstr(&json) else { return };
        unsafe {
            gh_mac_set_menu_bar_items(show, cjson.as_ptr(), Some(menu_trampoline), std::ptr::null_mut())
        };
    }

    fn quit_confirm(&self, running_count: usize) -> QuitChoice {
        match unsafe { gh_mac_quit_confirm(running_count as c_int) } {
            1 => QuitChoice::KeepRunning { remember: false },
            2 => QuitChoice::ShutDownAll { remember: false },
            3 => QuitChoice::KeepRunning { remember: true },
            4 => QuitChoice::ShutDownAll { remember: true },
            _ => QuitChoice::Cancel,
        }
    }

    fn register_launch_agent(&self) -> AgentRegistration {
        let mut err = vec![0i8; 512];
        match unsafe { gh_mac_sm_register_agent(err.as_mut_ptr(), err.len() as c_int) } {
            0 => AgentRegistration::Ready,
            1 => AgentRegistration::NeedsApproval,
            _ => AgentRegistration::Failed(unsafe { c_to_str(err.as_ptr()) }),
        }
    }

    fn agent_checks_out(&self, pid: i32) -> bool {
        unsafe { gh_mac_agent_checks_out(pid) != 0 }
    }

    fn unregister_launch_agent(&self) -> Result<(), String> {
        let mut err = vec![0i8; 512];
        if unsafe { gh_mac_sm_unregister_agent(err.as_mut_ptr(), err.len() as c_int) } {
            Ok(())
        } else {
            Err(unsafe { c_to_str(err.as_ptr()) })
        }
    }
}

/// In-memory `Shell` double for unit tests.
#[derive(Default)]
pub struct MockShell {
    pub signed: bool,
    pub bundle: BundleInfo,
    pub login_item: bool,
    pub quit_choice: Option<QuitChoice>,
    pub trash_ok: bool,
    pub metal: Option<MetalGpuInfo>,
    pub keychain_locked: bool,
    pub keychain: Mutex<HashMap<(String, String), String>>,
    pub defaults_bool: Mutex<HashMap<String, bool>>,
    pub defaults_str: Mutex<HashMap<String, String>>,
    pub defaults_str_arr: Mutex<HashMap<String, Vec<String>>>,
    pub defaults_int: Mutex<HashMap<String, i64>>,
    pub window_blur: Mutex<Option<i32>>,
    pub notifications: Mutex<Vec<(String, String, String)>>,
    pub revealed: Mutex<Vec<String>>,
    pub urls: Mutex<Vec<String>>,
    pub terminal_commands: Mutex<Vec<std::path::PathBuf>>,
    pub menu_items: Mutex<Option<(bool, Vec<MenuBarItem>)>>,
}

impl MockShell {
    pub fn new() -> Self {
        Self {
            trash_ok: true,
            bundle: BundleInfo {
                version: "1.0.0-test".into(),
                build: "1".into(),
                bundle_path: "/Applications/Guesthouse.app".into(),
                exe_path: "/Applications/Guesthouse.app/Contents/MacOS/Guesthouse".into(),
            },
            ..Default::default()
        }
    }
}

impl Shell for MockShell {
    fn is_signed_build(&self) -> bool {
        self.signed
    }
    fn bundle_info(&self) -> BundleInfo {
        self.bundle.clone()
    }
    fn launched_as_login_item(&self) -> bool {
        self.login_item
    }

    fn keychain_save(&self, service: &str, account: &str, _label: &str, password: &str) -> bool {
        if self.keychain_locked {
            return false;
        }
        self.keychain.lock().unwrap().insert((service.into(), account.into()), password.into());
        true
    }
    fn keychain_read(&self, service: &str, account: &str) -> Option<String> {
        self.keychain.lock().unwrap().get(&(service.into(), account.into())).cloned()
    }
    fn keychain_delete(&self, service: &str, account: &str) {
        self.keychain.lock().unwrap().remove(&(service.into(), account.into()));
    }

    fn defaults_get_bool(&self, _suite: Option<&str>, key: &str, fallback: bool) -> bool {
        *self.defaults_bool.lock().unwrap().get(key).unwrap_or(&fallback)
    }
    fn defaults_set_bool(&self, _suite: Option<&str>, key: &str, value: bool) {
        self.defaults_bool.lock().unwrap().insert(key.into(), value);
    }
    fn defaults_get_string(&self, _suite: Option<&str>, key: &str) -> Option<String> {
        self.defaults_str.lock().unwrap().get(key).cloned()
    }
    fn defaults_set_string(&self, _suite: Option<&str>, key: &str, value: Option<&str>) {
        let mut map = self.defaults_str.lock().unwrap();
        match value {
            Some(v) => {
                map.insert(key.into(), v.into());
            }
            None => {
                map.remove(key);
            }
        }
    }
    fn defaults_get_int(&self, _suite: Option<&str>, key: &str, fallback: i64) -> i64 {
        *self.defaults_int.lock().unwrap().get(key).unwrap_or(&fallback)
    }
    fn defaults_set_int(&self, _suite: Option<&str>, key: &str, value: i64) {
        self.defaults_int.lock().unwrap().insert(key.into(), value);
    }
    fn defaults_get_string_array(&self, _suite: Option<&str>, key: &str) -> Vec<String> {
        self.defaults_str_arr.lock().unwrap().get(key).cloned().unwrap_or_default()
    }
    fn defaults_set_string_array(&self, _suite: Option<&str>, key: &str, values: &[String]) {
        self.defaults_str_arr.lock().unwrap().insert(key.into(), values.to_vec());
    }

    fn metal_gpu_info(&self) -> Option<MetalGpuInfo> {
        self.metal.clone()
    }
    fn screen_names(&self) -> Vec<String> {
        vec!["Built-in Retina Display".into()]
    }
    fn show_in_finder(&self, path: &str) {
        self.revealed.lock().unwrap().push(path.into());
    }
    fn move_to_trash(&self, path: &str) -> bool {
        self.revealed.lock().unwrap().push(format!("trash:{path}"));
        self.trash_ok
    }
    fn open_url(&self, url: &str) {
        self.urls.lock().unwrap().push(url.into());
    }
    fn open_in_terminal(&self, command: &std::path::Path) -> std::io::Result<()> {
        self.terminal_commands.lock().unwrap().push(command.to_path_buf());
        Ok(())
    }
    fn activate_app(&self) {}
    fn request_redraw(&self) {}
    fn set_window_blur(&self, blur_radius: i32) {
        *self.window_blur.lock().unwrap() = Some(blur_radius);
    }
    fn notify(&self, identifier: &str, title: &str, body: &str) {
        self.notifications.lock().unwrap().push((identifier.into(), title.into(), body.into()));
    }
    fn set_menu_bar_items(&self, show: bool, items: &[MenuBarItem], _cb: MenuBarCallback) {
        *self.menu_items.lock().unwrap() = Some((show, items.to_vec()));
    }
    fn quit_confirm(&self, _running_count: usize) -> QuitChoice {
        self.quit_choice.unwrap_or(QuitChoice::KeepRunning { remember: false })
    }
    fn register_launch_agent(&self) -> AgentRegistration {
        AgentRegistration::Ready
    }
    fn unregister_launch_agent(&self) -> Result<(), String> {
        Ok(())
    }
    fn agent_checks_out(&self, _pid: i32) -> bool {
        true
    }
}
