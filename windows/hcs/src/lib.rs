//! A Windows host's half of Guesthouse: Windows' Host Compute System, which runs a VM with only the
//! Virtual Machine Platform feature on, so Windows 11 Home can run one too. Hyper-V and its tools
//! are never needed.
//!
//! `schema` is the machine document and the other documents HCS and its network take, as types, and
//! it builds on every system so its tests run anywhere, as does the rule for which adapters are
//! physical in `adapters`. The rest is Windows only:
//!
//! - `system`: computecore.dll, which creates, starts, changes and stops a machine.
//! - `control`: a running machine asked by the trait every host asks its own through.
//! - `native_control`: the same for one on Guesthouse's own VMM.
//! - `network`: computenetwork.dll, the network a machine's card is plugged into.
//! - `switch_port`: vmsif.dll, a card on such a network for a machine that HCS doesn't run.
//! - `adapters`: the host's network adapters, and which of them a machine can be bridged onto.
//! - `services`: whether a Windows service is installed and running, and in which process.
//! - `signed_in`: who is signed in at the console, for what a service starts for them.
//! - `disk`: virtdisk.dll, which makes, attaches and detaches a VHDX or an ISO, and the volumes on them.
//! - `gpu`: the host's cards that can be shared with a guest, and their drivers' folders.
//! - `drivers`: the copy of a card's driver a guest needs, put on its disk while the machine is off.
//! - `guest_volume`: a guest's volume while its disk is attached to the host, the only way anything
//!   on it is read, written or removed, which follows no links.
//! - `hvsock`: Hyper-V sockets, which reach a guest with no network. Its IDs build everywhere.
//! - `worker`: the account a machine's worker process runs as. It builds everywhere.
//! - `neighbours`: which network card answers at an address. How a card is written builds everywhere.
//! - `host`: whether this process is elevated, which HCS needs, and Ctrl+C.
//! - `handles`: what this process has open, put into another one, and memory that two share.
//! - `job`: processes that end when this one does.
//! - `process`: a program started in such a job, with no handle of this process that isn't meant for it.
//! - `whp`: whether this PC can run Guesthouse's own VMM, which has no use for HCS.
//! - `partitions`: a host drive's GPT, and its partitions opened and locked for a guest's disk.
//! - `host_drive`: what one of the host's drives says that it is, and its offline switch.
//! - `iscsi`: Windows' own iSCSI initiator, which makes Guesthouse's target's disk one Windows has.
//! - `dns_sd`: announcing a service through Windows' own mDNS responder. What to do after each of
//!   its answers builds everywhere.
//!
//! The JSON shapes, the order a machine gets its GPU in, and where a guest looks for its host's
//! driver were first worked out in App Sandbox, as `THIRD-PARTY.md` says.

// Anything on a guest's disk goes through `guest_volume`. Tests make their own folders.
#![cfg_attr(test, allow(clippy::disallowed_methods))]

pub mod adapters;
pub mod dns_sd;
pub mod hvsock;
pub mod neighbours;
pub mod schema;

#[cfg(windows)]
pub mod control;
#[cfg(windows)]
pub mod disk;
#[cfg(windows)]
pub mod driver_files;
#[cfg(windows)]
pub mod drivers;
#[cfg(windows)]
mod error;
#[cfg(windows)]
pub mod gpu;
#[cfg(windows)]
pub mod guest_volume;
#[cfg(windows)]
pub mod handles;
#[cfg(windows)]
pub mod host;
#[cfg(windows)]
pub mod host_drive;
#[cfg(windows)]
pub mod iscsi;
#[cfg(windows)]
pub mod job;
#[cfg(windows)]
pub mod named_pipe;
#[cfg(windows)]
pub mod native_control;
#[cfg(windows)]
pub mod network;
#[cfg(windows)]
pub mod partitions;
#[cfg(windows)]
pub mod process;
#[cfg(windows)]
pub mod serial;
#[cfg(windows)]
pub mod services;
#[cfg(windows)]
pub mod signed_in;
#[cfg(windows)]
pub mod switch_port;
#[cfg(windows)]
pub mod system;
#[cfg(windows)]
mod text;
#[cfg(windows)]
pub mod whp;
pub mod worker;

#[cfg(windows)]
pub use error::{Error, Result};
