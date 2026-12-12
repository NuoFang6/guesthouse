//! Shared MCP integration core for all three Guesthouse hosts (Windows, Linux, macOS):
//! - Pinning manifest and client configuration generation (`config`)
//! - On-demand screenshot downscaling and PNG/JPEG encoding (`encode`), with an HDR desktop read
//!   down to SDR (`hdr10`)
//! - Input action parsing and translation to evdev lines and QMP events (`keys`)
//! - Newline-delimited JSON-RPC wire loop matching `ruxn-mcp`'s `DisplayTransport` (`wire`)

pub mod config;
pub mod encode;
mod hdr10;
pub mod keys;
pub mod wire;
