//! Windows 11 editions accepted by the Linux host installer and their KMS setup keys.

/// Default Windows 11 edition name when selecting the answer file target.
pub const WINDOWS_EDITION: &str = "Windows 11 Pro";

/// Supported Windows 11 editions in selection order with Microsoft's public setup keys.
/// The key selects the edition during unattended install without activating Windows.
pub const WINDOWS_EDITIONS: [(&str, &str); 2] = [
    (WINDOWS_EDITION, "W269N-WFGWX-YVC9B-4J6C9-T83GX"),
    ("Windows 11 Pro N", "MH37W-N47XK-V7XM9-C7227-GCQG9"),
];

/// Returns the setup key matching `edition`, if supported.
pub fn edition_key(edition: &str) -> Option<&'static str> {
    WINDOWS_EDITIONS.iter().find(|(name, _)| same_edition(edition, name)).map(|(_, key)| *key)
}

/// Checks whether a WIM image name matches `name`.
pub fn same_edition(image: &str, name: &str) -> bool {
    image == name
}
