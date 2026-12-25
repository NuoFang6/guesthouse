//! The jail of what copies a guest's screen: it can read the registry on one thread, once, while a graphics driver
//! starts, and has nothing of that left. No other jail gets a token for it. A starter's program starts it.

use guesthouse_jail::windows::registry::with_registry;
use guesthouse_jail::windows::{Handles, Jail, applied};
use std::ffi::OsStr;
use std::io::{self, Read};
use std::os::windows::io::{AsHandle, OwnedHandle};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{null, null_mut};
use std::sync::mpsc::channel;
use std::thread;
use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_VERIFYCONTEXT, CryptAcquireContextW, CryptReleaseContext, PROV_RSA_FULL,
};
use windows_sys::Win32::Security::{TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_QUERY};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, HKEY_USERS, KEY_READ, RegCloseKey,
    RegOpenKeyExW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, OpenThreadToken, SetThreadToken,
};
use windows_sys::w;

/// The first argument of a starter: it starts the jail that the second one names, for what the third one says.
pub const STARTS: &str = "--starts-a-copier";
pub const INSIDE: &str = "--inside-the-copiers-jail";

pub fn main() {
    let good = ["reads", "a panic", "the user's part", "the other roots"];
    let left_open = ["a second handle", "a user's key", "a thread with it"];
    for what in good.into_iter().chain(left_open) {
        try_in("copier", what);
    }
    try_in("program", "no token");
    let refused = Jail::for_gpu_copier().sid().unwrap_err();
    assert!(refused.to_string().contains("only a program in a container"), "{refused}");
    println!("windows jail for a guest's screen ... ok");
}

fn try_in(jail: &str, what: &str) {
    let (mut output, stdout) = io::pipe().unwrap();
    let stderr = Some(OwnedHandle::from(stdout.try_clone().unwrap()));
    let handles = Handles { stdin: None, stdout: Some(stdout.into()), stderr };
    let program = std::env::current_exe().unwrap();
    let starter = Jail::for_gpu_starter(u128::from(std::process::id()) << 64, 1);
    let jailed = starter.spawn(&program, &[STARTS, jail, what].map(OsStr::new), handles).unwrap();
    let mut said = String::new();
    output.read_to_string(&mut said).unwrap();
    assert_eq!(jailed.wait().unwrap(), 0, "{what}: {said}");
    assert!(said.contains("tried all"), "{what}: {said}");
}

pub fn inside(arguments: &[String]) {
    let what = arguments.last().unwrap().as_str();
    if arguments[0] == STARTS {
        start(&arguments[1], what);
    }
    let walls = applied();
    assert!(!walls.no_win32k_calls && walls.no_dynamic_code, "{walls:?}");
    assert!(!reads(), "the registry is open before");
    match what {
        "reads" => {
            let with_it = with_registry(|| {
                assert!(token_refused(), "the token on the thread opens for more than a look");
                assert!(has_cryptography(), "Windows' cryptography, which NVIDIA's driver starts with");
                (reads(), thread::spawn(reads).join().unwrap())
            });
            assert_eq!(with_it.unwrap(), (true, false), "on this thread and on another");
            assert!(with_registry(|| ()).is_err(), "it's only good once");
        }
        "a second handle" => {
            let error = with_registry(|| assert!(double_the_token(), "it can't be doubled")).unwrap_err();
            assert!(error.to_string().contains("left this open: a token"), "{error}");
        }
        "a user's key" => {
            let error = with_registry(|| leave_open(HKEY_CURRENT_USER, w!("Software"))).unwrap_err();
            assert!(error.to_string().to_uppercase().contains(r"THE KEY \REGISTRY\USER\S-1-"), "{error}");
        }
        "a thread with it" => {
            let (go, wait) = channel::<()>();
            let mut other = None;
            let error = with_registry(|| {
                let (on, is_on) = channel();
                other = Some(thread::spawn(move || {
                    on.send(put_on_the_token()).unwrap();
                    let _ = wait.recv();
                }));
                assert!(is_on.recv().unwrap(), "another thread can't put it on");
            });
            assert!(error.unwrap_err().to_string().contains("a token on thread"));
            drop(go);
            other.unwrap().join().unwrap();
        }
        "the other roots" => {
            with_registry(|| {
                // This is the root itself, which stays open until somebody closes it.
                leave_open(HKEY_USERS, null());
                assert!(opens(HKEY_USERS, w!(".DEFAULT")) && opens(HKEY_CLASSES_ROOT, w!("CLSID")));
            })
            .unwrap();
            assert!(!opens(HKEY_USERS, w!(".DEFAULT")) && !opens(HKEY_CLASSES_ROOT, w!("CLSID")));
        }
        "a panic" => {
            std::panic::set_hook(Box::new(|_| {}));
            let done = catch_unwind(AssertUnwindSafe(|| with_registry(|| -> () { panic!("a driver") })));
            drop(std::panic::take_hook());
            assert!(done.is_err());
        }
        "the user's part" => {
            with_registry(|| {
                assert!(opens(HKEY_CURRENT_USER, w!("Software")), "the user's part is closed to it");
            })
            .unwrap();
            assert!(!opens(HKEY_CURRENT_USER, w!("Software")), "the user's part is still open");
        }
        "no token" => {
            let error = with_registry(|| ()).unwrap_err();
            assert!(error.to_string().contains("has no token"), "{error}");
        }
        other => panic!("nothing is called {other}"),
    }
    assert!(!reads() && !thread::spawn(reads).join().unwrap(), "the registry is open after");
    println!("tried all");
}

