//! Per-machine overwriting guest screen thumbnail helpers.

use std::path::{Path, PathBuf};

#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
#[cfg(windows)]
use windows::core::{HSTRING, PCWSTR, w};

/// Sanitizes a machine name to match viewer log and state filenames.
pub fn safe_machine_name(name: &str) -> String {
    name.chars().map(|c| if c.is_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

/// Returns `%LOCALAPPDATA%\Guesthouse\previews\<safe-name>.jpg` under `base_folder`.
pub fn preview_path(base_folder: &Path, name: &str) -> PathBuf {
    base_folder.join("previews").join(format!("{}.jpg", safe_machine_name(name)))
}

/// Atomically writes `jpeg_bytes` over any previous preview for `name`.
pub fn write_atomic(base_folder: &Path, name: &str, jpeg_bytes: &[u8]) -> std::io::Result<PathBuf> {
    let dest = preview_path(base_folder, name);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // A window and a snapshot of the same machine may both be at it.
    let tmp = dest.with_extension(format!("jpg.{}.tmp", std::process::id()));
    std::fs::write(&tmp, jpeg_bytes)?;
    if std::fs::rename(&tmp, &dest).is_err() {
        let _ = std::fs::remove_file(&dest);
        std::fs::rename(&tmp, &dest)?;
    }
    Ok(dest)
}

/// Returns true if a live `GuesthouseGuestScreen` viewer window for `name` is already open.
#[cfg(windows)]
pub fn live_viewer_window_open(name: &str) -> bool {
    let title = HSTRING::from(name);
    // SAFETY: queries whether a top-level window of our registered class & title exists.
    let hwnd = unsafe { FindWindowW(w!("GuesthouseGuestScreen"), PCWSTR(title.as_ptr())) };
    hwnd.is_ok_and(|h| !h.0.is_null())
}

#[cfg(not(windows))]
pub fn live_viewer_window_open(_name: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::{preview_path, write_atomic};

    #[test]
    fn overwrites_single_file_without_tmp_clutter() {
        let dir = std::env::temp_dir().join(format!("gh-preview-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let p1 = write_atomic(&dir, "win 11", b"first").unwrap();
        let p2 = write_atomic(&dir, "win 11", b"second-frame").unwrap();
        assert_eq!(p1, preview_path(&dir, "win 11"));
        assert_eq!(p1, p2);
        assert_eq!(std::fs::read(&p2).unwrap(), b"second-frame");

        let entries: Vec<_> = std::fs::read_dir(p2.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["win_11.jpg"]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
