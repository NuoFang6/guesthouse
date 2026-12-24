//! A small iSCSI target with one disk, so a host's own iSCSI initiator can make a disk the system
//! sees as a real one out of anything that reads and writes blocks. The Windows host uses it to
//! give a guest a disk made around some of the PC's partitions, which Hyper-V can then pass
//! through, as Hyper-V passes through only whole disks.
//!
//! One connection a session, error recovery level 0, no digests, R2T for every write's data past
//! what comes with the command. Commands are done one at a time in the order they come. CHAP
//! (one way) when a secret is given.

mod buffer;
mod login;
mod md5;
mod pdu;
mod scsi;
mod session;
mod text;

pub use scsi::{DiskInfo, MAX_TRANSFER, naa};

use std::io::{self, BufReader, BufWriter, Read, Write};

/// How much of the stream is read and written at a time.
const STREAM_BUFFER: usize = 64 << 10;

/// What the disk is made of. Reads and writes are whole blocks, in a buffer aligned to 4096 bytes.
pub trait BlockDevice {
    fn block_size(&self) -> u32;
    fn blocks(&self) -> u64;
    /// Logical blocks in a physical one, as a power of two.
    fn physical_exponent(&self) -> u8 {
        0
    }
    fn read(&self, lba: u64, buffer: &mut [u8]) -> Result<(), BlockError>;
    fn write(&self, lba: u64, buffer: &[u8]) -> Result<(), BlockError>;
    fn flush(&self) -> Result<(), BlockError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockError {
    OutOfRange,
    /// The blocks can't be written, which the initiator is told as write protection.
    Refused,
    Failed(String),
}

/// One-way CHAP: the name and secret the initiator must answer with.
#[derive(Clone, PartialEq, Eq)]
pub struct Chap {
    pub user: String,
    pub secret: Vec<u8>,
}

impl std::fmt::Debug for Chap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Chap {{ user: {:?}, secret: .. }}", self.user)
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    /// The target's iSCSI name, as `iqn.YYYY-MM.domain:name`.
    pub target_name: String,
    /// Where it listens, as `address:port`, for an initiator that asks which targets there are.
    pub address: String,
    /// The disk's serial number, which hosts tell disks apart by.
    pub serial: String,
    /// The disk's name as an NAA identifier, of which the low 60 bits count.
    pub id: u64,
    pub chap: Option<Chap>,
    /// Fills a buffer with random bytes, for CHAP's challenges.
    pub random: fn(&mut [u8]),
}

/// How a connection ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    LoggedOut,
    /// The initiator went without logging out.
    Closed,
    /// The login was refused, for this reason.
    Refused(String),
}

/// Serves `device` on one connection, from its login until it ends.
pub fn serve<D: BlockDevice + ?Sized>(
    reader: impl Read,
    writer: impl Write,
    device: &D,
    config: &Config,
) -> io::Result<Ended> {
    let mut reader = BufReader::with_capacity(STREAM_BUFFER, reader);
    let mut writer = BufWriter::with_capacity(STREAM_BUFFER, writer);
    match login::login(&mut reader, &mut writer, config)? {
        login::Outcome::Ready(login) => session::Session::new(reader, writer, device, config, login).run(),
        login::Outcome::Refused(why) => Ok(Ended::Refused(why)),
        login::Outcome::Closed => Ok(Ended::Closed),
    }
}

#[cfg(test)]
mod tests;
