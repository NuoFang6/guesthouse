//! The messages a frame's producer and its viewer pass, as bytes: what the viewer can show
//! ([`Hello`]), a ring of buffers ([`Ring`]), each finished picture ([`Frame`]), its [`Release`], an
//! HDR picture's [`Light`] and the cursor ([`CursorShape`], [`CursorMove`]). How they travel, and how a
//! buffer is handed over, is the transport's: `guesthouse-frame-socket` on a Linux host sends each
//! as one SEQPACKET packet with file descriptors alongside; [`wire`] carries them on a guest's
//! byte stream (a Hyper-V socket), with the handles of each slot beside the ring. [`slots`] is a
//! producer's account of who has each slot, and [`viewing`] a viewer's rules for the frames it gets; [`guest_view`] is a viewer's whole side of a guest's stream,
//! [`input`] the keyboard and pointer a viewer sends back, and [`memory`] where pictures are that no graphics card
//! holds.

pub mod guest_view;
pub mod input;
pub mod memory;
mod message;
pub mod slots;
pub mod timing;
pub mod viewing;
pub mod wire;

pub use message::{
    Colour, CursorMove, CursorShape, DecodeError, Descriptor, Format, Frame, FrameSync, Hello, Light,
    MOST_FORMATS, MOST_SLOTS, Mastering, Message, Release, Ring, RingSync, VERSION,
};
