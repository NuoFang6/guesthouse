mod streams;

use super::*;
use std::cell::{Cell, RefCell};
use std::io::Cursor;

const BLOCK: u32 = 512;

/// A disk in memory whose first block can't be written, as a made disk's table can't.
struct Memory {
    data: RefCell<Vec<u8>>,
    flushes: Cell<u32>,
}

impl Memory {
    fn new(blocks: usize) -> Memory {
        let data = (0..blocks * BLOCK as usize).map(|at| (at / BLOCK as usize) as u8).collect();
        Memory { data: RefCell::new(data), flushes: Cell::new(0) }
    }
}

impl BlockDevice for Memory {
    fn block_size(&self) -> u32 {
        BLOCK
    }

    fn blocks(&self) -> u64 {
        (self.data.borrow().len() / BLOCK as usize) as u64
    }

    fn read(&self, lba: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        assert_eq!(buffer.as_ptr() as usize % 4096, 0, "the buffer is aligned");
        let start = lba as usize * BLOCK as usize;
        buffer.copy_from_slice(&self.data.borrow()[start..start + buffer.len()]);
        Ok(())
    }

    fn write(&self, lba: u64, buffer: &[u8]) -> Result<(), BlockError> {
        if lba == 0 {
            return Err(BlockError::Refused);
        }
        let start = lba as usize * BLOCK as usize;
        self.data.borrow_mut()[start..start + buffer.len()].copy_from_slice(buffer);
        Ok(())
    }

    fn flush(&self) -> Result<(), BlockError> {
        self.flushes.set(self.flushes.get() + 1);
        Ok(())
    }
}

/// What a client sends, built up.
#[derive(Default)]
struct Client(Vec<u8>);

impl Client {
    fn flags(mut self, flags: u32) -> Self {
        self.0.extend(flags.to_be_bytes());
        self
    }

    fn option(mut self, option: u32, data: &[u8]) -> Self {
        self.0.extend(IHAVEOPT.to_be_bytes());
        self.0.extend(option.to_be_bytes());
        self.0.extend((data.len() as u32).to_be_bytes());
        self.0.extend(data);
        self
    }

    /// `NBD_OPT_GO` for the default name, asking for the block sizes, as QEMU does.
    fn go(self) -> Self {
        let mut data = 0u32.to_be_bytes().to_vec();
        data.extend(1u16.to_be_bytes());
        data.extend(INFO_BLOCK_SIZE.to_be_bytes());
        self.option(OPT_GO, &data)
    }

    fn request(mut self, flags: u16, kind: u16, cookie: u64, offset: u64, length: u32, data: &[u8]) -> Self {
        self.0.extend(REQUEST_MAGIC.to_be_bytes());
        self.0.extend(flags.to_be_bytes());
        self.0.extend(kind.to_be_bytes());
        self.0.extend(cookie.to_be_bytes());
        self.0.extend(offset.to_be_bytes());
        self.0.extend(length.to_be_bytes());
        self.0.extend(data);
        self
    }

    fn serve(self, disk: &Memory) -> (io::Result<Ended>, Server) {
        let mut out = Vec::new();
        let ended = serve(Cursor::new(self.0), &mut out, disk);
        (ended, Server(Cursor::new(out)))
    }
}

/// What the server said, read back.
struct Server(Cursor<Vec<u8>>);

impl Server {
    fn u16(&mut self) -> u16 {
        read_u16(&mut self.0).unwrap()
    }

    fn u32(&mut self) -> u32 {
        read_u32(&mut self.0).unwrap()
    }

    fn u64(&mut self) -> u64 {
        read_u64(&mut self.0).unwrap()
    }

    fn greeting(&mut self) {
        assert_eq!(self.u64(), NBDMAGIC);
        assert_eq!(self.u64(), IHAVEOPT);
        assert_eq!(self.u16(), FLAG_FIXED_NEWSTYLE | FLAG_NO_ZEROES);
    }

    /// An option reply: its type and data.
    fn option_reply(&mut self, option: u32) -> (u32, Vec<u8>) {
        assert_eq!(self.u64(), OPTION_REPLY_MAGIC);
        assert_eq!(self.u32(), option);
        let reply = self.u32();
        let mut data = vec![0; self.u32() as usize];
        self.0.read_exact(&mut data).unwrap();
        (reply, data)
    }