/// Is the starter until the other one has ended.
fn start(jail: &str, what: &str) -> ! {
    let own = |handle: io::Result<OwnedHandle>| Some(handle.unwrap());
    let handles = Handles {
        stdin: None,
        stdout: own(io::stdout().as_handle().try_clone_to_owned()),
        stderr: own(io::stderr().as_handle().try_clone_to_owned()),
    };
    let jail = if jail == "copier" { Jail::for_gpu_copier() } else { Jail::for_gpu_program(1) };
    let program = std::env::current_exe().unwrap();
    let jailed = jail.spawn(&program, &[INSIDE, what].map(OsStr::new), handles).unwrap();
    std::process::exit(jailed.wait().unwrap() as i32)
}

/// Whether this thread can read what Windows has on the PC's graphics cards.
fn reads() -> bool {
    opens(HKEY_LOCAL_MACHINE, w!("SYSTEM\\CurrentControlSet\\Control\\Class"))
}

fn opens(root: HKEY, name: *const u16) -> bool {
    let mut key = null_mut();
    // SAFETY: the name ends in a zero, `key` is a place for a handle, and that is closed if it was opened.
    unsafe {
        let opened = RegOpenKeyExW(root, name, 0, KEY_READ, &mut key) == 0;
        if opened {
            RegCloseKey(key);
        }
        opened
    }
}

/// Reads it, and doesn't close it.
fn leave_open(root: HKEY, name: *const u16) {
    let mut key = null_mut();
    // SAFETY: the name ends in a zero or there is none, and `key` is a place for a handle.
    assert_eq!(unsafe { RegOpenKeyExW(root, name, 0, KEY_READ, &mut key) }, 0);
}

fn put_on_the_token() -> bool {
    let number = std::env::var("GUESTHOUSE_REGISTRY_TOKEN").unwrap().parse().unwrap();
    // SAFETY: the handle is open while the first thread has the token, and no thread's number means this one.
    unsafe { SetThreadToken(null(), std::ptr::with_exposed_provenance_mut(number)) != 0 }
}

/// For anything but to be asked what it is.
fn token_refused() -> bool {
    /// Each right that a token has beside those named below: to change it, to read and write its access list, and to own it.
    const OTHERS: [u32; 7] = [0x1, 0x20, 0x40, 0x80, 0x2_0000, 0x4_0000, 0x8_0000];
    let named = [TOKEN_IMPERSONATE, TOKEN_DUPLICATE, TOKEN_QUERY | TOKEN_IMPERSONATE];
    named.into_iter().chain(OTHERS).all(|access| {
        let mut token: HANDLE = null_mut();
        // SAFETY: this thread's handle needs no closing, and `token` is a place for one.
        unsafe { OpenThreadToken(GetCurrentThread(), access, 0, &mut token) == 0 }
    })
}

/// Windows' older one, which looks at the thread's token first, and reads the registry.
fn has_cryptography() -> bool {
    let mut provider = 0;
    // SAFETY: `provider` is a place for its number, and Windows chooses what isn't named.
    unsafe {
        let there =
            CryptAcquireContextW(&mut provider, null(), null(), PROV_RSA_FULL, CRYPT_VERIFYCONTEXT) != 0;
        there && CryptReleaseContext(provider, 0) != 0
    }
}

/// Its number is in the program's variable.
fn double_the_token() -> bool {
    let number = std::env::var("GUESTHOUSE_REGISTRY_TOKEN").unwrap().parse().unwrap();
    let mut second: HANDLE = null_mut();
    // SAFETY: the handle is open while the thread has the token, and `second` is a place for one.
    unsafe {
        let own = GetCurrentProcess();
        let token = std::ptr::with_exposed_provenance_mut(number);
        DuplicateHandle(own, token, own, &mut second, 0, 0, DUPLICATE_SAME_ACCESS) != 0
    }
}
