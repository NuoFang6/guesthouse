//! What the guest runs on: the Mac's chip by the name Kosmodrom's device page has, the guest system,
//! its processors and memory, and the driver package.

use super::model::System;
use crate::monitor::gpu;

#[cfg(windows)]
#[path = "system_windows.rs"]
mod platform_windows;

/// First Windows 11 build number; `ProductName` in the registry still says "Windows 10".
#[cfg(any(windows, test))]
const WINDOWS_11_FIRST_BUILD: u32 = 22_000;
#[cfg(target_os = "linux")]
const OS_RELEASE_CAP: usize = 64 * 1024;
#[cfg(target_os = "linux")]
const PROC_STAT_CAP: usize = 256 * 1024;
#[cfg(target_os = "linux")]
const PROC_MEMINFO_CAP: usize = 64 * 1024;

/// Drops control characters and surrounding whitespace from untrusted system strings.
pub(crate) fn clean_text(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_owned()
}

/// The guest name from `/etc/os-release` (`PRETTY_NAME`), falling back to "Linux".
#[cfg(any(target_os = "linux", test))]
pub(crate) fn linux_guest_name(os_release: &str) -> String {
    let pretty = os_release.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("PRETTY_NAME=")?;
        let unquoted = rest
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| rest.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(rest);
        let clean = clean_text(unquoted);
        (!clean.is_empty()).then_some(clean)
    });
    pretty.unwrap_or_else(|| "Linux".to_owned())
}

/// The Windows name from the registry's `ProductName`, `DisplayVersion` and `CurrentBuild`.
/// Windows 11 still says "Windows 10" in `ProductName`; builds from 22000 upward are Windows 11.
#[cfg(any(windows, test))]
pub(crate) fn windows_guest_name(
    product: Option<&str>,
    display: Option<&str>,
    build: Option<&str>,
) -> String {
    let build_number: Option<u32> = build.and_then(|text| clean_text(text).parse().ok());
    let mut name =
        product.map(clean_text).filter(|text| !text.is_empty()).unwrap_or_else(|| "Windows".to_owned());
    if build_number.is_some_and(|number| number >= WINDOWS_11_FIRST_BUILD) && name.starts_with("Windows 10") {
        name.replace_range(..10, "Windows 11");
    }
    if let Some(version) = display.map(clean_text).filter(|text| !text.is_empty()) {
        name = format!("{name} {version}");
    }
    name
}

/// Extracts the Kosmodrom driver version from Windows' `driver_summary()` only when the
/// Kosmodrom adapter (`ruxnwddm`) is ready and reports a driver version.
#[cfg(any(windows, test))]
pub(crate) fn windows_driver_version(summary: (Option<String>, String, bool)) -> Option<String> {
    let (raw, _state, ready) = summary;
    if !ready {
        return None;
    }
    let raw = raw?;
    let (service, version) = raw.trim().split_once(char::is_whitespace)?;
    if !service.eq_ignore_ascii_case("ruxnwddm") {
        return None;
    }
    let version = clean_text(version);
    if version.is_empty() || !version.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    super::format::bare_driver_version(&version)
}

