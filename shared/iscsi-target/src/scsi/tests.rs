use super::*;

fn disk() -> DiskInfo {
    DiskInfo {
        block_size: 512,
        blocks: 1_856_929_792 + 2_099_200 + 2048,
        physical_exponent: 3,
        serial: "gh0001".into(),
        id: 0x0123_4567_89AB_CDEF,
    }
}

fn cdb(bytes: &[u8]) -> [u8; 16] {
    let mut cdb = [0u8; 16];
    cdb[..bytes.len()].copy_from_slice(bytes);
    cdb
}

fn data(command: Command) -> Vec<u8> {
    match command {
        Command::Reply(data) => data,
        other => panic!("not a reply: {other:?}"),
    }
}

#[test]
fn inquiry_says_a_disk_and_its_pages() {
    let standard = data(decode(&cdb(&[0x12, 0, 0, 0, 96]), &disk()));
    assert_eq!(standard.len(), 36);
    assert_eq!(standard[0], 0, "a direct-access block device");
    assert_eq!(&standard[8..16], b"ruxn    ");
    assert_eq!(&standard[16..32], b"Guesthouse drive");
    let pages = data(decode(&cdb(&[0x12, 1, 0x00, 0, 255]), &disk()));
    assert_eq!(pages, vec![0, 0, 0, 5, 0x00, 0x80, 0x83, 0xB0, 0xB1]);
    let serial = data(decode(&cdb(&[0x12, 1, 0x80, 0, 255]), &disk()));
    assert_eq!(&serial[4..], b"gh0001");
    let names = data(decode(&cdb(&[0x12, 1, 0x83, 0, 255]), &disk()));
    assert_eq!(&names[4..8], &[0x01, 0x03, 0x00, 0x08]);
    assert_eq!(names[8] >> 4, 3, "NAA locally assigned");
    assert_eq!(names[8..16], naa(disk().id));
    let spin = data(decode(&cdb(&[0x12, 1, 0xB1, 0, 255]), &disk()));
    assert_eq!(&spin[4..6], &[0, 1], "doesn't spin");
    assert_eq!(decode(&cdb(&[0x12, 1, 0xB2, 0, 255]), &disk()), Command::Check(INVALID_FIELD));
    assert_eq!(decode(&cdb(&[0x12, 0, 0x80, 0, 255]), &disk()), Command::Check(INVALID_FIELD));
}

#[test]
fn a_reply_is_cut_to_the_room_given() {
    assert_eq!(data(decode(&cdb(&[0x12, 0, 0, 0, 5]), &disk())).len(), 5);
}

#[test]
fn capacity_in_both_sizes() {
    let short = data(decode(&cdb(&[0x25]), &disk()));
    assert_eq!(&short[0..4], &((disk().blocks - 1) as u32).to_be_bytes());
    assert_eq!(&short[4..8], &[0, 0, 2, 0]);
    let huge = DiskInfo { blocks: 5_000_000_000, ..disk() };
    assert_eq!(data(decode(&cdb(&[0x25]), &huge)), vec![0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 2, 0]);
    let long = data(decode(&cdb(&[0x9E, 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 32]), &disk()));
    assert_eq!(u64::from_be_bytes(long[0..8].try_into().unwrap()), disk().blocks - 1);
    assert_eq!(u32::from_be_bytes(long[8..12].try_into().unwrap()), 512);
    assert_eq!(long[13], 3);
}

#[test]
fn reads_and_writes_in_each_size() {
    let disk = disk();
    assert_eq!(
        decode(&cdb(&[0x28, 0, 0, 0, 0x08, 0, 0, 0, 8]), &disk),
        Command::Read { lba: 2048, blocks: 8 }
    );
    assert_eq!(decode(&cdb(&[0x2A, 0, 0, 0, 0, 1, 0, 1, 0]), &disk), Command::Write { lba: 1, blocks: 256 });
    assert_eq!(decode(&cdb(&[0x08, 0, 0, 2, 0]), &disk), Command::Read { lba: 2, blocks: 256 });
    let mut read16 = cdb(&[0x88]);
    read16[2..10].copy_from_slice(&(disk.blocks - 4).to_be_bytes());
    read16[13] = 4;
    assert_eq!(decode(&read16, &disk), Command::Read { lba: disk.blocks - 4, blocks: 4 });
    read16[13] = 5;
    assert_eq!(decode(&read16, &disk), Command::Check(LBA_OUT_OF_RANGE));
    read16[2..10].copy_from_slice(&u64::MAX.to_be_bytes());
    assert_eq!(decode(&read16, &disk), Command::Check(LBA_OUT_OF_RANGE));
    assert_eq!(decode(&cdb(&[0x28, 0, 0, 0, 0, 0, 0, 0, 0]), &disk), Command::Good);
    let too_much = cdb(&[0xA8, 0, 0, 0, 0, 0, 0, 1, 0, 1]);
    assert_eq!(decode(&too_much, &disk), Command::Check(INVALID_FIELD));
}

#[test]
fn mode_pages_say_no_write_cache_and_change_nothing() {
    let all = data(decode(&cdb(&[0x1A, 0, 0x3F, 0, 255]), &disk()));
    assert_eq!(all[0] as usize, all.len() - 1);
    assert_eq!(all[2] & 0x80, 0, "not write protected");
    assert_eq!(&all[4..6], &[0x08, 0x12]);
    assert_eq!(all[6] & 0x04, 0, "no write cache");
    assert_eq!(&all[24..26], &[0x0A, 0x0A]);
    let long = data(decode(&cdb(&[0x5A, 0, 0x08, 0, 0, 0, 0, 0, 255]), &disk()));
    assert_eq!(u16::from_be_bytes([long[0], long[1]]) as usize, long.len() - 2);
    assert_eq!(&long[8..10], &[0x08, 0x12]);
    let changeable = data(decode(&cdb(&[0x1A, 0, 0x48, 0, 255]), &disk()));
    assert!(changeable[6..].iter().all(|&byte| byte == 0));
    assert_eq!(decode(&cdb(&[0x1A, 0, 0x1C, 0, 255]), &disk()), Command::Check(INVALID_FIELD));
}

#[test]
fn one_lun_and_unknown_commands_refused() {
    let luns = data(decode(&cdb(&[0xA0, 0, 0, 0, 0, 0, 0, 0, 0, 16]), &disk()));
    assert_eq!(luns, vec![0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(decode(&cdb(&[0x85]), &disk()), Command::Check(INVALID_OPCODE));
    assert_eq!(decode(&cdb(&[0x35]), &disk()), Command::Flush);
    assert_eq!(decode(&cdb(&[0x00]), &disk()), Command::Good);
}
