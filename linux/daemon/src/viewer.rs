//! The daemon's end of the frame socket, and of the mirror's.
//!
//! Everything here runs from the main loop and the socket never blocks, so a viewer that stops
//! reading, or goes, can't hold up the guest. A viewer is only ever a peer that might go away: any
//! trouble with one drops it and nothing else. The session keeps the books on slots, and this file
//! only moves messages.
//!
//! A mirror speaks the same messages on a socket of its own, and only watches: what it says goes
//! to the session's mirror, never to the viewer's books, and it has no say in what the guest does.

use crate::server::OWNER_ONLY;
use guesthouse_backend::{Backend, GuestMemory};
use guesthouse_core::{
    CursorShape as ReadyCursor, Delivery, Frame as ReadyFrame, FrameRing, FrameSink, Session, ViewerFacts,
};
use guesthouse_frame_socket::{
    Colour, CursorMove, CursorShape, Descriptor, Format, Frame, FrameListener, FrameSocket, FrameSync, Hello,
    Light, MIRROR_SOCKET_NAME, Mastering, Message, Packet, Ring, RingSync, SOCKET_NAME, sealed_bytes,
};
use guesthouse_messages::indirect::{CursorMove as ReadyMove, Look};
use std::fs::{self, Permissions};
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const LINEAR: u64 = 0;
/// What every viewer has to take: what an SDR Windows desktop is.
const SDR_FORMAT: Format = Format { fourcc: Look::SDR.fourcc, modifier: LINEAR };
/// What an HDR picture from the indirect display driver is, for a viewer that offers it.
const HDR_FORMAT: Format = Format { fourcc: Look::HDR.fourcc, modifier: LINEAR };
/// How many messages one viewer gets dealt with in a turn, so that one sending as fast as it can
/// leaves room for the guest. The rest are still there next time round.
const MOST_MESSAGES_A_TURN: usize = 64;
const NO_DESCRIPTOR: i32 = -1;

struct Viewer {
    socket: FrameSocket,
    /// It has said hello, so the session knows of it.
    greeted: bool,
    /// The socket had no room, so writability is worth waking for.
    blocked: bool,
}

/// Whom a port serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The viewer, on `frames.sock`: the machine's screen, or whatever else connects there.
    Viewer,
    /// A mirror, on `mirror.sock`: a second viewer that shares the viewer's frames.
    Mirror,
}

impl Role {
    fn socket_name(self) -> &'static str {
        match self {
            Self::Viewer => SOCKET_NAME,
            Self::Mirror => MIRROR_SOCKET_NAME,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Mirror => "mirror",
        }
    }
}

/// The listening socket, and the viewer if there is one. A new viewer takes the place of an old one.
pub struct ViewerPort {
    listener: FrameListener,
    viewer: Option<Viewer>,
    role: Role,
}

fn can_show(hello: &Hello) -> bool {
    hello.formats.contains(&SDR_FORMAT)
}

/// Whether the viewer takes every picture the ring may carry in these tiles: the SDR desktop, and
/// HDR too if it shows HDR at all. A ring keeps its layout when Windows switches between them.
fn takes_tiles(hello: &Hello, modifier: u64, shows_hdr: bool) -> bool {
    let takes = |format: Format| hello.formats.contains(&Format { modifier, ..format });
    takes(SDR_FORMAT) && (!shows_hdr || takes(HDR_FORMAT))
}

impl ViewerPort {
    /// Listens in `run_folder`, replacing a socket a previous daemon left behind.
    pub fn bind(run_folder: &Path, role: Role) -> io::Result<Self> {
        let path = run_folder.join(role.socket_name());
        let listener = FrameListener::bind(&path)?;
        fs::set_permissions(path, Permissions::from_mode(OWNER_ONLY))?;
        listener.set_nonblocking(true)?;
        Ok(Self { listener, viewer: None, role })
    }

    /// What to wait on, as (the listener, the viewer's descriptor and whether it matters if it can be
    /// written).
    pub fn wait_on(&self) -> (i32, i32, bool) {
        let viewer = self.viewer.as_ref();
        let descriptor = viewer.map_or(NO_DESCRIPTOR, |viewer| viewer.socket.as_fd().as_raw_fd());
        (self.listener.as_fd().as_raw_fd(), descriptor, viewer.is_some_and(|viewer| viewer.blocked))
    }

