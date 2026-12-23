// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The link on a named pipe, which is what Windows has for a socket that keeps its packets apart.

use super::{HEADER, SoundLink};
use kosm_bus_host::packet_pipe::PacketPipe;
use std::io;
use std::path::Path;
use std::time::Duration;

impl SoundLink {
    /// `path` is the pipe's full name, `\\.\pipe\...`. The helper has made it before this.
    pub fn connect(path: &Path) -> io::Result<Self> {
        let pipe = PacketPipe::connect(path)?;
        // Whoever opens it and says nothing only looked whether it is there, and the helper waits on.
        pipe.send(&[0; HEADER])?;
        Ok(Self::over(pipe))
    }

    /// What the helper has no room for is lost, as the guest's clock goes on.
    pub(super) fn send(&self, packet: &[u8]) {
        let _ = self.socket.send(packet);
    }

    pub(super) fn receive(&self, packet: &mut [u8]) -> usize {
        self.socket.receive(packet, Some(Duration::ZERO)).ok().flatten().unwrap_or(0)
    }
}

/// A link, and the helper's end of it.
#[cfg(test)]
pub(super) fn pair() -> (SoundLink, SoundLink) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!(r"\\.\pipe\guesthouse-test-sound-{}-{next}", std::process::id());
    let helper = PacketPipe::serve(name.as_ref()).unwrap();
    let link = SoundLink::connect(name.as_ref()).unwrap();
    assert!(helper.accept(Duration::ZERO).unwrap());
    assert_eq!(
        helper.receive(&mut [0xff; 16], Some(Duration::ZERO)).unwrap(),
        Some(HEADER),
        "it says that it is there"
    );
    (link, SoundLink::over(helper))
}
