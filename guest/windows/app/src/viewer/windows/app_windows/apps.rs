//! The Start menu's programs, which program a window is of, and a program's icon.

use super::com::{all_programs, in_apartment, target_of};
use super::json::{Value, num, text};
use super::link::{answer, js};
use super::native::*;
use super::picture::{Image, png_on_square, png_stretched};
use super::state::*;
use super::xml;
use crate::viewer::package_id::{
    AUMID_PREFIX as AUMID, IdentityAction, is_packaged_aumid, packaged_shell_path,
};
use guesthouse_basics::text::base64_encode;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::Arc;
use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FindClose, FindFirstFileW, FindNextFileW, GetFileVersionInfoSizeW,
    GetFileVersionInfoW, VerQueryValueW, WIN32_FIND_DATAW,
};
use windows_sys::Win32::Storage::Packaging::Appx::{
    GetApplicationUserModelId, GetPackageFullName, GetPackagePathByFullName, GetPackagesByPackageFamily,
};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows_sys::Win32::System::SystemInformation::{GetSystemDirectoryW, GetWindowsDirectoryW};
use windows_sys::Win32::System::Threading::OpenProcess;
use windows_sys::Win32::UI::Shell::{
    ExtractAssociatedIconW, FOLDERID_CommonStartMenu, FOLDERID_StartMenu, SHELLEXECUTEINFOW,
    SHGetKnownFolderPath, SHLoadIndirectString, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, EnumChildWindows, GetClassLongPtrW, HICON, PrivateExtractIconsW, SendMessageTimeoutW,
};

// ================================================================ The Start menu's programs
const ICON_SIDE: i32 = 48;
const APPS_DEPTH: usize = 6;
// Shortcuts of this kind are in the list, marked minor, as nobody starts one to work.
const MINOR_WORDS: [&str; 8] =
    ["uninstall", "help", "readme", "read me", "manual", "license", "release notes", "documentation"];
// What System.Drawing says when GDI+ fails.
const GDI_FAILED: &str = "A generic error occurred in GDI+.";

#[link(name = "kernel32")]
unsafe extern "system" {
    fn FormatMessageW(
        flags: u32,
        source: *const c_void,
        id: u32,
        language: u32,
        buffer: *mut u16,
        size: u32,
        arguments: *const c_void,
    ) -> u32;
}

/// A known folder's path, "" when Windows does not say (as Environment.GetFolderPath gives it).
fn known_folder(id: &windows_sys::core::GUID) -> String {
    let mut path = std::ptr::null_mut();
    // SAFETY: the path Windows gives is freed here.
    unsafe {
        let found = SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut path) == 0 && !path.is_null();
        let text = if found {
            let mut length = 0;
            while *path.add(length) != 0 {
                length += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(path, length))
        } else {
            String::new()
        };
        CoTaskMemFree(path as *const c_void);
        text
    }
}

/// Path.Combine of two parts.
pub fn combine(folder: &str, part: &str) -> String {
    if folder.is_empty() {
        return part.to_owned();
    }
    if is_path_rooted(part) {
        return part.to_owned();
    }
    if folder.ends_with(['\\', '/', ':']) { format!("{folder}{part}") } else { format!("{folder}\\{part}") }
}

fn start_menu_folders() -> [String; 2] {
    [
        combine(&known_folder(&FOLDERID_CommonStartMenu), "Programs"),
        combine(&known_folder(&FOLDERID_StartMenu), "Programs"),
    ]
}

/// The characters .NET Framework's path functions refuse.
pub fn has_invalid_path_chars(path: &str) -> bool {
    path.chars().any(|c| matches!(c, '"' | '<' | '>' | '|') || (c as u32) < 32)
}

pub fn is_path_rooted(path: &str) -> bool {
    path.starts_with(['\\', '/']) || path.chars().nth(1) == Some(':')
}

const ILLEGAL_PATH: &str = "Illegal characters in path.";

