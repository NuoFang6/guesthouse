// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What a guest may send that isn't what its kernel would, and how much it may have kept for it.

use std::thread;

use super::super::super::pair;
use super::*;

/// A message with the length that it has.
fn message(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut message = Encoder::new(kind, 1);
    message.bytes(body);
    message.finish().unwrap()
}

fn version(most: u32, version: &str) -> Vec<u8> {
    let mut message = Encoder::new(msg::TVERSION, 0xffff);
    message.u32(most).str(version).unwrap();
    message.finish().unwrap()
}

/// What the session answers, each message apart, or that it's over.
fn told(session: &mut Session, data: &[u8]) -> Result<Vec<Vec<u8>>, Broken> {
    let mut replies = Vec::new();
    session.take(data, |reply| {
        replies.push(reply.to_vec());
        Ok(())
    })?;
    Ok(replies)
}

fn error_in(reply: &[u8]) -> Option<u32> {
    (reply[4] == msg::RLERROR).then(|| u32::from_le_bytes(reply[7..11].try_into().unwrap()))
}

#[test]
fn a_message_is_as_long_as_agreed_and_no_longer() {
    let shared = Shared::new();
    let start = || Session::new(Arc::clone(&shared.folders));
    for length in [0u32, 1, 6, LEAST_MESSAGE + 1, u32::MAX] {
        assert!(told(&mut start(), &[&length.to_le_bytes()[..], &[0; 3]].concat()).is_err(), "{length}");
    }
    let mut session = start();
    assert_eq!(
        told(&mut session, &version(8192, VERSION)).unwrap(),
        [{
            let mut reply = version(8192, VERSION);
            reply[4] += 1;
            reply
        }]
    );
    // As long as that comes to nothing but an error, and one more is the end.
    let long = |length: u32| {
        [&length.to_le_bytes()[..], &[msg::TSTATFS, 1, 0], &vec![9; length as usize - 7]].concat()
    };
    assert_eq!(error_in(&told(&mut session, &long(8192)).unwrap()[0]), Some(errno::EBADF));
    assert!(told(&mut session, &long(8193)).is_err());
    // More than is given, however much is asked for.
    let mut session = start();
    let reply = &told(&mut session, &version(u32::MAX, VERSION)).unwrap()[0];
    assert_eq!(reply[7..11], MOST_MESSAGE.to_le_bytes());
}

#[test]
fn nothing_goes_before_the_version() {
    let shared = Shared::new();
    let mut session = Session::new(Arc::clone(&shared.folders));
    assert!(told(&mut session, &message(msg::TSTATFS, &[0; 4])).is_err());
    let mut session = Session::new(Arc::clone(&shared.folders));
    // One that isn't known leaves everything as it is.
    let reply = &told(&mut session, &version(65536, "9P2000.u")).unwrap()[0];
    assert!(reply.ends_with(b"unknown"));
    assert!(told(&mut session, &message(msg::TSTATFS, &[0; 4])).is_err());
    let mut session = Session::new(Arc::clone(&shared.folders));
    assert_eq!(error_in(&told(&mut session, &version(100, VERSION)).unwrap()[0]), Some(Errno::EINVAL));
}

/// In whatever pieces it comes, as a socket doesn't keep messages apart.
#[test]
fn messages_come_in_any_pieces() {
    let shared = Shared::new();
    let mut attach = Encoder::new(msg::TATTACH, 1);
    attach.u32(0).u32(NOFID).str("nobody").unwrap().str("shared").unwrap().u32(0);
    let all = [version(65536, VERSION), attach.finish().unwrap(), message(msg::TSTATFS, &[0; 4])].concat();
    let whole = told(&mut Session::new(Arc::clone(&shared.folders)), &all).unwrap();
    assert_eq!(whole.iter().map(|reply| reply[4]).collect::<Vec<_>>(), [101, 105, 9]);
    for size in [1, 3, 5, 30] {
        let mut session = Session::new(Arc::clone(&shared.folders));
        let replies: Vec<_> = all.chunks(size).flat_map(|piece| told(&mut session, piece).unwrap()).collect();
        assert_eq!(replies[..2], whole[..2], "{size}");
        assert_eq!(replies.len(), 3);
    }
}