#[cfg(target_os = "linux")]
fn read_capped_string(path: &str, cap: usize) -> Option<String> {
    use std::fs::File;
    use std::io::Read;

    let file = File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(cap as u64).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Looks once; it may take a moment, so off the window's thread.
pub fn look() -> System {
    let (chip, chip_missing) = match gpu::read_chip() {
        Ok(name) => (Some(name), None),
        Err(why) => (None, Some(why.to_owned())),
    };

    #[cfg(target_os = "linux")]
    let (guest, processors, memory_bytes, driver) = {
        let os_release = read_capped_string("/etc/os-release", OS_RELEASE_CAP).unwrap_or_default();
        let guest = linux_guest_name(&os_release);
        let processors = read_capped_string("/proc/stat", PROC_STAT_CAP)
            .as_deref()
            .and_then(crate::monitor::linux::stat_cpu)
            .map(|(_, _, count)| count)
            .filter(|&count| count > 0);
        let memory_bytes = read_capped_string("/proc/meminfo", PROC_MEMINFO_CAP)
            .as_deref()
            .and_then(|mem| crate::monitor::linux::kilobytes(mem, "MemTotal"))
            .filter(|&bytes| bytes > 0);
        let seen = crate::guest::look();
        let driver = (seen.kosmodrom == crate::guest::Kosmodrom::Up)
            .then_some(seen.version)
            .flatten()
            .map(|v| clean_text(&v))
            .filter(|v| !v.is_empty());
        (guest, processors, memory_bytes, driver)
    };

    #[cfg(windows)]
    let (guest, processors, memory_bytes, driver) = {
        let guest = platform_windows::guest_name();
        let processors = platform_windows::processors();
        let memory_bytes = platform_windows::memory_bytes();
        let driver = windows_driver_version(crate::windows::driver_summary());
        (guest, processors, memory_bytes, driver)
    };

    #[cfg(not(any(target_os = "linux", windows)))]
    let (guest, processors, memory_bytes, driver) = (std::env::consts::OS.to_owned(), None, None, None);

    System { chip, chip_missing, guest, processors, memory_bytes, driver }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_name_follows_build_number() {
        assert_eq!(
            windows_guest_name(Some("Windows 10 Pro"), Some("24H2"), Some("26100")),
            "Windows 11 Pro 24H2"
        );
        assert_eq!(windows_guest_name(Some("Windows 10 Pro"), None, Some("22000")), "Windows 11 Pro");
        assert_eq!(
            windows_guest_name(Some("Windows 10 Pro"), Some("22H2"), Some("21999")),
            "Windows 10 Pro 22H2"
        );
        assert_eq!(windows_guest_name(Some("Windows 10 Home"), None, Some("19045")), "Windows 10 Home");
        assert_eq!(
            windows_guest_name(Some("Windows 11 Enterprise"), Some("24H2"), Some("26100")),
            "Windows 11 Enterprise 24H2"
        );
        assert_eq!(windows_guest_name(None, None, None), "Windows");
        assert_eq!(
            windows_guest_name(Some("Windows 10\x07 Pro\n"), Some(" 24H2\r"), Some("26100")),
            "Windows 11 Pro 24H2"
        );
    }

    #[test]
    fn linux_guest_name_reads_pretty_name() {
        let fedora = "NAME=\"Fedora Linux\"\nPRETTY_NAME=\"Fedora Linux 45\"\nID=fedora\n";
        assert_eq!(linux_guest_name(fedora), "Fedora Linux 45");
        assert_eq!(linux_guest_name("PRETTY_NAME='Debian GNU/Linux 13'\n"), "Debian GNU/Linux 13");
        assert_eq!(linux_guest_name("PRETTY_NAME=Arch\x07 Linux\n"), "Arch Linux");
        assert_eq!(linux_guest_name("NAME=Other\n"), "Linux");
        assert_eq!(linux_guest_name("PRETTY_NAME=\"\"\n"), "Linux");
    }

    #[test]
    fn windows_driver_version_requires_ready_kosmodrom_adapter_with_version() {
        assert_eq!(
            windows_driver_version((Some("ruxnwddm 0.4.4.0".into()), "Ready".into(), true)).as_deref(),
            Some("0.4.4")
        );
        assert_eq!(
            windows_driver_version((Some("RUXNWDDM 0.4.4.1".into()), "Ready".into(), true)).as_deref(),
            Some("0.4.4.1")
        );
        // Ready without a version (service name alone) yields None.
        assert_eq!(windows_driver_version((Some("ruxnwddm".into()), "Ready".into(), true)), None);
        assert_eq!(windows_driver_version((Some("ruxnwddm   ".into()), "Ready".into(), true)), None);
        // Non-Kosmodrom adapter or not-ready state yields None.
        assert_eq!(
            windows_driver_version((
                Some("BasicDisplay 10.0.26100.1".into()),
                "Kosmodrom driver inactive".into(),
                false,
            )),
            None
        );
        assert_eq!(
            windows_driver_version((Some("ruxnwddm 0.4.4.0".into()), "Device error 43".into(), false)),
            None
        );
        assert_eq!(
            windows_driver_version((Some("BasicDisplay 10.0.26100.1".into()), "Ready".into(), true)),
            None
        );
        assert_eq!(windows_driver_version((None, "No Kosmodrom adapter found".into(), false)), None);
    }
}