// The id of a program is its shortcut's place in the Start menu, with forward slashes and no ".lnk"; the user's own copy wins over the shared one.
pub fn shortcut_of(id: &str) -> Result<Option<String>, String> {
    if has_invalid_path_chars(id) {
        return Err(ILLEGAL_PATH.to_owned());
    }
    if id.contains("..") || is_path_rooted(id) {
        return Ok(None);
    }
    for folder in start_menu_folders().iter().rev() {
        let path = combine(folder, &format!("{}.lnk", id.replace('/', "\\")));
        if std::path::Path::new(&path).is_file() {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// The names in a folder that match a pattern as FindFirstFile matches it (which, as Directory.GetFiles,
/// takes "*.lnk" to match ".lnkx" too, by its short name), files or folders; access denied as .NET says it.
fn find(folder: &str, pattern: &str, folders: bool) -> Result<Vec<String>, String> {
    let query = wide(&combine(folder, pattern));
    let mut names = Vec::new();
    // SAFETY: the data is a local; the search is closed here.
    unsafe {
        let mut data: WIN32_FIND_DATAW = std::mem::zeroed();
        let search = FindFirstFileW(query.as_ptr(), &mut data);
        if search == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            if windows_sys::Win32::Foundation::GetLastError() == 5 {
                return Err(format!("Access to the path '{folder}' is denied."));
            }
            return Ok(names);
        }
        loop {
            let name = from_wide(&data.cFileName);
            let is_folder = (data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
            if is_folder == folders && name != "." && name != ".." {
                names.push(name);
            }
            if FindNextFileW(search, &mut data) == 0 {
                break;
            }
        }
        FindClose(search);
    }
    Ok(names)
}

/// Directory.GetFiles(folder, pattern, AllDirectories): full paths.
fn files_below(folder: &str, pattern: &str) -> Result<Vec<String>, String> {
    let mut found: Vec<String> =
        find(folder, pattern, false)?.iter().map(|name| combine(folder, name)).collect();
    for sub in find(folder, "*", true)? {
        found.extend(files_below(&combine(folder, &sub), pattern)?);
    }
    Ok(found)
}

/// Text compared as StringComparer.OrdinalIgnoreCase compares it: by each UTF-16 unit made upper case.
pub fn ordinal_ignore_case(one: &str, other: &str) -> Ordering {
    let upper = |text: &str| -> Vec<u16> {
        text.encode_utf16()
            .map(|unit| match char::from_u32(u32::from(unit)) {
                Some(c) => {
                    let mut up = c.to_uppercase();
                    match (up.next(), up.next()) {
                        (Some(single), None) if (single as u32) <= 0xFFFF => single as u32 as u16,
                        _ => unit,
                    }
                }
                None => unit,
            })
            .collect()
    };
    upper(one).cmp(&upper(other))
}

/// A key that sorts and matches as OrdinalIgnoreCase.
#[derive(Clone)]
struct NoCase(String);

impl PartialEq for NoCase {
    fn eq(&self, other: &Self) -> bool {
        ordinal_ignore_case(&self.0, &other.0) == Ordering::Equal
    }
}
impl Eq for NoCase {}
impl PartialOrd for NoCase {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for NoCase {
    fn cmp(&self, other: &Self) -> Ordering {
        ordinal_ignore_case(&self.0, &other.0)
    }
}

/// The program's id from its shortcut's path below a Start menu folder, None for one too deep.
pub fn app_id(folder: &str, file: &str) -> Option<String> {
    let units: Vec<u16> = file.encode_utf16().collect();
    let skip = folder.encode_utf16().count() + 1;
    let id = String::from_utf16_lossy(units.get(skip..units.len().checked_sub(4)?)?).replace('\\', "/");
    (id.split('/').count() <= APPS_DEPTH).then_some(id)
}

pub fn is_minor(name: &str) -> bool {
    let name = name.to_lowercase();
    MINOR_WORDS.iter().any(|word| name.contains(word))
}

/// One program in the apps answer.
pub fn app_json(out: &mut String, id: &str, name: &str, target: &str, icon: &str, minor: bool) {
    out.push_str("{\"id\":");
    js(out, id);
    out.push_str(",\"name\":");
    js(out, name);
    out.push_str(",\"target\":");
    js(out, target);
    out.push_str(",\"icon\":");
    js(out, icon);
    out.push_str(&format!(",\"minor\":{}}}", if minor { "true" } else { "false" }));
}

fn shortcut_icon(shortcut: &str) -> String {
    // A UNC path or a file that is not there has no icon (Icon.ExtractAssociatedIcon throws).
    if shortcut.starts_with(r"\\") || !std::path::Path::new(shortcut).is_file() {
        return String::new();
    }
    let mut buffer = wide(shortcut);
    buffer.resize(buffer.len().max(260), 0);
    let mut index = 0u16;
    // SAFETY: the buffer is as long as a path; the icon is destroyed here.
    unsafe {
        let icon = ExtractAssociatedIconW(std::ptr::null_mut(), buffer.as_mut_ptr(), &mut index);
        if icon.is_null() {
            return String::new();
        }
        let png = Image::from_icon(icon).and_then(|image| png_stretched(&image, ICON_SIDE));
        DestroyIcon(icon);
        png.map(|png| base64_encode(&png)).unwrap_or_default()
    }
}

pub fn apps(link: Arc<Link>, n: i64, icons: bool) {
    std::thread::spawn(move || {
        in_apartment(|| match apps_line(n, icons) {
            Ok(line) => link.send(line),
            Err(why) => answer(&link, n, false, &why),
        })
    });
}

/// Whether this is a packaged program's Application User Model ID: Name_publisher!App. An ordinary
/// program in the list of all programs has a path there, or a word of its own choice.
pub fn is_packaged(aumid: &str) -> bool {
    is_packaged_aumid(aumid)
}

/// What the shell starts a packaged program by, from the id `apps` gave it. None for another id.
pub fn packaged_path(id: &str) -> Option<String> {
    packaged_shell_path(id)
}

/// The folder of the package a packaged program is of, "" when Windows does not say.
fn folder_of_family(family: &str) -> String {
    let family = wide(family);
    let (mut count, mut length) = (0u32, 0u32);
    // SAFETY: asked first for the sizes, and then with room for as much as it said.
    unsafe {
        GetPackagesByPackageFamily(
            family.as_ptr(),
            &mut count,
            std::ptr::null_mut(),
            &mut length,
            std::ptr::null_mut(),
        );
        if count == 0 || length == 0 {
            return String::new();
        }
        let mut names = vec![std::ptr::null_mut(); count as usize];
        let mut text = vec![0u16; length as usize];
        if GetPackagesByPackageFamily(
            family.as_ptr(),
            &mut count,
            names.as_mut_ptr(),
            &mut length,
            text.as_mut_ptr(),
        ) != 0
        {
            return String::new();
        }
        package_folder(&from_wide(&text))
    }
}

/// The icon of a packaged program that need not be running, "" when it has none.
fn packaged_icon(aumid: &str) -> String {
    let (family, app) = aumid.split_once('!').unwrap_or((aumid, ""));
    let folder = folder_of_family(family);
    if folder.is_empty() {
        return String::new();
    }
    let logo = package_logo(&folder, app, ICON_SIDE).ok().flatten();
    logo.and_then(|logo| png_on_square(&logo, ICON_SIDE)).map(|png| base64_encode(&png)).unwrap_or_default()
}

pub(super) fn apps_line(n: i64, icons: bool) -> Result<String, String> {
    let mut found: BTreeMap<NoCase, String> = BTreeMap::new();
    for folder in start_menu_folders() {
        if !std::path::Path::new(&folder).is_dir() {
            continue;
        }
        for file in files_below(&folder, "*.lnk")? {
            if let Some(id) = app_id(&folder, &file) {
                found.insert(NoCase(id), file);
            }
        }
    }
    let mut out = format!("{{\"t\":\"answer\",\"re\":{n},\"ok\":true,\"apps\":[");
    let mut first = true;
    for (id, file) in &found {
        let name = file_stem(file);
        if !first {
            out.push(',');
        }
        first = false;
        // The shortcut's own icon carries the arrow Windows puts on shortcuts, so the program's is taken where there is one.
        let target = target_of(file);
        let icon = if icons {
            shortcut_icon(if std::path::Path::new(&target).is_file() { &target } else { file })
        } else {
            String::new()
        };
        app_json(&mut out, &id.0, name, &target, &icon, is_minor(name));
    }
    // A packaged program, such as Notepad, Calculator or one from the Store, has no shortcut.
    for (name, aumid) in all_programs() {
        if name.is_empty() || !is_packaged(&aumid) {
            continue;
        }
        if !first {
            out.push(',');
        }
        first = false;
        let id = format!("{AUMID}{aumid}");
        let icon = if icons { packaged_icon(&aumid) } else { String::new() };
        app_json(&mut out, &id, &name, &id, &icon, is_minor(&name));
    }
    out.push_str("]}");
    Ok(out)
}

/// The message .NET's Win32Exception gives for an error.
fn win32_message(code: u32) -> String {
    let mut buffer = [0u16; 257];
    // FORMAT_MESSAGE_IGNORE_INSERTS | FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_ARGUMENT_ARRAY
    // SAFETY: the buffer holds as many units as said.
    let length = unsafe {
        FormatMessageW(
            0x200 | 0x1000 | 0x2000,
            std::ptr::null(),
            code,
            0,
            buffer.as_mut_ptr(),
            257,
            std::ptr::null(),
        )
    };
    if length == 0 {
        return format!("Unknown error (0x{code:x})");
    }
    let text = String::from_utf16_lossy(&buffer[..(length as usize).min(257)]);
    text.trim_end_matches(|c: char| (c as u32) <= 32 || c == '.').to_owned()
}

// ShellExecuteEx's hInstApp as the error it stands for, as Process.Start reads it.
fn shell_error(code: isize) -> u32 {
    match code {
        2 => 2,
        3 => 3,
        5 => 5,
        8 => 8,
        28..=30 => 1156,
        26 => 32,
        31 => 1155,
        32 => 1157,
        other => other as u32,
    }
}

/// Windows' own copy of a program named by its file name alone, as the Mac names Notepad, Calculator
/// and Explorer. The shell would look in the helper's own folder and its current one first, which is
/// the desktop for a helper started from there, and run a file of that name found there. None for
/// a name with a folder and for a program Windows does not have, which the shell then looks up as before.
pub fn system_program(name: &str) -> Option<String> {
    if name.is_empty() || name.contains(['\\', '/', ':']) || has_invalid_path_chars(name) {
        return None;
    }
    type Folder = unsafe extern "system" fn(*mut u16, u32) -> u32;
    [GetSystemDirectoryW as Folder, GetWindowsDirectoryW as Folder].into_iter().find_map(|folder| {
        let mut buffer = [0u16; 260];
        // SAFETY: the buffer holds as many units as said.
        let length = unsafe { folder(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
        if length == 0 || length >= buffer.len() {
            return None;
        }
        let path = combine(&String::from_utf16_lossy(&buffer[..length]), name);
        std::path::Path::new(&path).is_file().then_some(path)
    })
}

/// Starts a program as Process.Start with UseShellExecute does: by the shell, from its folder, on a
/// thread of the single-threaded apartment, with no error dialog. The error as .NET says it.
pub fn shell_start(path: &str, args: &str) -> Result<(), String> {
    if has_invalid_path_chars(path) {
        return Err(ILLEGAL_PATH.to_owned());
    }
    let folder = directory_of(path);
    let file = wide(path);
    let parameters = wide(args);
    let directory = wide(&folder);
    let use_folder = !folder.is_empty() && std::path::Path::new(&folder).is_dir();
    // SAFETY: the strings live through the call; the process handle is closed here.
    unsafe {
        let joined = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) >= 0;
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        // SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_DDEWAIT | SEE_MASK_FLAG_NO_UI
        info.fMask = 0x40 | 0x100 | 0x400;
        info.lpFile = file.as_ptr();
        info.lpParameters = if args.is_empty() { std::ptr::null() } else { parameters.as_ptr() };
        info.lpDirectory = if use_folder { directory.as_ptr() } else { std::ptr::null() };
        info.nShow = 1;
        let started = ShellExecuteExW(&mut info) != 0;
        let mut error = if started { 0 } else { windows_sys::Win32::Foundation::GetLastError() };
        if !info.hProcess.is_null() {
            CloseHandle(info.hProcess);
        }
        if joined {
            CoUninitialize();
        }
        if started {
            return Ok(());
        }
        if error == 0 {
            error = shell_error(info.hInstApp as isize);
        }
        // ERROR_BAD_EXE_FORMAT, ERROR_EXE_MACHINE_TYPE_MISMATCH
        if error == 193 || error == 216 {
            return Err(
                "The specified executable is not a valid application for this OS platform.".to_owned()
            );
        }
        Err(win32_message(error))
    }
}

// ================================================================ Which program a window is of
// `app` is the same for every window of a program and for every run of it: the program's full path, or
// "aumid:" and the Application User Model ID of a packaged (Store) app. A Store app's window belongs to
// ApplicationFrameHost.exe, the same process for all of them, so the program is the process of the
// CoreWindow inside the frame. `name` is what the program calls itself, not the window's title.

/// Something of a process read into a buffer of a given length, "" when it cannot be.
fn process_text(
    pid: u32,
    length: u32,
    read: unsafe extern "system" fn(*mut c_void, *mut u32, *mut u16) -> u32,
) -> String {
    // SAFETY: the handle is closed here; the buffer holds as many units as said.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return String::new();
        }
        let mut size = length;
        let mut buffer = vec![0u16; length as usize];
        let text = if read(process, &mut size, buffer.as_mut_ptr()) == 0 {
            from_wide(&buffer)
        } else {
            String::new()
        };
        CloseHandle(process);
        text
    }
}

// The ID of the package app the process belongs to, "" for an ordinary program.
fn aumid_of(pid: u32) -> String {
    process_text(pid, 512, GetApplicationUserModelId)
}

fn package_full_name_of(pid: u32) -> String {
    process_text(pid, 256, GetPackageFullName)
}

fn package_folder(full_name: &str) -> String {
    if full_name.is_empty() {
        return String::new();
    }
    let name = wide(full_name);
    let mut length = 520u32;
    let mut path = vec![0u16; 520];
    // SAFETY: the buffer holds as many units as said.
    if unsafe { GetPackagePathByFullName(name.as_ptr(), &mut length, path.as_mut_ptr()) } == 0 {
        from_wide(&path)
    } else {
        String::new()
    }
}

unsafe extern "system" fn core_window(child: HWND, found: LPARAM) -> i32 {
    if class_of(child as Hwnd) != "Windows.UI.Core.CoreWindow" {
        return 1;
    }
    let (_, pid) = thread_process(child as Hwnd);
    if pid != 0 {
        // SAFETY: the number core_window_pid lent for the call.
        unsafe { *(found as *mut u32) = pid };
        return 0;
    }
    1
}

// The process of the CoreWindow inside a frame host's window, 0 while there is none.
fn core_window_pid(frame: Hwnd) -> u32 {
    let mut found = 0u32;
    // SAFETY: the number outlives the call, which is all the callback sees it in.
    unsafe { EnumChildWindows(hwnd(frame), Some(core_window), (&raw mut found) as LPARAM) };
    found
}

/// What a program file says of itself in its version resource: (FileDescription, ProductName), as FileVersionInfo reads them.
fn version_names(path: &str) -> (String, String) {
    let file = wide(path);
    let mut handle = 0u32;
    // SAFETY: the block is as large as Windows says; values are read inside it.
    unsafe {
        let size = GetFileVersionInfoSizeW(file.as_ptr(), &mut handle);
        if size == 0 {
            return (String::new(), String::new());
        }
        let mut block = vec![0u8; size as usize];
        if GetFileVersionInfoW(file.as_ptr(), 0, size, block.as_mut_ptr().cast()) == 0 {
            return (String::new(), String::new());
        }
        let query = |name: &str| -> Option<(*mut c_void, u32)> {
            let name = wide(name);
            let mut value = std::ptr::null_mut();
            let mut length = 0u32;
            (VerQueryValueW(block.as_ptr().cast(), name.as_ptr(), &mut value, &mut length) != 0
                && !value.is_null())
            .then_some((value, length))
        };
        let string = |codepage: &str, name: &str| -> String {
            match query(&format!("\\\\StringFileInfo\\\\{codepage}\\\\{name}")) {
                Some((value, _)) => {
                    let start = value as *const u16;
                    let mut length = 0;
                    while *start.add(length) != 0 {
                        length += 1;
                    }
                    String::from_utf16_lossy(std::slice::from_raw_parts(start, length))
                }
                None => String::new(),
            }
        };
        let langid: i32 = match query("\\VarFileInfo\\Translation") {
            Some((value, _)) => {
                let words = value as *const i16;
                (i32::from(*words) << 16) + i32::from(*words.add(1))
            }
            None => 0x0409_04E4,
        };
        // Some files say a wrong code page; the ones Explorer tries are tried then, and the last read is kept.
        let read = |code: i32| {
            let codepage = format!("{code:08X}");
            (
                string(&codepage, "FileVersion"),
                string(&codepage, "FileDescription"),
                string(&codepage, "ProductName"),
            )
        };
        let mut names = read(langid);
        if names.0.is_empty() {
            for code in [0x0409_04B0, 0x0409_04E4, 0x0409_0000] {
                if code != langid {
                    names = read(code);
                    if !names.0.is_empty() {
                        break;
                    }
                }
            }
        }
        (names.1, names.2)
    }
}

/// The text cut to at most 100 UTF-16 units.
fn at_most_100(text: String) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= 100 { text } else { String::from_utf16_lossy(&units[..100]) }
}

/// The resource string a package's manifest names, or "" (ResolveResource).
fn resolve_resource(full_name: &str, package_name: &str, text: &str) -> String {
    let Some(key) =
        text.get(..12).filter(|start| start.eq_ignore_ascii_case("ms-resource:")).map(|_| &text[12..])
    else {
        return text.trim().to_owned();
    };
    let tries: Vec<String> = if key.starts_with("//") {
        vec![format!("ms-resource:{key}")]
    } else {
        let bare = key.trim_start_matches('/');
        vec![
            format!("ms-resource:{key}"),
            format!("ms-resource://{package_name}/resources/{bare}"),
            format!("ms-resource://{package_name}/{bare}"),
        ]
    };
    for candidate in tries {
        let source = wide(&format!("@{{{full_name}? {candidate}}}"));
        let mut output = [0u16; 256];
        // SAFETY: the buffer holds as many units as said.
        let result =
            unsafe { SHLoadIndirectString(source.as_ptr(), output.as_mut_ptr(), 256, std::ptr::null()) };
        let found = from_wide(&output);
        if result == 0 && !found.is_empty() && !found.starts_with("ms-resource:") {
            return found.trim().to_owned();
        }
    }
    String::new()
}

/// The display name a manifest gives the app of that id ("" for the first app), else the package's (PackageDisplayName).
pub fn manifest_display_name(document: &xml::Document, app_id: &str) -> String {
    let mut display = String::new();
    for (node, _) in document.by_tag("Application") {
        if !app_id.is_empty() && node.attribute("Id") != Some(app_id) {
            continue;
        }
        for child in node.elements() {
            if child.local_name() == "VisualElements"
                && let Some(name) = child.attribute("DisplayName")
            {
                display = name.to_owned();
            }
        }
        break;
    }
    if display.is_empty() {
        for (node, parent) in document.by_tag("DisplayName") {
            if parent.local_name() == "Properties" {
                display = node.inner_text();
            }
        }
    }
    display
}

/// The logo files a manifest names for the app of that id ("" for the first app), as PackageLogo looks
/// for them.
pub fn manifest_logos(document: &xml::Document, app_id: &str) -> Vec<String> {
    let mut logos = Vec::new();
    for (node, parent) in document.by_tag("*") {
        if node.local_name() != "VisualElements"
            || !app_id.is_empty() && parent.attribute("Id") != Some(app_id)
        {
            continue;
        }
        for key in ["Square44x44Logo", "Square150x150Logo", "Logo"] {
            if let Some(value) = node.attribute(key) {
                logos.push(value.to_owned());
            }
        }
        break;
    }
    if logos.is_empty() {
        for (node, parent) in document.by_tag("Logo") {
            if parent.local_name() == "Properties" {
                logos.push(node.inner_text());
            }
        }
    }
    logos
}

/// How near a logo file is to the size wanted: nearest at or above it first, unplated (no coloured square behind it) winning a tie.
pub fn logo_score(width: i32, side: i32, name: &str) -> i32 {
    let near = if width >= side { width - side } else { (side - width) * 4 + 1000 };
    near * 2 + i32::from(!name.to_lowercase().contains("unplated"))
}

fn read_manifest(folder: &str) -> Result<Option<xml::Document>, String> {
    let manifest = combine(folder, "AppxManifest.xml");
    if !std::path::Path::new(&manifest).is_file() {
        return Ok(None);
    }
    let bytes = std::fs::read(&manifest).map_err(|error| error.to_string())?;
    let text = String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)).into_owned();
    xml::parse(&text).map(Some).ok_or_else(|| format!("{manifest} is not well-formed XML"))
}

