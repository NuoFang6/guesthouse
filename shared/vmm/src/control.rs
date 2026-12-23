// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the host asks of a running VM, as JSON-RPC: the requests, the input they carry, and the server on
//! `<run_dir>/vmm.sock`, or on a named pipe on Windows.

mod client;
pub mod held;
pub mod input;
mod ops;
#[cfg(windows)]
mod pipe_server;
#[cfg(target_os = "linux")]
pub mod qmp_input;
#[cfg(windows)]
pub mod qmp_pipe;
#[cfg(any(target_os = "linux", windows))]
mod qmp_words;
#[cfg(unix)]
mod scm;
#[cfg(unix)]
mod server;
mod worker;

pub use input::{MAX_INPUT_EVENTS_PER_RPC, parse_send_input_events, qcode_to_evdev};
pub use ops::{dispatch_rpc, dispatch_rpc_with_fd};
#[cfg(windows)]
pub use pipe_server::{BoundControlServer, ControlServer};
#[cfg(unix)]
pub use server::{BoundControlServer, ControlServer};
#[cfg(target_os = "linux")]
use server::{bind_socket_0600, configure_client_socket, remove_owned_socket};

/// Maximum length of one incoming JSON-RPC request line (64 KiB).
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
/// Maximum concurrent connected control clients.
pub const MAX_CLIENTS: usize = 16;