    /// Takes on whoever is connecting.
    pub fn accept<B: Backend, M: GuestMemory>(&mut self, session: &mut Session<B, M>) {
        let socket = self.listener.accept().and_then(|socket| {
            socket.set_nonblocking(true)?;
            Ok(socket)
        });
        match socket {
            Ok(socket) => {
                self.drop_viewer(session);
                log::info!("a {} connected", self.role.word());
                self.viewer = Some(Viewer { socket, greeted: false, blocked: false });
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            Err(error) => log::warn!("accepting a {}: {error}", self.role.word()),
        }
    }

    fn drop_viewer<B: Backend, M: GuestMemory>(&mut self, session: &mut Session<B, M>) {
        if self.viewer.take().is_some_and(|viewer| viewer.greeted) {
            match self.role {
                Role::Viewer => session.viewer_left(),
                Role::Mirror => session.mirror_left(),
            }
        }
    }

    /// Deals with what the viewer has sent.
    pub fn read<B: Backend, M: GuestMemory>(&mut self, session: &mut Session<B, M>) {
        for _ in 0..MOST_MESSAGES_A_TURN {
            let Some(viewer) = self.viewer.as_mut() else { return };
            match viewer.socket.receive() {
                Ok(None) => return,
                Ok(Some(packet)) => {
                    let stays = match self.role {
                        Role::Viewer => Self::handle(viewer, packet, session),
                        Role::Mirror => Self::handle_mirror(viewer, packet, session),
                    };
                    if !stays {
                        self.drop_viewer(session);
                    }
                }
                Err(error) => {
                    if error.kind() != ErrorKind::UnexpectedEof {
                        log::warn!("dropping the {}: {error}", self.role.word());
                    }
                    self.drop_viewer(session);
                }
            }
        }
    }

    /// Says whether this viewer can stay.
    fn handle<B: Backend, M: GuestMemory>(
        viewer: &mut Viewer,
        packet: Packet,
        session: &mut Session<B, M>,
    ) -> bool {
        match packet.message {
            Message::Hello(hello) if !viewer.greeted && can_show(&hello) => {
                log::info!(
                    "the viewer offers {} formats{}",
                    hello.formats.len(),
                    if hello.wants_memory { ", and wants its frames in memory" } else { "" }
                );
                let shows_hdr = hello.formats.contains(&HDR_FORMAT);
                let takes_ring_tiling = session
                    .ring_tiling()
                    .is_some_and(|tiling| takes_tiles(&hello, tiling.modifier, shows_hdr));
                if takes_ring_tiling {
                    log::info!("the viewer takes the card's tiles, so its frames are copied into them");
                }
                viewer.greeted = true;
                session.viewer_arrived();
                session.viewer_described(ViewerFacts {
                    shows_hdr,
                    refresh_millihertz: hello.refresh_millihertz,
                    peak_nits: hello.peak_nits,
                    wants_memory: hello.wants_memory,
                    takes_ring_tiling,
                });
                true
            }
            Message::Hello(_) if !viewer.greeted => {
                log::warn!("the viewer can't show XRGB8888, which every viewer must");
                false
            }
            Message::CursorWanted if viewer.greeted => {
                session.viewer_wants_cursor();
                true
            }
            Message::SyncWanted if viewer.greeted => {
                session.viewer_wants_sync();
                true
            }
            Message::Release(release) if viewer.greeted => {
                session.slot_released(release.generation, release.slot);
                true
            }
            other => {
                log::warn!("dropping a viewer that sent {other:?} out of turn");
                false
            }
        }
    }

    /// The same for a mirror, which says less: nothing for the guest. The tiles it takes decide
    /// whether it can share the viewer's slots when those are laid out in them.
    fn handle_mirror<B: Backend, M: GuestMemory>(
        mirror: &mut Viewer,
        packet: Packet,
        session: &mut Session<B, M>,
    ) -> bool {
        match packet.message {
            Message::Hello(hello) if !mirror.greeted && can_show(&hello) => {
                log::info!(
                    "the mirror offers {} formats{}",
                    hello.formats.len(),
                    if hello.wants_memory { ", and wants its frames in memory" } else { "" }
                );
                let shows_hdr = hello.formats.contains(&HDR_FORMAT);
                let takes_ring_tiling = session
                    .ring_tiling()
                    .is_some_and(|tiling| takes_tiles(&hello, tiling.modifier, shows_hdr));
                if takes_ring_tiling {
                    log::info!("the mirror takes the card's tiles too");
                }
                mirror.greeted = session.mirror_arrived(ViewerFacts {
                    shows_hdr,
                    refresh_millihertz: hello.refresh_millihertz,
                    peak_nits: hello.peak_nits,
                    wants_memory: hello.wants_memory,
                    takes_ring_tiling,
                });
                mirror.greeted
            }
            Message::Hello(_) if !mirror.greeted => {
                log::warn!("the mirror can't show XRGB8888, which every viewer must");
                false
            }
            Message::CursorWanted if mirror.greeted => {
                session.mirror_wants_cursor();
                true
            }
            // A mirror's frames are whole when they come, so there's no sync to give it.
            Message::SyncWanted if mirror.greeted => true,
            Message::Release(release) if mirror.greeted => {
                session.mirror_released(release.generation, release.slot);
                true
            }
            other => {
                log::warn!("dropping a mirror that sent {other:?} out of turn");
                false
            }
        }
    }

    /// Only a greeted mirror can have been displaced. Leave a new connection
    /// waiting for its hello alone.
    pub fn offer_mirror<B: Backend, M: GuestMemory>(&mut self, session: &mut Session<B, M>) {
        if session.mirror_active() {
            session.offer_mirror(self);
        } else if self.viewer.as_ref().is_some_and(|peer| peer.greeted) {
            self.viewer = None;
        }
    }

    /// Sends one message. The session hears of a viewer that has gone from what this returns.
    fn send(&mut self, message: &Message, fds: &[BorrowedFd<'_>]) -> Delivery {
        let Some(viewer) = self.viewer.as_mut() else { return Delivery::Gone };
        viewer.blocked = false;
        match viewer.socket.send(message, fds) {
            Ok(()) => Delivery::Sent,
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                viewer.blocked = true;
                Delivery::NotNow
            }
            Err(error) => {
                log::info!("the {} has gone: {error}", self.role.word());
                self.viewer = None;
                Delivery::Gone
            }
        }
    }
}

const CURSOR_FILE_NAME: &str = "guesthouse-cursor";

impl FrameSink for ViewerPort {
    fn cursor_shape(&mut self, shape: &ReadyCursor) -> Delivery {
        let file = match sealed_bytes(CURSOR_FILE_NAME, &shape.pixels) {
            Ok(file) => file,
            Err(error) => {
                // A viewer can live without this picture, and nothing here would go better next time.
                log::warn!("making a file for the cursor: {error}");
                return Delivery::Sent;
            }
        };
        let message = CursorShape {
            shape: shape.shape,
            width: shape.width,
            height: shape.height,
            pitch: shape.pitch,
            hot_x: shape.hot_x,
            hot_y: shape.hot_y,
            size: shape.pixels.len() as u32,
        };
        self.send(&Message::CursorShape(message), &[file.as_fd()])
    }