impl Helper {
    pub fn maybe_identify(&mut self, h: Hwnd, now: i64) {
        let should = {
            let c = &mut self.cells[h];
            let host = c.exe.eq_ignore_ascii_case("ApplicationFrameHost.exe");
            c.id_state.should_identify(host, c.dormant_at, now)
        };
        if should {
            self.identify(h, now);
        }
    }

    pub fn identify(&mut self, h: Hwnd, now: i64) {
        let (src, base_pid, host, was_settled, prev_app_pid, has_app) = {
            let c = &self.cells[h];
            (
                c.src,
                c.pid,
                c.exe.eq_ignore_ascii_case("ApplicationFrameHost.exe"),
                c.id_state.settled,
                c.app_pid,
                !c.app.is_empty(),
            )
        };
        let core_pid = if host { core_window_pid(src) } else { 0 };
        let action = {
            let c = &mut self.cells[h];
            let action = c.id_state.step(host, base_pid, core_pid, now);
            c.id_tries = c.id_state.tries;
            c.id_settled = c.id_state.settled;
            action
        };
        let pid = match action {
            IdentityAction::Wait | IdentityAction::KeepWaiting => return,
            IdentityAction::Fallback(pid) | IdentityAction::Resolved(pid) => pid,
        };
        if was_settled && prev_app_pid == pid && has_app {
            return;
        }
        let path = full_path_of(pid);
        let aumid = aumid_of(pid);
        if path.is_empty() && aumid.is_empty() && was_settled && host {
            self.cells[h].id_state.keep_retrying(now);
            return;
        }
        let app = if aumid.is_empty() { path.clone() } else { format!("aumid:{aumid}") };
        let name = self.name_of_program(&app, &path, pid);
        let c = &mut self.cells[h];
        c.app_pid = pid;
        c.exe_path = path;
        c.app = app;
        c.name = name;
        c.id_settled = true;
    }

