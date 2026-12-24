//! One device's way to the guest: a socket, or whatever the relay's owner opens for it.

use crate::Config;
use crate::relay::LOOK_AGAIN;
use crate::sockets;
use std::fmt;
use std::io;
use std::net::UdpSocket;
use std::sync::Arc;
use std::time::Duration;

/// Carries one device's datagrams to the guest's port and back, where no socket of this PC can.
pub trait Way: Send + Sync {
    fn send(&self, data: &[u8]) -> io::Result<()>;

    /// The guest's next datagram. [`io::ErrorKind::TimedOut`] says that none came in this time, and
    /// [`io::ErrorKind::BrokenPipe`] that none will again.
    fn recv(&self, patience: Duration) -> io::Result<Vec<u8>>;
}

/// Opens a [`Way`] for each device. Two are equal if they are the same one.
#[derive(Clone)]
pub struct Through(Arc<dyn Fn() -> io::Result<Box<dyn Way>> + Send + Sync>);

impl Through {
    pub fn new(open: impl Fn() -> io::Result<Box<dyn Way>> + Send + Sync + 'static) -> Self {
        Self(Arc::new(open))
    }
}

impl PartialEq for Through {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Through {}

impl fmt::Debug for Through {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Through").finish_non_exhaustive()
    }
}

pub(crate) enum Upstream {
    Socket(UdpSocket),
    Way(Box<dyn Way>),
}

impl Upstream {
    pub(crate) fn open(config: &Config) -> io::Result<Self> {
        if let Some(Through(open)) = &config.through {
            return open().map(Self::Way);
        }
        let socket = if config.send_from_network {
            sockets::towards_from_network(config.upstream)?
        } else {
            sockets::towards(config.upstream)?
        };
        socket.set_read_timeout(Some(LOOK_AGAIN))?;
        Ok(Self::Socket(socket))
    }

    pub(crate) fn send(&self, config: &Config, data: &[u8]) -> io::Result<()> {
        match self {
            Self::Socket(socket) => socket.send_to(data, config.upstream).map(drop),
            Self::Way(way) => way.send(data),
        }
    }

    /// Hands what comes within [`LOOK_AGAIN`] to `take`, or nothing where a stranger sent it.
    pub(crate) fn recv(
        &self,
        config: &Config,
        buffer: &mut [u8],
        take: impl FnOnce(Option<&[u8]>),
    ) -> io::Result<()> {
        match self {
            Self::Socket(socket) => {
                let (length, from) = socket.recv_from(buffer)?;
                take(answer_allowed(config, from).then(|| &buffer[..length]));
            }
            Self::Way(way) => take(Some(&way.recv(LOOK_AGAIN)?)),
        }
        Ok(())
    }
}

/// Whether a datagram from `from` on a device's socket is the guest's answer, as the config says to
/// tell. A socket on the network takes answers only from the upstream's address; QEMU may answer
/// from another port of it.
fn answer_allowed(config: &Config, from: std::net::SocketAddr) -> bool {
    if config.only_upstream_answers {
        from == config.upstream
    } else if config.send_from_network {
        from.ip() == config.upstream.ip()
    } else {
        true
    }
}
