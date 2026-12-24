//! Streams that no client would send, over the disk that the hosts serve: requests with any numbers in them, bytes that
//! are no requests, and all of that cut off anywhere. Each seed always gives the same stream.

use super::*;
use guesthouse_drive_layout::{DeviceError, Layout, LayoutDevice, PartIo, Partition};

const STREAMS: u64 = 3000;
/// The drive's size, which is also that of the disk made around its partitions.
const DRIVE: usize = 1 << 20;
/// Where the partitions are on the drive and how long, in blocks of 4096 bytes. The first two have nothing between them.
const PARTS: [(usize, usize); 3] = [(16, 8), (24, 4), (40, 16)];
const PLACE: usize = 4096;

/// The whole drive in memory. Nothing here keeps a write within its partition.
struct Drive {
    bytes: RefCell<Vec<u8>>,
    writes: Cell<u32>,
}

impl PartIo for Drive {
    fn read(&self, index: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let (start, places) = PARTS[index];
        assert!(offset as usize + buffer.len() <= places * PLACE, "read past partition {index}");
        let from = start * PLACE + offset as usize;
        buffer.copy_from_slice(&self.bytes.borrow()[from..from + buffer.len()]);
        Ok(())
    }

    fn write(&self, index: usize, offset: u64, buffer: &[u8]) -> io::Result<()> {
        let to = PARTS[index].0 * PLACE + offset as usize;
        self.bytes.borrow_mut()[to..to + buffer.len()].copy_from_slice(buffer);
        self.writes.set(self.writes.get() + 1);
        Ok(())
    }

    fn flush(&self) -> io::Result<()> {
        Ok(())
    }
}

fn block_error(error: DeviceError) -> BlockError {
    match error {
        DeviceError::OutOfRange => BlockError::OutOfRange,
        DeviceError::Refused => BlockError::Refused,
        DeviceError::Io(error) => BlockError::Failed(error.to_string()),
    }
}

impl BlockDevice for LayoutDevice<Drive> {
    fn block_size(&self) -> u32 {
        self.layout().block_size()
    }

    fn blocks(&self) -> u64 {
        self.layout().blocks()
    }

    fn read(&self, lba: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        LayoutDevice::read(self, lba, buffer).map_err(block_error)
    }

    fn write(&self, lba: u64, buffer: &[u8]) -> Result<(), BlockError> {
        LayoutDevice::write(self, lba, buffer).map_err(block_error)
    }

    fn flush(&self) -> Result<(), BlockError> {
        LayoutDevice::flush(self).map_err(block_error)
    }
}

/// SplitMix64.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mixed = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, end: u64) -> u64 {
        self.next() % end
    }

    fn bytes(&mut self, count: usize) -> Vec<u8> {
        (0..count).map(|_| self.next() as u8).collect()
    }

    /// Mostly a block of the disk, and else a place beside one, just past the end, or anywhere at all.
    fn offset(&mut self, block: u64) -> u64 {
        let on_a_block = self.below(DRIVE as u64 / block + 2) * block;
        match self.below(10) {
            0 => on_a_block + self.below(block),
            1 => u64::MAX - self.below(2 * block),
            2 => self.next(),
            _ => on_a_block,
        }
    }

    fn length(&mut self, block: u64) -> u32 {
        match self.below(12) {
            0 => self.next() as u32,
            1 => MAX_TRANSFER + self.below(2) as u32,
            2 => self.below(2 * block) as u32,
            _ => (self.below(20) * block) as u32,
        }
    }
}

fn option(random: &mut Random, client: Client) -> Client {
    let count = random.below(40) as usize;
    let data = random.bytes(count);
    match random.below(6) {
        0 => client.option(OPT_LIST, &data),
        1 => client.option(OPT_INFO, &data),
        2 => client.option(OPT_GO, &data),
        3 => client.option(random.next() as u32, &data),
        // A length that isn't the data's.
        4 => {
            let mut client = client.option(OPT_GO, &data);
            let at = client.0.len() - data.len() - 4;
            let length = random.next() as u32 >> random.below(32);
            client.0[at..at + 4].copy_from_slice(&length.to_be_bytes());
            client
        }
        _ => client,
    }
}