    fn name_of_program(&mut self, app: &str, path: &str, pid: u32) -> String {
        if app.is_empty() {
            return String::new();
        }
        let key = app.to_uppercase();
        if let Some(name) = self.program_names.get(&key) {
            return name.clone();
        }
        let mut name = String::new();
        if app.get(..6).is_some_and(|start| start.eq_ignore_ascii_case("aumid:")) {
            name = package_display_name(&app[6..], pid);
        }
        // A program file that is not there has no name (FileVersionInfo throws).
        if name.is_empty() && !path.is_empty() && std::path::Path::new(path).is_file() {
            let (description, product) = version_names(path);
            name = description.trim().to_owned();
            if name.is_empty() {
                name = product.trim().to_owned();
            }
            if name.is_empty() {
                name = file_stem(path).to_owned();
            }
        }
        let name = at_most_100(name);
        if !name.is_empty() {
            self.program_names.insert(key, name.clone());
        }
        name
    }

    // ================================================================ The icon of a window's program
    // Packaged app: the package's own logo. Else the program file's icon resource at the size wanted. Else
    // the window's own icon (the class icon or what it answers WM_GETICON with).
    pub fn icon_of(&mut self, link: &Arc<Link>, n: i64, r: &Value) {
        let Some(c) = self.cell_of(&text(r, "id")).map(|h| &self.cells[h]) else {
            answer(link, n, false, "no window has that id");
            return;
        };
        let side = num(r, "size", 64).clamp(16, 256) as i32;
        let (window, path) = (c.src, c.exe_path.clone());
        let pid = if c.app_pid != 0 { c.app_pid } else { c.pid };
        let link = link.clone();
        std::thread::spawn(move || {
            in_apartment(|| match program_icon(window, &path, pid, side) {
                Ok(Some(icon)) => {
                    let mut line = format!("{{\"t\":\"answer\",\"re\":{n},\"ok\":true,\"icon\":");
                    js(&mut line, &icon);
                    line.push('}');
                    link.send(line);
                }
                Ok(None) => answer(&link, n, false, "the program has no icon"),
                Err(why) => answer(&link, n, false, &why),
            })
        });
    }
}