    /// The replies to `NBD_OPT_GO`, checked.
    fn went(&mut self, blocks: u64) {
        let (reply, export) = self.option_reply(OPT_GO);
        assert_eq!(reply, REP_INFO);
        let mut expected = INFO_EXPORT.to_be_bytes().to_vec();
        expected.extend((blocks * u64::from(BLOCK)).to_be_bytes());
        expected.extend((FLAG_HAS_FLAGS | FLAG_SEND_FLUSH | FLAG_SEND_FUA).to_be_bytes());
        assert_eq!(export, expected);
        let (reply, sizes) = self.option_reply(OPT_GO);
        assert_eq!(reply, REP_INFO);
        let mut expected = INFO_BLOCK_SIZE.to_be_bytes().to_vec();
        for size in [BLOCK, 4096, MAX_TRANSFER] {
            expected.extend(size.to_be_bytes());
        }
        assert_eq!(sizes, expected);
        assert_eq!(self.option_reply(OPT_GO), (REP_ACK, Vec::new()));
    }

    /// A simple reply: its error, for the cookie given.
    fn reply(&mut self, cookie: u64) -> u32 {
        assert_eq!(self.u32(), SIMPLE_REPLY_MAGIC);
        let error = self.u32();
        assert_eq!(self.u64(), cookie);
        error
    }

    fn data(&mut self, length: usize) -> Vec<u8> {
        let mut data = vec![0; length];
        self.0.read_exact(&mut data).unwrap();
        data
    }

    fn at_end(&self) -> bool {
        self.0.position() as usize == self.0.get_ref().len()
    }
}

#[test]
fn a_client_goes_reads_writes_flushes_and_leaves() {
    let disk = Memory::new(64);
    let written = vec![0xab; 1024];
    let (ended, mut server) = Client::default()
        .flags(CLIENT_FIXED_NEWSTYLE | CLIENT_NO_ZEROES)
        .go()
        .request(0, CMD_READ, 1, 2 * 512, 1024, &[])
        .request(0, CMD_WRITE, 2, 10 * 512, 1024, &written)
        .request(0, CMD_READ, 3, 10 * 512, 512, &[])
        .request(0, CMD_FLUSH, 4, 0, 0, &[])
        .request(0, CMD_DISC, 5, 0, 0, &[])
        .serve(&disk);
    assert_eq!(ended.unwrap(), Ended::Done);
    server.greeting();
    server.went(64);
    assert_eq!(server.reply(1), 0);
    let mut expected = vec![2; 512];
    expected.extend([3; 512]);
    assert_eq!(server.data(1024), expected);
    assert_eq!(server.reply(2), 0);
    assert_eq!(server.reply(3), 0);
    assert_eq!(server.data(512), vec![0xab; 512]);
    assert_eq!(server.reply(4), 0);
    assert!(server.at_end());
    assert_eq!(disk.flushes.get(), 1);
}

#[test]
fn what_isnt_here_is_unsupported_and_the_client_goes_on() {
    let disk = Memory::new(8);
    const STRUCTURED_REPLY: u32 = 8;
    const EXTENDED_HEADERS: u32 = 11;
    let (ended, mut server) = Client::default()
        .flags(CLIENT_FIXED_NEWSTYLE | CLIENT_NO_ZEROES)
        .option(EXTENDED_HEADERS, &[])
        .option(STRUCTURED_REPLY, &[])
        .go()
        .serve(&disk);
    assert_eq!(ended.unwrap(), Ended::Closed, "the stream ends after the handshake");
    server.greeting();
    assert_eq!(server.option_reply(EXTENDED_HEADERS), (REP_ERR_UNSUP, Vec::new()));
    assert_eq!(server.option_reply(STRUCTURED_REPLY), (REP_ERR_UNSUP, Vec::new()));
    server.went(8);
    assert!(server.at_end());
}

#[test]
fn the_old_way_in_gives_the_size_and_the_zeroes_unless_asked_not_to() {
    let disk = Memory::new(8);
    for (flags, zeroes) in [(CLIENT_FIXED_NEWSTYLE, 124), (CLIENT_FIXED_NEWSTYLE | CLIENT_NO_ZEROES, 0)] {
        let (_, mut server) = Client::default().flags(flags).option(OPT_EXPORT_NAME, b"").serve(&disk);
        server.greeting();
        assert_eq!(server.u64(), 8 * 512);
        assert_eq!(server.u16(), FLAG_HAS_FLAGS | FLAG_SEND_FLUSH | FLAG_SEND_FUA);
        assert_eq!(server.data(zeroes), vec![0; zeroes]);
        assert!(server.at_end());
    }
}

