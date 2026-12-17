//! A plugin's socket: `SOCK_SEQPACKET`, one message a packet, never more than the link's most, with file
//! descriptors beside a packet by `SCM_RIGHTS`, as the frame socket has them. Every end here is
//! non-blocking: the plugins' program serves every plugin on one thread, and a plugin that stops
//! reading is dropped rather than waited for.

use guesthouse_plugins_core::link::MOST_PACKET_BYTES;
use rustix::fs::{Mode, OFlags, chmod, fcntl_getfl, fcntl_setfl};
use rustix::io::Errno;
use rustix::net::{
    self, AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketAddrUnix, SocketFlags, SocketType,
};
use std::fs;
use std::io::{self, ErrorKind, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;

/// Connections waiting to be taken. A plugin has one program.
const BACKLOG: i32 = 4;
/// The most file descriptors an answer brings, and that a packet from a plugin may bring, which are
/// closed: a plugin has nothing to hand Guesthouse.
const MOST_FDS: usize = 4;
/// Only this user may connect, as the folder the socket is in already says.
const SOCKET_MODE: u32 = 0o600;

fn new_socket() -> io::Result<OwnedFd> {
    let flags = SocketFlags::CLOEXEC | SocketFlags::NONBLOCK;
    Ok(net::socket_with(AddressFamily::UNIX, SocketType::SEQPACKET, flags, None)?)
}

/// Who is at the other end of a connection, as the kernel says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer {
    pub pid: u32,
    pub uid: u32,
}

pub struct Listener(OwnedFd);

impl Listener {
    /// Replaces a socket left by an earlier run.
    pub fn bind(path: &Path) -> io::Result<Self> {
        match fs::remove_file(path) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let socket = new_socket()?;
        net::bind(&socket, &SocketAddrUnix::new(path)?)?;
        chmod(path, Mode::from_raw_mode(SOCKET_MODE))?;
        net::listen(&socket, BACKLOG)?;
        Ok(Self(socket))
    }

    /// The next connection and who made it, or `None` while nobody waits.
    pub fn accept(&self) -> io::Result<Option<(Peer, Connection)>> {
        let socket = match net::accept_with(&self.0, SocketFlags::CLOEXEC | SocketFlags::NONBLOCK) {
            Ok(socket) => socket,
            Err(Errno::AGAIN) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let said = net::sockopt::socket_peercred(&socket)?;
        let peer = Peer { pid: said.pid.as_raw_nonzero().get() as u32, uid: said.uid.as_raw() };
        Ok(Some((peer, Connection(socket))))
    }
}

impl AsFd for Listener {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

/// What a read of a connection found.
#[derive(Debug)]
pub enum Received {
    Packet(Vec<u8>),
    /// Nothing has come.
    Nothing,
    /// The other end has gone.
    Gone,
}

#[derive(Debug)]
pub struct Connection(OwnedFd);

impl Connection {
    /// A connection to a plugin's socket, as a plugin's program makes one. It blocks.
    pub fn connect(path: &Path) -> io::Result<Self> {
        let socket =
            net::socket_with(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None)?;
        net::connect(&socket, &SocketAddrUnix::new(path)?)?;
        Ok(Self(socket))
    }

    /// A connection to a socket another program serves, as the host makes one to hand a plugin. A
    /// server with a full queue is `WouldBlock` rather than waited for, as the host serves every plugin
    /// on one thread. The connection made blocks, as the plugin expects.
    pub fn connect_without_waiting(path: &Path) -> io::Result<Self> {
        let socket = new_socket()?;
        match net::connect(&socket, &SocketAddrUnix::new(path)?) {
            Ok(()) => {}
            Err(Errno::AGAIN) => return Err(ErrorKind::WouldBlock.into()),
            Err(error) => return Err(error.into()),
        }
        let connection = Self(socket);
        connection.set_nonblocking(false)?;
        Ok(connection)
    }

    /// Sends one packet, with `fds` beside it. A peer whose side is full has stopped reading, and is
    /// `WouldBlock`.
    pub fn send(&self, packet: &[u8], fds: &[BorrowedFd]) -> io::Result<()> {
        if packet.len() > MOST_PACKET_BYTES || fds.len() > MOST_FDS {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MOST_FDS))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        if !fds.is_empty() && !control.push(SendAncillaryMessage::ScmRights(fds)) {
            return Err(ErrorKind::InvalidInput.into());
        }
        let flags = SendFlags::NOSIGNAL | SendFlags::DONTWAIT;
        match net::sendmsg(&self.0, &[IoSlice::new(packet)], &mut control, flags) {
            Ok(_) => Ok(()),
            Err(Errno::AGAIN) => Err(ErrorKind::WouldBlock.into()),
            Err(error) => Err(error.into()),
        }
    }