// A package's own name for the app: its manifest's DisplayName, which is often "ms-resource:Name", read through the resource loader.
fn package_display_name(aumid: &str, pid: u32) -> String {
    let full_name = package_full_name_of(pid);
    let folder = package_folder(&full_name);
    if folder.is_empty() {
        return String::new();
    }
    let Ok(Some(document)) = read_manifest(&folder) else { return String::new() };
    let app_id = aumid.find('!').map_or("", |at| &aumid[at + 1..]);
    let package_name = full_name.split('_').next().unwrap_or("");
    resolve_resource(&full_name, package_name, &manifest_display_name(&document, app_id))
}

fn program_icon(window: Hwnd, path: &str, pid: u32, side: i32) -> Result<Option<String>, String> {
    let folder = package_folder(&package_full_name_of(pid));
    if !folder.is_empty()
        && let Some(logo) =
            package_logo(&folder, aumid_of(pid).split_once('!').map_or("", |(_, app)| app), side)?
    {
        return png_on_square(&logo, side)
            .map(|png| Some(base64_encode(&png)))
            .ok_or_else(|| GDI_FAILED.to_owned());
    }
    if !path.is_empty()
        && let Some(icon) = icon_from_file(path, side)?
    {
        return Ok(Some(icon));
    }
    icon_from_window(window, side)
}