#[test]
fn info_and_list_answer_and_abort_ends() {
    let disk = Memory::new(8);
    let mut info = 0u32.to_be_bytes().to_vec();
    info.extend(0u16.to_be_bytes());
    let (ended, mut server) = Client::default()
        .flags(CLIENT_FIXED_NEWSTYLE)
        .option(OPT_LIST, &[])
        .option(OPT_INFO, &info)
        .option(OPT_GO, &[0, 0, 0, 9])
        .option(OPT_ABORT, &[])
        .serve(&disk);
    assert_eq!(ended.unwrap(), Ended::Done);
    server.greeting();
    assert_eq!(server.option_reply(OPT_LIST), (REP_SERVER, vec![0; 4]));
    assert_eq!(server.option_reply(OPT_LIST), (REP_ACK, Vec::new()));
    assert_eq!(server.option_reply(OPT_INFO).0, REP_INFO);
    assert_eq!(server.option_reply(OPT_INFO).0, REP_INFO);
    assert_eq!(server.option_reply(OPT_INFO).0, REP_ACK);
    assert_eq!(server.option_reply(OPT_GO), (REP_ERR_INVALID, Vec::new()), "a name longer than the data");
    assert_eq!(server.option_reply(OPT_ABORT), (REP_ACK, Vec::new()));
    assert!(server.at_end());
}

#[test]
fn a_refused_write_is_eperm_and_a_bad_place_is_einval() {
    let disk = Memory::new(8);
    let (_, mut server) = Client::default()
        .flags(CLIENT_FIXED_NEWSTYLE | CLIENT_NO_ZEROES)
        .go()
        .request(0, CMD_WRITE, 1, 0, 512, &[7; 512])
        .request(0, CMD_READ, 2, 7 * 512, 1024, &[])
        .request(0, CMD_READ, 3, 100, 512, &[])
        .request(0, CMD_WRITE, 4, 8 * 512, 512, &[7; 512])
        .request(0, CMD_TRIM, 5, 512, 512, &[])
        .request(0, CMD_READ, 6, u64::MAX - 511, 512, &[])
        .request(0, CMD_READ, 7, 0, 512, &[])
        .serve(&disk);
    server.greeting();
    server.went(8);
    assert_eq!(server.reply(1), EPERM);
    assert_eq!(server.reply(2), EINVAL, "past the end");
    assert_eq!(server.reply(3), EINVAL, "not a whole block");
    assert_eq!(server.reply(4), EINVAL, "a write past the end, its data taken");
    assert_eq!(server.reply(5), EINVAL, "not offered");
    assert_eq!(server.reply(6), EINVAL, "an end that overflows");
    assert_eq!(server.reply(7), 0);
    assert_eq!(server.data(512), vec![0; 512], "nothing was written");
    assert!(server.at_end());
}

#[test]
fn fua_flushes_after_the_write() {
    let disk = Memory::new(8);
    let (_, mut server) = Client::default()
        .flags(CLIENT_FIXED_NEWSTYLE | CLIENT_NO_ZEROES)
        .go()
        .request(CMD_FLAG_FUA, CMD_WRITE, 1, 512, 512, &[1; 512])
        .serve(&disk);
    server.greeting();
    server.went(8);
    assert_eq!(server.reply(1), 0);
    assert_eq!(disk.flushes.get(), 1);
}

#[test]
fn a_client_that_breaks_the_protocol_is_let_go() {
    let disk = Memory::new(8);
    let base = || Client::default().flags(CLIENT_FIXED_NEWSTYLE | CLIENT_NO_ZEROES);
    let too_long = base().option(OPT_GO, &vec![0; MAX_OPTION as usize + 1]);
    let unknown_flags = Client::default().flags(1 << 5);
    let mut bad_magic = base().go();
    bad_magic.0.extend([0; 28]);
    let huge_write = base().go().request(0, CMD_WRITE, 1, 0, MAX_TRANSFER + 512, &[]);
    let unknown_request = base().go().request(0, 99, 1, 0, 0, &[]);
    for client in [too_long, unknown_flags, bad_magic, huge_write, unknown_request] {
        let error = client.serve(&disk).0.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{error}");
    }
}

#[test]
fn a_stream_that_ends_in_a_request_is_closed() {
    let disk = Memory::new(8);
    let mut client = Client::default().flags(CLIENT_FIXED_NEWSTYLE | CLIENT_NO_ZEROES).go();
    client.0.extend(REQUEST_MAGIC.to_be_bytes());
    assert_eq!(client.serve(&disk).0.unwrap(), Ended::Closed);
    assert_eq!(Client::default().serve(&disk).0.unwrap(), Ended::Closed, "before the client said anything");
}

/// A stream that a killed client reset.
struct Reset;

impl Read for Reset {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::ErrorKind::ConnectionReset.into())
    }
}

#[test]
fn a_client_that_was_killed_has_closed() {
    let disk = Memory::new(8);
    assert_eq!(serve(Reset, Vec::new(), &disk).unwrap(), Ended::Closed);
}
