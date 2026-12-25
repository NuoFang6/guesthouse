//! Programs for the graphics card of two machines that run at once, each on its machine's desktop. One stays there,
//! and the other looks around.

use guesthouse_jail::windows::{Handles, Jail, Jailed, applied};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::os::windows::io::{AsHandle, OwnedHandle};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_FUNCTION, HANDLE,
};
use windows_sys::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GdiFlush, GetDC, ReleaseDC, SRCCOPY, SelectObject,
};
use windows_sys::Win32::Storage::FileSystem::WRITE_DAC;
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_CREATEMENU, DESKTOP_CREATEWINDOW, DESKTOP_HOOKCONTROL, DESKTOP_READOBJECTS,
    GetProcessWindowStation, GetThreadDesktop, GetUserObjectInformationW, OpenDesktopW, OpenInputDesktop,
    OpenWindowStationW, UOI_NAME,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId};
use windows_sys::w;

/// The first argument of the one that starts another, of the one that stays, and of the one that looks around.
const STARTS: &str = "--starts";
const STAYS: &str = "--stays-on-its-desktop";
const LOOKS: &str = "--looks-around";
/// Pixels each way of the part of the screen that is looked at.
const PART: i32 = 256;
/// Rights at a station, as in Windows' SDK: to look for its desktops, to make one there, and to use its atoms.
const WINSTA_ENUMDESKTOPS: u32 = 1;
const WINSTA_CREATEDESKTOP: u32 = 8;
const WINSTA_ACCESSGLOBALATOMS: u32 = 0x20;

pub fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.first().map(String::as_str) {
        Some(STARTS) => return start_one(&arguments[1..]),
        Some(STAYS) => return stay(),
        Some(LOOKS) => return look_around(&arguments[1]),
        _ => {}
    }
    let here = own_place();
    let machine = u128::from(std::process::id()) << 64;
    let (staying, input, mut output) = start(&Jail::for_gpu_starter(machine, 1), &[STARTS, STAYS]);
    let line = output.by_ref().bytes().map(Result::unwrap).take_while(|&byte| byte != b'\n').collect();
    let its = String::from_utf8(line).unwrap();
    // As seen from there, so its win32k calls work.
    let its = its.trim();
    let is_own = its.starts_with("guesthouse.");
    println!(
        "the program for the card has a window station of its own: {}",
        if is_own { "yes" } else { "no" }
    );

    let (looking, _input, mut output) = start(&Jail::for_gpu_starter(machine + 1, 1), &[STARTS, LOOKS, its]);
    let mut said = String::new();
    output.read_to_string(&mut said).unwrap();
    assert_eq!(looking.wait().unwrap(), 0, "the one that looks said:\n{said}");
    assert!(said.contains("looked at all"), "the one that looks said:\n{said}");
    drop(input);
    assert_eq!(staying.wait().unwrap(), 0);
    assert_eq!(own_place(), here, "this program is where it was");
    println!("windows jail with a graphics card and no screen ... ok");
}

fn start(jail: &Jail, arguments: &[&str]) -> (Jailed, io::PipeWriter, BufReader<File>) {
    let (stdin, input) = io::pipe().unwrap();
    let (output, stdout) = io::pipe().unwrap();
    let stderr = Some(OwnedHandle::from(stdout.try_clone().unwrap()));
    let handles = Handles { stdin: Some(stdin.into()), stdout: Some(stdout.into()), stderr };
    let arguments: Vec<&OsStr> = arguments.iter().map(OsStr::new).collect();
    let program = std::env::current_exe().unwrap();
    let jailed = jail.spawn(&program, &arguments, handles).unwrap();
    (jailed, input, BufReader::new(OwnedHandle::from(output).into()))
}

/// Starts a program with what this one was given, and ends as it does.
fn start_one(arguments: &[String]) {
    assert!(applied().contained(), "{:?}", applied());
    let handles = Handles {
        stdin: Some(io::stdin().as_handle().try_clone_to_owned().unwrap()),
        stdout: Some(io::stdout().as_handle().try_clone_to_owned().unwrap()),
        stderr: Some(io::stderr().as_handle().try_clone_to_owned().unwrap()),
    };
    let arguments: Vec<&OsStr> = arguments.iter().map(OsStr::new).collect();
    let jail = Jail::for_gpu_program(1);
    let program = jail.spawn(&std::env::current_exe().unwrap(), &arguments, handles).unwrap();
    std::process::exit(program.wait().unwrap() as i32);
}

fn stay() {
    println!("{}", own_place().join("\\"));
    io::stdout().flush().unwrap();
    io::stdin().read_to_end(&mut Vec::new()).unwrap();
}