#[test]
fn there_is_a_most_of_what_a_guest_may_have() {
    let shared = Shared::new();
    fs::write(shared.inside.join("f"), "f").unwrap();
    let mut guest = shared.mounted("shared");
    let mut fids = vec![0];
    let refused = loop {
        let fid = guest.new_fid();
        match guest.walk(0, fid, &["f"]) {
            Ok(_) => fids.push(fid),
            refused => break errno(refused),
        }
    };
    assert_eq!((refused, fids.len()), (errno::EMFILE, MOST_FIDS));
    let opened = fids[1..].iter().take_while(|&&fid| guest.lopen(fid, open::O_RDONLY).is_ok()).count();
    assert_eq!(opened, MOST_FILES);
    assert_eq!(errno(guest.lopen(fids[MOST_FILES + 1], open::O_RDONLY)), errno::EMFILE);
    // What is given back can be had again.
    guest.clunk(fids[1]).unwrap();
    guest.lopen(fids[MOST_FILES + 1], open::O_RDONLY).unwrap();
    let session = guest.into_inner().session;
    assert_eq!((session.files, session.fids.len()), (MOST_FILES, MOST_FIDS - 1));
}

#[test]
fn a_path_has_an_end() {
    let shared = Shared::new();
    let mut guest = shared.mounted("shared");
    let name = "n".repeat(255);
    assert_eq!(errno(guest.mkdir(0, &"n".repeat(256), 0, 0)), errno::ENAMETOOLONG);
    let mut at = 0;
    let mut deep = 0;
    let refused = loop {
        match guest.mkdir(at, &name, 0o755, 0) {
            Ok(_) => deep += 1,
            refused => break errno(refused),
        }
        let next = guest.new_fid();
        guest.walk(at, next, &[&name]).unwrap();
        at = next;
    };
    assert_eq!((refused, deep), (errno::ENAMETOOLONG, LONGEST_PATH / 256));
}

/// A listing goes on where it was, and what it takes to keep is given back.
#[test]
fn a_listing_is_kept_only_for_as_long_as_it_is_open() {
    let shared = Shared::new();
    fs::write(shared.inside.join("f"), "f").unwrap();
    let mut guest = shared.mounted("shared");
    let fid = walked(&mut guest, "").unwrap();
    guest.lopen(fid, open::O_DIRECTORY).unwrap();
    assert_eq!(guest.readdir(fid, 0, 4096).unwrap().len(), 3);
    assert_eq!(guest.readdir(fid, 2, 4096).unwrap().len(), 1);
    assert_eq!(guest.readdir(fid, u64::MAX, 4096).unwrap(), []);
    assert_eq!(errno(guest.readdir(fid, 0, 10)), Errno::EINVAL, "not even one fits");
    guest.clunk(fid).unwrap();
    assert_eq!(guest.into_inner().session.listed, 0);
    assert_eq!(shared.folders[0].entries(&[], 10).unwrap_err(), Refused(errno::ENOMEM));
}

#[test]
fn what_would_lead_out_for_others_is_not_made() {
    let shared = Shared::new();
    fs::write(shared.inside.join("f"), "f").unwrap();
    let mut session = shared.mounted("shared").into_inner().session;
    let mut ask = |kind: u8, body: &[u8]| error_in(&told(&mut session, &message(kind, body)).unwrap()[0]);
    for kind in [more::TSYMLINK, more::TLINK, more::TMKNOD] {
        assert_eq!(ask(kind, &[0; 40]), Some(errno::EPERM));
    }
    assert_eq!(ask(more::TREADLINK, &[0; 4]), Some(Errno::EACCES));
    assert_eq!(ask(255, &[]), Some(errno::EOPNOTSUPP));
    assert_eq!(ask(msg::RLERROR, &[0; 4]), Some(errno::EOPNOTSUPP));
    assert_eq!(ask(more::TLOCK, &[0; 40]), None);
    assert_eq!(ask(more::TREMOVE, &[0; 4]), Some(errno::EOPNOTSUPP));
    assert_eq!(ask(msg::TSTATFS, &[0; 4]), Some(errno::EBADF), "it's let go of all the same");
    assert_eq!(fs::read_dir(&shared.inside).unwrap().count(), 1);
}

