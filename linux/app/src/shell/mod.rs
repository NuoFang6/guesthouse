//! The pieces around the window: the tray, notifications, starting at login, what the app remembers,
//! and its own icons. None of them draws anything.

pub mod login;
pub mod notify;
pub mod prefs;
pub mod sleep;
pub mod tray;

use std::fs;
use std::io;
use std::path::Path;

/// The icon a tray shows, which nothing may have installed yet: written where the tray is told to
/// look (`Tray::start`), as the GTK app writes its own.
const TRAY_ICON: (&str, &[u8]) = (
    "hicolor/symbolic/apps/io.github.xnixy.Guesthouse-symbolic.svg",
    include_bytes!("../../data/icons/hicolor/symbolic/apps/io.github.xnixy.Guesthouse-symbolic.svg"),
);

/// Writes the app's own icons into `folder`.
pub fn write_icons(folder: &Path) -> io::Result<()> {
    let (name, data) = TRAY_ICON;
    let path = folder.join(name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, data)
}

/// Opens a web page or file in the desktop's own program for it. Nothing waits for it.
pub fn open_in_desktop(what: &str) -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    let mut child = std::process::Command::new("xdg-open")
        .arg(what)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[cfg(test)]
mod tests {
    /// KDE recolours an icon only through this style and class, and the GTK based trays recolour any
    /// `-symbolic` file whatever it says, so the one file needs both.
    #[test]
    fn the_tray_icon_takes_the_panels_colour() {
        let svg = std::str::from_utf8(super::TRAY_ICON.1).unwrap();
        assert!(svg.contains(r#"id="current-color-scheme""#));
        assert_eq!(
            svg.matches("<path").count(),
            svg.matches(r#"class="ColorScheme-Text" fill="currentColor""#).count()
        );
    }
}
