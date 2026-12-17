//! Plugin API v1: manifest validation, package review, consent, per-machine records and link messages.
//! Each host owns endpoint discovery, process management, framing and resource transfer.

pub mod archive;
mod capability;
mod consent;
mod failure;
mod folder;
pub mod link;
mod manifest;
mod parts;
mod record;
mod setting;
mod shape;
mod shelf;

pub use capability::Capability;
pub use consent::{and_list, permission_sentences, sentences};
pub use failure::{Failure, Result};
pub use folder::{FOLDER_BYTES_MOST, FOLDER_FILES_MOST, copy_folder, folder_sha256};
pub use manifest::{API_VERSION, EXTERNAL, MANIFEST_FILE, Manifest, Run};
pub use parts::{
    GUESTHOUSE_GUEST_PORTS, GuestPort, PORT_NAME_LONGEST, PORTS_MOST, PortKind, SERIAL_PORT_PREFIX,
    USB_MATCHES_MOST, UsbMatch,
};
pub use record::{APP_FILE, Agreed, AppPlugins, AskAgain, MACHINE_FILE, MachinePlugins, settings_now};
pub use setting::{
    CHOICES_MOST, KEY_LONGEST, SETTINGS_MOST, Scope, Setting, SettingKind, SettingValue, TEXT_LONGEST,
    TEXT_USUAL_LONGEST,
};
pub use shape::{DESCRIPTION_LONGEST, ID_LONGEST, NAME_LONGEST, PATH_LONGEST, Version};
pub use shelf::{Entry, Listing, Source, install, list, read_plugin, remove};