    /// The next packet, and the file descriptors that came with it. A packet longer than the link's
    /// most is an error, and descriptors that came with it are closed.
    pub fn receive_with_fds(&self, blocking: bool) -> io::Result<(Received, Vec<OwnedFd>)> {
        let mut bytes = vec![0; MOST_PACKET_BYTES + 1];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MOST_FDS))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let mut buffers = [IoSliceMut::new(&mut bytes)];
        let flags =
            if blocking { RecvFlags::CMSG_CLOEXEC } else { RecvFlags::CMSG_CLOEXEC | RecvFlags::DONTWAIT };
        let received = match net::recvmsg(&self.0, &mut buffers, &mut control, flags) {
            Ok(received) => received,
            Err(Errno::AGAIN) => return Ok((Received::Nothing, Vec::new())),
            Err(error) => return Err(error.into()),
        };
        let mut fds = Vec::new();
        for item in control.drain() {
            if let RecvAncillaryMessage::ScmRights(rights) = item {
                fds.extend(rights);
            }
        }
        if received.bytes == 0 {
            return Ok((Received::Gone, fds));
        }
        if received.bytes > MOST_PACKET_BYTES
            || received.flags.intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
        {
            return Err(io::Error::new(ErrorKind::InvalidData, "a packet longer than the link takes"));
        }
        bytes.truncate(received.bytes);
        Ok((Received::Packet(bytes), fds))
    }

    /// The next packet, not waiting for one. Anything that came beside it is closed.
    pub fn receive(&self) -> io::Result<Received> {
        Ok(self.receive_with_fds(false)?.0)
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        let flags = fcntl_getfl(&self.0)?;
        let flags = if nonblocking { flags | OFlags::NONBLOCK } else { flags - OFlags::NONBLOCK };
        Ok(fcntl_setfl(&self.0, flags)?)
    }
}

impl AsFd for Connection {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Scratch;

    #[test]
    fn a_connection_says_who_made_it_and_packets_keep_their_bounds() {
        let scratch = Scratch::new();
        let path = scratch.path("echo.sock");
        let listener = Listener::bind(&path).unwrap();
        assert!(listener.accept().unwrap().is_none(), "nobody has connected");
        let plugin = Connection::connect(&path).unwrap();
        let (peer, served) = listener.accept().unwrap().expect("a connection");
        assert_eq!(peer.pid, std::process::id());
        assert_eq!(peer.uid, rustix::process::getuid().as_raw());
        plugin.send(b"{\"t\":\"hello\"}", &[]).unwrap();
        plugin.send(b"{}", &[]).unwrap();
        assert!(
            matches!(served.receive().unwrap(), Received::Packet(bytes) if bytes == b"{\"t\":\"hello\"}")
        );
        assert!(matches!(served.receive().unwrap(), Received::Packet(bytes) if bytes == b"{}"));
        assert!(matches!(served.receive().unwrap(), Received::Nothing));
        plugin.send(&vec![b' '; MOST_PACKET_BYTES], &[]).unwrap();
        assert!(
            matches!(served.receive().unwrap(), Received::Packet(bytes) if bytes.len() == MOST_PACKET_BYTES)
        );
        assert!(plugin.send(&vec![b' '; MOST_PACKET_BYTES + 1], &[]).is_err());
        drop(plugin);
        // Waited for: a test beside this one may start a program, whose copy of this process holds
        // the plugin's end until it runs that program.
        served.set_nonblocking(false).unwrap();
        assert!(matches!(served.receive_with_fds(true).unwrap().0, Received::Gone));
        let mode = fs::metadata(&path).unwrap();
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&mode.permissions()) & 0o777, SOCKET_MODE);
    }

    #[test]
    fn the_host_does_not_wait_for_a_server_whose_queue_is_full() {
        let scratch = Scratch::new();
        let path = scratch.path("mirror.sock");
        let _server = Listener::bind(&path).unwrap();
        let first = Connection::connect_without_waiting(&path).unwrap();
        assert!(!fcntl_getfl(&first.0).unwrap().contains(OFlags::NONBLOCK), "the plugin gets it blocking");
        let mut kept = vec![first];
        let full = (0..64).find_map(|_| match Connection::connect_without_waiting(&path) {
            Ok(connection) => {
                kept.push(connection);
                None
            }
            Err(error) => Some(error),
        });
        assert_eq!(full.expect("the queue fills").kind(), ErrorKind::WouldBlock);
    }

    #[test]
    fn a_peer_that_stops_reading_is_told_apart() {
        let scratch = Scratch::new();
        let path = scratch.path("full.sock");
        let listener = Listener::bind(&path).unwrap();
        let _plugin = Connection::connect(&path).unwrap();
        let (_, served) = listener.accept().unwrap().unwrap();
        let packet = vec![b' '; MOST_PACKET_BYTES];
        let full = (0..10_000).find_map(|_| served.send(&packet, &[]).err()).expect("the socket fills");
        assert_eq!(full.kind(), ErrorKind::WouldBlock);
    }
}