/// `others` is the name of the other one's desktop, with its station's. The two are in one station if the user may give
/// none a name.
fn look_around(others: &str) {
    let (others_station, others) = others.split_once('\\').unwrap();
    let [station, desktop] = own_place();
    assert_ne!(station, "WinSta0", "it's in the station that has the screen");
    assert!(desktop.starts_with("guesthouse.") && desktop != others, "it's on {desktop}");

    // SAFETY: plain calls, and names that end in a zero.
    unsafe {
        // None is ever shown in this station, so there is nothing to refuse.
        let shown = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        let error = io::Error::last_os_error();
        assert!(shown.is_null(), "it opens the desktop that is shown");
        assert_eq!(error.raw_os_error(), Some(ERROR_INVALID_FUNCTION as i32), "{error}");
        assert_refused(OpenWindowStationW(w!("WinSta0"), 0, WINSTA_ENUMDESKTOPS), "the user's station");
        let name: Vec<u16> = others.encode_utf16().chain([0]).collect();
        let opened = OpenDesktopW(name.as_ptr(), 0, 0, DESKTOP_READOBJECTS);
        if others_station == station {
            assert_refused(opened, "the other one's desktop");
        } else {
            let error = io::Error::last_os_error();
            assert!(opened.is_null(), "the other one's desktop is in its station");
            assert_eq!(error.raw_os_error(), Some(ERROR_FILE_NOT_FOUND as i32), "{error}");
            let name: Vec<u16> = others_station.encode_utf16().chain([0]).collect();
            assert_refused(
                OpenWindowStationW(name.as_ptr(), 0, WINSTA_ENUMDESKTOPS),
                "the other one's station",
            );
        }
        // It has its own station, and Windows lets it open none by a name. So more rights are asked for the one it has.
        let own = own_station_with(WINSTA_ACCESSGLOBALATOMS);
        assert!(!own.is_null(), "its own station: {}", io::Error::last_os_error());
        CloseHandle(own);
        for (more, what) in [
            (WRITE_DAC, "its own station to change who may open it"),
            (WINSTA_CREATEDESKTOP, "its own station for another desktop"),
        ] {
            assert_refused(own_station_with(more), what);
        }
        // Its own desktop it can open by its name, so that isn't what is refused.
        let name: Vec<u16> = desktop.encode_utf16().chain([0]).collect();
        let own = OpenDesktopW(name.as_ptr(), 0, 0, DESKTOP_READOBJECTS);
        assert!(!own.is_null(), "its own: {}", io::Error::last_os_error());
        CloseDesktop(own);
        // But only with the rights that it was given.
        for (more, what) in [
            (WRITE_DAC, "its own to change who may open it"),
            (DESKTOP_CREATEWINDOW, "its own for a window"),
            (DESKTOP_CREATEMENU, "its own for a menu"),
            (DESKTOP_HOOKCONTROL, "its own to hear what is typed"),
        ] {
            assert_refused(OpenDesktopW(name.as_ptr(), 0, 0, more), what);
        }
    }
    assert!(is_black(), "it reads the screen");
    println!("looked at all");
    io::stdout().flush().unwrap();
}

/// Another handle of the station that this process is in, with these rights, or a null.
fn own_station_with(rights: u32) -> HANDLE {
    let mut more = null_mut();
    // SAFETY: the station's handle is the process's own, and `more` is a place for one.
    unsafe {
        let this = GetCurrentProcess();
        DuplicateHandle(this, GetProcessWindowStation(), this, &mut more, rights, 0, 0);
    }
    more
}

#[track_caller]
fn assert_refused(opened: HANDLE, what: &str) {
    let error = io::Error::last_os_error();
    assert!(opened.is_null(), "it opens {what}");
    assert_eq!(error.raw_os_error(), Some(ERROR_ACCESS_DENIED as i32), "{what}: {error}");
}

/// Whether a part of the screen comes out as nothing. What is in it stays in here.
fn is_black() -> bool {
    let header = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: PART,
        biHeight: PART,
        biPlanes: 1,
        biBitCount: 32,
        ..Default::default()
    };
    let info = BITMAPINFO { bmiHeader: header, ..Default::default() };
    let mut pixels = null_mut();
    // SAFETY: the bitmap has a pixel of four bytes for each of its places, and stays until they are read.
    // Whatever is made is taken back once.
    unsafe {
        let screen = GetDC(null_mut());
        let memory = CreateCompatibleDC(screen);
        let bitmap = CreateDIBSection(memory, &info, DIB_RGB_COLORS, &mut pixels, null_mut(), 0);
        assert!(!bitmap.is_null(), "no bitmap: {}", io::Error::last_os_error());
        let before = SelectObject(memory, bitmap);
        BitBlt(memory, 0, 0, PART, PART, screen, 0, 0, SRCCOPY);
        GdiFlush();
        let read = std::slice::from_raw_parts(pixels.cast::<u32>(), (PART * PART) as usize);
        let black = read.iter().all(|pixel| pixel & 0xFF_FFFF == 0);
        SelectObject(memory, before);
        DeleteObject(bitmap);
        DeleteDC(memory);
        ReleaseDC(null_mut(), screen);
        black
    }
}

/// The names of the station that this process is in and of the desktop that this thread is on.
fn own_place() -> [String; 2] {
    // SAFETY: plain calls, for handles that aren't to be closed.
    let (station, desktop) = unsafe { (GetProcessWindowStation(), GetThreadDesktop(GetCurrentThreadId())) };
    [station, desktop].map(|object| {
        let (mut name, mut size) = ([0u16; 256], 0);
        let length = size_of_val(&name) as u32;
        // SAFETY: the buffer is as long as said.
        let got = unsafe {
            GetUserObjectInformationW(object, UOI_NAME, name.as_mut_ptr().cast(), length, &mut size)
        };
        assert_ne!(got, 0, "{}", io::Error::last_os_error());
        String::from_utf16_lossy(&name[..name.iter().position(|&unit| unit == 0).unwrap()])
    })
}
