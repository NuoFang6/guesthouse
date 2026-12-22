//! Plugins: programs anyone can write that work beside a machine, each in a process of its own. A
//! plugin is a folder with a `plugin.toml`, and may hold a program for this PC and a payload for a
//! Windows guest. It asks for capabilities, which the user grants per machine, and Guesthouse does what
//! they allow on its behalf. A plugin never runs inside Guesthouse, never shares its jails, and never
//! reaches the guest agent, QEMU's monitor or a machine's own files.
//!
//! `manifest` reads and checks a `plugin.toml`, with its ports, USB devices and settings rows in
//! `parts` and `setting`, and its Windows payload in `guest`. `capability` lists what a plugin may ask
//! for, and `consent` says it to the user. `record` keeps what a machine agreed to and each setting's
//! value, and [`link`] has the messages between a plugin's program and Guesthouse. `shelf` finds the
//! plugins in the app's folder and the user's, and adds one from a folder, and `folder` takes the
//! SHA-256 a machine keeps of a plugin's files.
//!
//! What stays with a host: where the plugin folders are, starting and watching a plugin's program, its
//! socket, its guest ports, and installing its payload, though the names a payload has in a Windows
//! guest are `guest`'s, as a plugin's own programs there find their folders by them. Only the Linux host runs plugins today, so the
//! crate has no module per host.

pub mod archive;
mod capability;
mod consent;
mod failure;
mod folder;
mod guest;
pub mod link;
mod manifest;
mod parts;
mod record;
mod setting;
mod shape;
mod shelf;
pub mod usb;

pub use capability::Capability;
pub use consent::{and_list, permission_sentences, sentences};
pub use failure::{Failure, Result};
pub use folder::{FOLDER_BYTES_MOST, FOLDER_FILES_MOST, copy_folder, folder_sha256, publisher_digest};
pub use guest::{
    ARG_LONGEST, ARGS_MOST, Account, FILES_MOST, GUEST_FOLDER, GUEST_KEY_FILE, GUEST_STATE_FOLDER, Guest,
    PAYLOAD_FOLDER, RUN_ONCE_MOST, RunOnce, Windows, guest_name, payload_file,
};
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
