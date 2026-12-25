//! A guest's screen on a Windows host, with no copy on the way: the guest's own GPU buffers, opened
//! here as shared D3D textures, and the frames in them announced on a Hyper-V socket in the shared
//! frame messages (`guesthouse-frames-core`, its `wire` and `guest_view`).
//!
//! A Linux guest shares its compositor's buffers with the host (dxgkrnl's share-with-host), which
//! puts their handles in the process registered as the VM's display process ([`vail`]). A Windows
//! guest gets buffers the host makes and pushes into its display driver's process instead. Only Guesthouse's own
//! VMM, which has no graphics card in its container, has each picture copied once (`frame_memory`).

// No Windows in it: the bar's rules and layout, tested anywhere.
pub mod bar;
#[cfg(windows)]
mod clipboard;
#[cfg(windows)]
pub mod cursor;
#[cfg(windows)]
pub mod d3d;
#[cfg(windows)]
pub mod display;
#[cfg(windows)]
pub mod draw;
#[cfg(windows)]
pub mod frame_memory;
#[cfg(windows)]
pub mod guest_slots;
#[cfg(windows)]
pub mod handed;
#[cfg(windows)]
pub mod link;
#[cfg(windows)]
pub mod mcp_pipe;
#[cfg(windows)]
pub mod measure;
#[cfg(windows)]
pub mod pill;
pub mod preview;
#[cfg(windows)]
pub mod to_helper;
#[cfg(windows)]
pub mod vail;
#[cfg(windows)]
pub mod viewer;
#[cfg(windows)]
mod vmm_input;
#[cfg(windows)]
mod window;
#[cfg(windows)]
pub mod window_input;
pub use guesthouse_basics::window_state;