    fn cursor_moved(&mut self, position: &ReadyMove) -> Delivery {
        let message = CursorMove {
            x: position.x,
            y: position.y,
            visible: position.visible,
            sdr_white_nits: position.sdr_white_nits,
        };
        self.send(&Message::CursorMove(message), &[])
    }

    fn ring_opened(&mut self, ring: &FrameRing, buffers: &[BorrowedFd<'_>]) -> Delivery {
        let ring = Ring { generation: ring.generation, slots: ring.slots, size: ring.size };
        self.send(&Message::Ring(ring), buffers)
    }

    fn ring_sync(&mut self, generation: u32, acquire: BorrowedFd<'_>, release: BorrowedFd<'_>) -> Delivery {
        self.send(&Message::RingSync(RingSync { generation }), &[acquire, release])
    }

    fn frame_ready(&mut self, frame: &ReadyFrame) -> Delivery {
        if let Some((acquire_point, release_point)) = frame.sync_points {
            let sync =
                FrameSync { generation: frame.generation, slot: frame.slot, acquire_point, release_point };
            let delivery = self.send(&Message::FrameSync(sync), &[]);
            if delivery != Delivery::Sent {
                return delivery;
            }
        }
        if let Some(light) = frame.light.filter(|_| frame.look == Look::HDR) {
            let mastering = light.mastering.map(|from| Mastering {
                chromaticity: from.chromaticity,
                max_nits: from.max_nits,
                min: from.min,
                max_content_nits: from.max_content_nits,
                max_frame_average_nits: from.max_frame_average_nits,
            });
            let light = Light {
                generation: frame.generation,
                slot: frame.slot,
                sdr_white_nits: light.sdr_white_nits,
                mastering,
            };
            // Sending this again with its frame, after a full socket, does no harm.
            let delivery = self.send(&Message::Light(light), &[]);
            if delivery != Delivery::Sent {
                return delivery;
            }
        }
        let picture = frame.picture;
        let look = frame.look;
        let descriptor = Descriptor {
            width: picture.width,
            height: picture.height,
            stride: picture.pitch,
            offset: 0,
            format: Format {
                fourcc: look.fourcc,
                modifier: frame.tiling.map_or(LINEAR, |tiling| tiling.modifier),
            },
            colour: Colour {
                primaries: look.primaries,
                transfer: look.transfer,
                matrix: look.matrix,
                full_range: look.full_range,
            },
        };
        let frame =
            Frame { generation: frame.generation, slot: frame.slot, sequence: frame.sequence, descriptor };
        self.send(&Message::Frame(frame), &[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TILES: u64 = 0x0300_0000_0060_6014;

    fn hello(formats: &[Format]) -> Hello {
        Hello { formats: formats.to_vec(), refresh_millihertz: 0, peak_nits: 0, wants_memory: false }
    }

    fn tiled(format: Format) -> Format {
        Format { modifier: TILES, ..format }
    }

    #[test]
    fn an_sdr_viewer_needs_only_the_desktop_in_tiles() {
        assert!(takes_tiles(&hello(&[SDR_FORMAT, tiled(SDR_FORMAT)]), TILES, false));
        assert!(!takes_tiles(&hello(&[SDR_FORMAT]), TILES, false));
    }

    #[test]
    fn an_hdr_viewer_needs_both_pictures_in_tiles() {
        let both = [SDR_FORMAT, HDR_FORMAT, tiled(SDR_FORMAT), tiled(HDR_FORMAT)];
        assert!(takes_tiles(&hello(&both), TILES, true));
        assert!(!takes_tiles(&hello(&both[..3]), TILES, true), "HDR would arrive in rows it can't take");
    }
}