// The logo files of the package's app in the manifest, the one nearest the size wanted at or above it.
fn package_logo(folder: &str, app_id: &str, side: i32) -> Result<Option<Image>, String> {
    let Some(document) = read_manifest(folder)? else { return Ok(None) };
    for logo in manifest_logos(&document, app_id) {
        let relative = logo.replace('/', "\\");
        if has_invalid_path_chars(&relative) {
            return Err(ILLEGAL_PATH.to_owned());
        }
        if relative.contains("..") || is_path_rooted(&relative) {
            continue;
        }
        let full = combine(folder, &relative);
        let (dir, stem) = (directory_of(&full), file_stem(&full).to_owned());
        if !std::path::Path::new(&dir).is_dir() {
            continue;
        }
        let mut best: Option<Image> = None;
        let mut best_score = i32::MAX;
        for name in find(&dir, &format!("{stem}*.png"), false)? {
            let units: Vec<u16> = name.encode_utf16().collect();
            let rest = String::from_utf16_lossy(units.get(stem.encode_utf16().count()..).unwrap_or(&[]));
            if !rest.is_empty() && !rest.starts_with(['.', '_']) {
                continue;
            }
            let Some(candidate) = Image::from_file(&combine(&dir, &name)) else { continue };
            let score = logo_score(candidate.width(), side, &name);
            if score < best_score {
                best = Some(candidate);
                best_score = score;
            }
        }
        if best.is_some() {
            return Ok(best);
        }
    }
    Ok(None)
}

