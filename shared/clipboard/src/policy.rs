// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Mac viewer settings. Sharing starts off. A missing mode means automatic offers under
//! focus once sharing is enabled. A malformed setting disables sharing.

use crate::wire::{DRAG, DROP, FILES, PNG, RICH};
use serde::Deserialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToGuest {
    Off,
    Command,
    #[default]
    Automatic,
}

impl ToGuest {
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Command => "command",
            Self::Automatic => "automatic",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Policy {
    pub clipboard: bool,
    pub clipboard_to_guest: ToGuest,
    pub clipboard_to_mac: bool,
    pub clipboard_plain_text: bool,
    pub clipboard_files_to_guest: bool,
    pub clipboard_files_to_mac: bool,
    pub clipboard_drag_to_guest: bool,
    pub clipboard_drag_to_mac: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            clipboard: false,
            clipboard_to_guest: ToGuest::default(),
            clipboard_to_mac: true,
            clipboard_plain_text: false,
            clipboard_files_to_guest: true,
            clipboard_files_to_mac: true,
            clipboard_drag_to_guest: true,
            clipboard_drag_to_mac: true,
        }
    }
}

impl Policy {
    pub fn sends(self, kind: &str) -> bool {
        self.clipboard
            && self.clipboard_to_guest != ToGuest::Off
            && match kind {
                "text" => true,
                RICH | PNG => !self.clipboard_plain_text,
                FILES => !self.clipboard_plain_text && self.clipboard_files_to_guest,
                DROP => !self.clipboard_plain_text && self.clipboard_drag_to_guest,
                _ => false,
            }
    }

    pub fn receives(self, kind: &str) -> bool {
        self.clipboard
            && self.clipboard_to_mac
            && match kind {
                // Rich items include a text fallback. The receiver discards formatting in text mode.
                "text" | RICH => true,
                PNG => !self.clipboard_plain_text,
                FILES => !self.clipboard_plain_text && self.clipboard_files_to_mac,
                DRAG => !self.clipboard_plain_text && self.clipboard_drag_to_mac,
                _ => false,
            }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    Clipboard,
    ToMac,
    PlainText,
    FilesToGuest,
    FilesToMac,
    DragToGuest,
    DragToMac,
}

impl Switch {
    pub const ALL: [Self; 7] = [
        Self::Clipboard,
        Self::ToMac,
        Self::PlainText,
        Self::FilesToGuest,
        Self::FilesToMac,
        Self::DragToGuest,
        Self::DragToMac,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Clipboard => "clipboard",
            Self::ToMac => "clipboard_to_mac",
            Self::PlainText => "clipboard_plain_text",
            Self::FilesToGuest => "clipboard_files_to_guest",
            Self::FilesToMac => "clipboard_files_to_mac",
            Self::DragToGuest => "clipboard_drag_to_guest",
            Self::DragToMac => "clipboard_drag_to_mac",
        }
    }

    pub fn on(self, p: Policy) -> bool {
        match self {
            Self::Clipboard => p.clipboard,
            Self::ToMac => p.clipboard_to_mac,
            Self::PlainText => p.clipboard_plain_text,
            Self::FilesToGuest => p.clipboard_files_to_guest,
            Self::FilesToMac => p.clipboard_files_to_mac,
            Self::DragToGuest => p.clipboard_drag_to_guest,
            Self::DragToMac => p.clipboard_drag_to_mac,
        }
    }
}

#[test]
fn directions_formats_and_drags_have_separate_gates() {
    let mut p: Policy = serde_json::from_str(r#"{"clipboard":true}"#).unwrap();
    assert_eq!(p.clipboard_to_guest, ToGuest::Automatic);
    assert_eq!(Policy::default().clipboard_to_guest, ToGuest::Automatic);
    assert!(p.sends(FILES) && p.receives(FILES) && p.sends(DROP) && p.receives(DRAG));
    p.clipboard_files_to_mac = false;
    p.clipboard_drag_to_guest = false;
    assert!(p.sends(FILES) && !p.receives(FILES) && !p.sends(DROP) && p.receives(DRAG));
    p.clipboard_plain_text = true;
    assert!(p.sends("text") && p.receives(RICH));
    assert!(!p.sends(RICH) && !p.sends(FILES) && !p.receives(DRAG) && !p.receives(PNG));
    p.clipboard_plain_text = false;
    p.clipboard_to_guest = ToGuest::Off;
    assert!(p.receives("text") && !p.sends("text") && !p.sends(FILES));
    p.clipboard_to_guest = ToGuest::Automatic;
    p.clipboard_to_mac = false;
    assert!(p.sends("text") && !p.receives("text") && !p.receives(DRAG));
    p.clipboard = false;
    assert!(!p.sends("text"));
}