fn request(random: &mut Random, client: Client, block: u64) -> Client {
    let (offset, length) = (random.offset(block), random.length(block));
    let (flags, cookie) = (random.next() as u16, random.next());
    match random.below(20) {
        0 => client.request(flags, random.next() as u16, cookie, offset, length, &[]),
        1 => client.request(flags, CMD_TRIM, cookie, offset, length, &[]),
        2 => client.request(flags, CMD_FLUSH, cookie, offset, length, &[]),
        3 if random.below(4) == 0 => client.request(flags, CMD_DISC, cookie, offset, length, &[]),
        4..=8 => client.request(flags, CMD_READ, cookie, offset, length, &[]),
        9 if random.below(4) == 0 => {
            let mut client = client;
            let count = random.below(64) as usize;
            client.0.extend(random.bytes(count));
            client
        }
        // The data of one that is too long doesn't come: what follows is taken for it.
        _ => {
            let data = vec![random.next() as u8; if length <= 1 << 18 { length as usize } else { 0 }];
            client.request(flags, CMD_WRITE, cookie, offset, length, &data)
        }
    }
}

fn stream(random: &mut Random, block: u64) -> Client {
    let flags = if random.below(16) == 0 { random.next() as u32 } else { random.below(4) as u32 };
    let mut client = Client::default().flags(flags);
    for _ in 0..random.below(3) {
        client = option(random, client);
    }
    client = client.go();
    for _ in 0..random.below(24) {
        client = request(random, client, block);
    }
    if random.below(4) == 0 {
        let end = random.below(client.0.len() as u64 + 1) as usize;
        client.0.truncate(end);
    }
    client
}

#[test]
fn whatever_a_client_sends_the_server_ends_and_only_the_partitions_change() {
    for block in [512u32, 4096] {
        let in_blocks = |places: usize| (places * PLACE) as u64 / u64::from(block);
        let partitions = PARTS.iter().map(|&(start, places)| Partition {
            start: in_blocks(start),
            blocks: in_blocks(places),
            type_guid: [1; 16],
            guid: [2; 16],
            attributes: 0,
            name: String::new(),
        });
        let layout = Layout::new(block, [3; 16], partitions.collect()).unwrap();
        assert_eq!(layout.blocks() * u64::from(block), DRIVE as u64);
        let before = Random(u64::from(block)).bytes(DRIVE);
        let drive = Drive { bytes: RefCell::new(before.clone()), writes: Cell::new(0) };
        let disk = LayoutDevice::new(layout, drive);
        disk.show();
        let (mut done, mut closed, mut broken) = (0, 0, 0);
        for seed in 0..STREAMS {
            let sent = stream(&mut Random(seed), u64::from(block)).0;
            match serve(Cursor::new(sent), io::sink(), &disk) {
                Ok(Ended::Done) => done += 1,
                Ok(Ended::Closed) => closed += 1,
                Err(_) => broken += 1,
            }
            let now = disk.parts().bytes.borrow();
            let mut at = 0;
            for (start, places) in PARTS.into_iter().chain([(DRIVE / PLACE, 0)]) {
                let beside = at..start * PLACE;
                assert!(now[beside.clone()] == before[beside], "blocks of {block}, seed {seed}");
                at = (start + places) * PLACE;
            }
        }
        // It would prove nothing if they all ended the same way or wrote nothing.
        let counts = [done, closed, broken, disk.parts().writes.get()];
        assert!(counts.iter().all(|&count| count > 100), "blocks of {block}: {counts:?}");
        let now = disk.parts().bytes.borrow();
        for (start, places) in PARTS {
            let part = start * PLACE..(start + places) * PLACE;
            assert!(now[part.clone()] != before[part], "blocks of {block}: nothing was written at {start}");
        }
    }
}