fn icon_from_file(path: &str, side: i32) -> Result<Option<String>, String> {
    let file = wide(path);
    let mut icons: [HICON; 1] = [std::ptr::null_mut()];
    let mut ids = [0u32; 1];
    // SAFETY: the arrays hold as many as asked for; the icon is destroyed here.
    unsafe {
        let got =
            PrivateExtractIconsW(file.as_ptr(), 0, side, side, icons.as_mut_ptr(), ids.as_mut_ptr(), 1, 0);
        if got == 0 || got == 0xFFFF_FFFF || icons[0].is_null() {
            return Ok(None);
        }
        let png = png_of_icon(icons[0], side);
        DestroyIcon(icons[0]);
        png.map(Some)
    }
}

fn icon_from_window(window: Hwnd, side: i32) -> Result<Option<String>, String> {
    let ask = |which: usize| -> usize {
        let mut icon = 0usize;
        // SAFETY: the answer is written to a local; a hung window is not waited for.
        let answered = unsafe { SendMessageTimeoutW(hwnd(window), 0x7F, which, 0, 2, 150, &mut icon) };
        if answered == 0 { 0 } else { icon }
    };
    // ICON_BIG, then the class's, then ICON_SMALL2
    let mut icon = ask(1);
    if icon == 0 {
        // SAFETY: a plain query.
        icon = unsafe { GetClassLongPtrW(hwnd(window), -14) };
    }
    if icon == 0 {
        icon = ask(2);
    }
    if icon == 0 { Ok(None) } else { png_of_icon(icon as HICON, side).map(Some) }
}

// The icon is copied, so the handle stays whoever's it was.
fn png_of_icon(icon: HICON, side: i32) -> Result<String, String> {
    let image = Image::from_icon(icon).ok_or_else(|| GDI_FAILED.to_owned())?;
    png_on_square(&image, side).map(|png| base64_encode(&png)).ok_or_else(|| GDI_FAILED.to_owned())
}