/// Real messages with bytes of them changed, by a fixed row of numbers. Nothing of that stops the program, and
/// nothing is done outside.
#[test]
fn garbage_is_answered_or_refused() {
    let shared = Shared::new();
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut random = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let name = |text: &str| [&(text.len() as u16).to_le_bytes()[..], text.as_bytes()].concat();
    let word = |number: u32| number.to_le_bytes().to_vec();
    let messages = [
        message(msg::TWALK, &[word(0), word(1), vec![2, 0], name("d"), name("f")].concat()),
        message(msg::TLOPEN, &[word(1), word(2)].concat()),
        message(msg::TLCREATE, &[word(1), name("new"), word(2), word(0o644), word(0)].concat()),
        message(msg::TWRITE, &[word(1), vec![0; 8], word(4), b"data".to_vec()].concat()),
        message(msg::TREAD, &[word(1), vec![0; 8], word(4096)].concat()),
        message(msg::TREADDIR, &[word(0), vec![0; 8], word(4096)].concat()),
        message(msg::TRENAMEAT, &[word(0), name("f"), word(0), name("g")].concat()),
        message(msg::TUNLINKAT, &[word(0), name("g"), word(0)].concat()),
        message(msg::TMKDIR, &[word(0), name("d"), word(0), word(0)].concat()),
        message(msg::TSETATTR, &[word(1), word(0x1ff), vec![0; 52]].concat()),
        message(msg::TGETATTR, &[word(1), vec![255; 8]].concat()),
        message(msg::TCLUNK, &word(1)),
    ];
    let (mut answered, mut over) = (0, 0);
    let mut session = shared.mounted("shared").into_inner().session;
    for _ in 0..20_000 {
        let mut message = messages[random() as usize % messages.len()].clone();
        let mut longer = false;
        for _ in 0..random() % 4 {
            // The length mostly stays, or nothing else would ever be looked at.
            let from = if random() % 32 == 0 { 0 } else { 4 };
            let at = from + random() as usize % (message.len() - from);
            message[at] = random() as u8;
            longer |= at < 4;
        }
        match told(&mut session, &message) {
            // The rest of a longer one would be the next few.
            Ok(replies) if !longer => answered += replies.len(),
            _ => {
                over += 1;
                session = shared.mounted("shared").into_inner().session;
            }
        }
    }
    assert!(answered > 10_000 && over > 10, "{answered} {over}");
    shared.outside_is_as_it_was();
}

/// Through the pipes, one connection after another.
#[test]
fn a_connection_ends_and_the_next_starts_anew() {
    let shared = Shared::new();
    let (vmm, own) = pair().unwrap();
    let folders = Arc::clone(&shared.folders);
    let serving = thread::spawn(move || serve(own, &folders));
    let mut data = Vec::new();
    let mut next = || {
        link::read(&vmm.from, &mut data).unwrap().map(|frame| (frame.kind, frame.connection, data.clone()))
    };
    let send = |kind, number, data: &[u8]| link::write(&vmm.to, kind, number, data).unwrap();

    // Before there is a connection nothing is answered.
    send(Kind::Data, 0, &version(8192, VERSION));
    send(Kind::Open, 1, &[]);
    send(Kind::Data, 1, &version(8192, VERSION));
    let (kind, number, reply) = next().unwrap();
    assert_eq!((kind, number, reply[4]), (Kind::Data, 1, msg::TVERSION + 1));
    send(Kind::Close, 1, &[]);
    send(Kind::Data, 1, &version(8192, VERSION));
    send(Kind::Open, 2, &[]);
    // Nothing of the one before is left, so this is too early, and the end of it.
    send(Kind::Data, 2, &message(msg::TSTATFS, &[0; 4]));
    assert_eq!(next().unwrap(), (Kind::Close, 2, Vec::new()));
    send(Kind::Data, 2, &version(8192, VERSION));
    send(Kind::Open, 3, &[]);
    send(Kind::Data, 3, &version(8192, VERSION));
    assert_eq!(next().unwrap().1, 3);
    drop(vmm.to);
    serving.join().unwrap().unwrap();
}
