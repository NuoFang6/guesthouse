// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Control of the one viewer per VM. Only the viewer owns input and rmframes.
use std::collections::BTreeMap;
use std::io::{self, BufRead, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixDatagram;
use std::path::Path;

pub const CONTROL: &str = "apps.ctl";
pub const PINS: &str = "apps-dock.json";
pub use crate::environment::OPEN_APP as INITIAL;
pub const MAX_PINS: usize = 64;
/// The longest record of all, a list of programs.
const MOST_LEFT: usize = 4 << 20;
const MAX_PIN_BYTES: u64 = 256 * 1024;

// The serial helper always terminates a record, including the last one before a disconnect.
pub fn record(reader: &mut impl BufRead, max: usize) -> io::Result<String> {
    let mut bytes = guesthouse_basics::capped_line::read_capped_bytes(reader, max)?
        .ok_or(io::ErrorKind::UnexpectedEof)?;
    if bytes.pop() != Some(b'\n') {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    String::from_utf8(bytes).map_err(|_| io::ErrorKind::InvalidData.into())
}

/// Reads up to the helper's "ready". A viewer that crashed leaves the rest of its session before it:
/// whole records, "stopped", and pieces of one, not always UTF-8. Only its own end stops this, so
/// the caller sets a limit on the time.
pub fn wait_ready(reader: &mut impl BufRead) -> io::Result<()> {
    loop {
        let line = guesthouse_basics::capped_line::read_capped_bytes(reader, MOST_LEFT)?
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        // A piece without an end stands right before it. No other record ends like this.
        if line.ends_with(b"ready\n") {
            return Ok(());
        }
    }
}

fn separator(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

// Characters that draw nothing. Joiners and variation selectors stay inside a name: Persian,
// Indic scripts and emoji need them.
fn blank(c: char) -> bool {
    matches!(
        c,
        '\u{00ad}' | '\u{034f}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}'
            | '\u{200b}' | '\u{2060}'..='\u{2065}' | '\u{206a}'..='\u{206f}' | '\u{2800}' | '\u{3164}'
            | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffc}' | '\u{1d173}'..='\u{1d17a}'
    )
}

fn joiner(c: char) -> bool {
    matches!(c, '\u{200c}' | '\u{200d}' | '\u{fe00}'..='\u{fe0f}' | '\u{e0000}'..='\u{e0fff}')
}

/// One line for a title bar, a menu or a list. Empty when nothing of it would be seen.
pub fn label(text: &str) -> String {
    let line: String =
        text.chars().filter(|c| !blank(*c)).take(256).map(|c| if separator(c) { ' ' } else { c }).collect();
    if line.chars().all(|c| c.is_whitespace() || joiner(c)) {
        return String::new();
    }
    line.trim().to_owned()
}

/// A Windows packaged (Store) program id: `aumid:` + `<PackageName>_<PublisherId>!<AppId>`.
/// Accepts only the ASCII characters and bounds Windows allows; never a path, argument or URL.
pub fn packaged_id(id: &str) -> bool {
    guesthouse_basics::aumid::is_packaged_id(id)
}

fn shortcut_menu_id(id: &str) -> bool {
    id.len() <= 2048
        && !id.contains("..")
        && !id.contains(['\\', ':', '"', '<', '>', '|', '*', '?'])
        && !id.chars().any(separator)
        && id.split('/').count() <= 6
        && id.split('/').all(|part| !part.trim().is_empty() && part != ".")
}

// Keep the helper's exact shortcut ID or packaged AUMID. Shortening it could select a different program.
pub fn menu_id(id: &str) -> bool {
    packaged_id(id) || shortcut_menu_id(id)
}

pub fn program_key(key: &str) -> bool {
    matches!(key, "notepad.exe" | "calc.exe" | "explorer.exe")
        || key.strip_prefix("menu:").is_some_and(menu_id)
}

/// First Windows package that retries a failed contiguous Kosmodrom allocation
/// with the smaller value table. Older guests can still run Osmose.
pub fn graphics_advice(installed: &str) -> Option<String> {
    let version = crate::driver_version::normalize_reported(installed)?;
    guesthouse_update_check::newer("0.3.242", &version).then(|| {
        format!(
            "Windows reports graphics driver {version}. If Notepad opens with a black editing area, \
             check Display for driver 0.3.242 or later."
        )
    })
}

pub fn pins(folder: &Path) -> BTreeMap<String, String> {
    stored_pins(folder).unwrap_or_default().into_iter().take(MAX_PINS).collect()
}

// An edit must preserve the tail of a longer menu saved by an earlier release.
pub fn stored_pins(folder: &Path) -> Option<BTreeMap<String, String>> {
    let file = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(folder.join(PINS));
    let file = match file {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(BTreeMap::new()),
        other => other.ok()?,
    };
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    if file.take(MAX_PIN_BYTES + 1).read_to_end(&mut bytes).ok()? as u64 > MAX_PIN_BYTES {
        return None;
    }
    let mut pins: BTreeMap<String, String> = serde_json::from_slice(&bytes).ok()?;
    pins.retain(|key, name| {
        *name = label(name);
        program_key(key) && !name.is_empty()
    });
    Some(pins)
}

pub fn send(run: &Path, command: &str) -> io::Result<()> {
    let socket = UnixDatagram::unbound()?;
    socket.set_nonblocking(true)?;
    socket.send_to(command.as_bytes(), run.join(CONTROL))?;
    Ok(())
}

/// Only opaque ids travel in application metadata and second-launch messages.
pub fn shortcut_id(value: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(value.as_bytes());
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}

// The catalog has no icons. Keep the last few window replies in the private
// run folder. These are untrusted bytes until the recipient validates them.
// At most 32 fixed file names per machine, independent of the number of apps.
#[derive(serde::Serialize, serde::Deserialize)]
struct WindowIcon {
    app: String,
    exe: String,
    name: String,
    data: String,
}

const ICON_SLOTS: usize = 32;

fn icon_file(run: &Path, slot: usize) -> std::path::PathBuf {
    run.join(format!("osmose-icon-{}.json", slot % ICON_SLOTS))
}

pub fn remember_icon(
    run: &Path,
    slot: usize,
    app: &str,
    exe: &str,
    name: &str,
    data: &str,
) -> io::Result<()> {
    if data.is_empty()
        || data.len() >= 128 * 1024
        || !data.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let icon = WindowIcon {
        app: shortcut_id(&app.to_lowercase()),
        exe: shortcut_id(&exe.to_lowercase()),
        name: shortcut_id(&name.to_lowercase()),
        data: data.to_owned(),
    };
    let mut file = tempfile::NamedTempFile::new_in(run)?;
    serde_json::to_writer(&mut file, &icon)?;
    file.persist(icon_file(run, slot))?;
    Ok(())
}

pub fn recent_icon(run: &Path, target: &str, name: &str) -> Option<Vec<u8>> {
    let exe = target.rsplit(['/', '\\']).next()?.to_lowercase();
    let name = shortcut_id(&name.to_lowercase());
    let by_exe = shortcut_id(&exe);
    let by_app = shortcut_id(&target.to_lowercase());
    (0..ICON_SLOTS)
        .filter_map(|slot| {
            let file = std::fs::File::options()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(icon_file(run, slot))
                .ok()?;
            let meta = file.metadata().ok()?;
            if !meta.is_file() || meta.len() > 132 * 1024 {
                return None;
            }
            let mut bytes = Vec::new();
            file.take(132 * 1024).read_to_end(&mut bytes).ok()?;
            let icon: WindowIcon = serde_json::from_slice(&bytes).ok()?;
            let exact = !target.is_empty() && by_app == icon.app;
            let file = !exe.is_empty() && by_exe == icon.exe;
            if !exact && !file && name != icon.name {
                return None;
            }
            Some(((exact, file, name == icon.name, meta.modified().ok()?), icon.data))
        })
        .max_by_key(|(score, _)| *score)
        .and_then(|(_, data)| guesthouse_basics::text::base64_decode(&data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_windows_records_need_a_complete_utf8_line() {
        assert_eq!(record(&mut &b"ready\n"[..], 5).unwrap(), "ready");
        for bytes in [&b"ready"[..], b"longer\n", b"\xff\n"] {
            assert!(record(&mut &bytes[..], 5).is_err());
        }
    }

    #[test]
    fn app_windows_menu_ids_round_trip_unchanged() {
        assert!(program_key("menu:Werkzeuge/Öffnen"));
        for id in ["", "/Editor", "Editor\0", "a/../b", "C:/Editor", "a\\b", "a//b", &"x".repeat(2049)] {
            assert!(!menu_id(id));
        }
        assert_eq!(label("Привет\u{202e}世界\n"), "Привет 世界");
        assert_eq!(label(&"🙂".repeat(300)).chars().count(), 256);
    }

    #[test]
    fn app_windows_packaged_ids_allow_only_windows_aumid_form() {
        for id in [
            "aumid:Contoso.Editor_8wekyb3d8bbwe!App",
            "aumid:Contoso..Editor_8wekyb3d8bbwe!App",
            "aumid:Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
            "aumid:5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App",
            "aumid:windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel",
            "aumid:My-App.1_0123456789abc!App1.Main2",
        ] {
            assert!(packaged_id(id), "{id}");
            assert!(menu_id(id), "{id}");
            assert!(program_key(&format!("menu:{id}")), "{id}");
            assert!(!program_key(id), "bare aumid without menu: prefix must be refused: {id}");
        }
        for bad in [
            "aumid:",
            "AUMID:Contoso.Editor_8wekyb3d8bbwe!App",
            "Tools/aumid:Contoso.Editor_8wekyb3d8bbwe!App",
            "aumid:NUL_8wekyb3d8bbwe!App",
            "aumid:Contoso.NUL_8wekyb3d8bbwe!App",
            "aumid:Contoso.Editor_8wekyb3d8bbwe!A.123",
            "aumid:Contoso.Editor_8wekyb3d8bbwe!App_1",
            "aumid:Contoso.Editor_8wekyb3d8bbwe!App-1",
            "aumid:Contoso.Editor_8wekyb3d8bbwe!NUL",
            "aumid:Contoso.Editor_8wekyb3d8bbwe!App /c calc",
            "aumid:Contoso.Editor_8wekyb3d8bbwe!App\\evil",
            "aumid:Contoso.Editor_8wekyb3d8bbwe!App/evil",
            "aumid:Contoso.Editor_8wekyb3d8bbwe!App:extra",
            "aumid:http://evil.example_8wekyb3d8bbwe!App",
            "aumid:C:\\Windows\\cmd.exe",
        ] {
            assert!(!packaged_id(bad), "{bad}");
            assert!(!menu_id(bad), "{bad}");
            assert!(!program_key(&format!("menu:{bad}")), "{bad}");
        }
    }

    #[test]
    fn app_windows_labels_are_never_only_invisible_characters() {
        for text in
            ["\u{200b}", "\u{2060}\u{feff}\u{00ad}", "\u{2800}\u{3164} \u{a0}", "\u{200d}\u{fe0f}\u{200c}"]
        {
            assert_eq!(label(text), "", "{text:?}");
        }
        assert_eq!(label("Note\u{200b}pad\u{feff}"), "Notepad");
        assert_eq!(label(&format!("{}Editor", "\u{200b}".repeat(300))), "Editor");
        // A Persian word with its zero-width non-joiner and a family emoji keep their joiners.
        for text in ["می\u{200c}خواهم", "👩\u{200d}👩\u{200d}👧", "❤\u{fe0f}"] {
            assert_eq!(label(text), text);
        }
    }

    #[test]
    fn app_windows_dock_has_a_file_and_item_budget() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join(PINS);
        let entries: BTreeMap<_, _> = (0..100).map(|i| (format!("menu:{i}"), "Editor")).collect();
        std::fs::write(&file, serde_json::to_vec(&entries).unwrap()).unwrap();
        assert_eq!(pins(temp.path()).len(), MAX_PINS);
        assert_eq!(stored_pins(temp.path()).unwrap().len(), 100);
        std::fs::write(&file, format!(r#"{{"calc.exe":"{}"}}"#, "x".repeat(MAX_PIN_BYTES as usize))).unwrap();
        assert!(pins(temp.path()).is_empty());
    }

    #[test]
    fn app_windows_pins_keep_program_keys_and_single_line_names() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join(PINS);
        std::fs::write(
            &file,
            r#"{"menu:Werkzeuge/Öffnen":"Öffnen\nHeute","menu:aumid:Contoso.Editor_8wekyb3d8bbwe!App":"Contoso Editor","menu:aumid:bad":"Bad","desktop":"Screen"}"#,
        )
        .unwrap();
        assert_eq!(
            pins(temp.path()),
            BTreeMap::from([
                ("menu:Werkzeuge/Öffnen".into(), "Öffnen Heute".into()),
                ("menu:aumid:Contoso.Editor_8wekyb3d8bbwe!App".into(), "Contoso Editor".into()),
            ])
        );
    }
    #[test]
    fn app_windows_icon_slots_are_bounded_and_prefer_executable_over_display_name() {
        let tmp = tempfile::tempdir().unwrap();
        let run = tmp.path();
        remember_icon(run, 0, r"C:\Apps\Editor.exe", "Editor.exe", "Editor", "YQ==").unwrap();
        remember_icon(run, 1, "", "other.exe", "Editor", "Yg==").unwrap();
        assert_eq!(recent_icon(run, r"C:\Apps\EDITOR.EXE", "Editor").unwrap(), b"a");
        remember_icon(run, ICON_SLOTS, "", "Another.exe", "Other", "Yw==").unwrap();
        assert_eq!(recent_icon(run, "editor.exe", "Editor").unwrap(), b"b");
        assert_eq!(recent_icon(run, "missing.exe", "Unknown"), None);
        assert_eq!(std::fs::read_dir(run).unwrap().count(), 2);
        remember_icon(run, 2, r"C:\A\Editor.exe", "Editor.exe", "Editor", "ZA==").unwrap();
        remember_icon(run, 3, r"C:\B\Editor.exe", "Editor.exe", "Editor", "ZQ==").unwrap();
        assert_eq!(recent_icon(run, r"C:\A\EDITOR.EXE", "Editor").unwrap(), b"d");
        assert!(remember_icon(run, 2, "", "x", "y", "abc\n").is_err());
        assert!(remember_icon(run, 2, "", "x", "y", &"A".repeat(128 * 1024)).is_err());
        // Packaged apps match by exact case-insensitive AUMID without colliding on ApplicationFrameHost.exe.
        remember_icon(
            run,
            4,
            "aumid:Contoso.Editor_8wekyb3d8bbwe!App",
            "ApplicationFrameHost.exe",
            "Contoso Editor",
            "Zg==",
        )
        .unwrap();
        assert_eq!(recent_icon(run, "aumid:CONTOSO.EDITOR_8WEKYB3D8BBWE!APP", "Unseen App").unwrap(), b"f");
        assert_eq!(recent_icon(run, "aumid:Other.App_8wekyb3d8bbwe!App", "Unseen App"), None);
    }
}
