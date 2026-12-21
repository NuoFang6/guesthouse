//! Per-start shared key and mutual HMAC-SHA256 handshake for guest session helpers.
//!
//! Each helper launch mints a fresh 128-bit hex key stored with owner-only permissions
//! under the slot notes directory. Neither side sends the key over the wire; both prove
//! possession via nonces:
//! 1. Helper sends `<helper_nonce>`.
//! 2. Caller sends `<caller_nonce> <hmac("caller <helper_nonce> <caller_nonce>")>[ <extra>]`.
//! 3. Helper replies `<hmac("helper <caller_nonce> <helper_nonce>")>`.

use crate::context::Context;
use crate::random::random_hex;
use guesthouse_daemon::slot::Slot;
use rustix::fs::{FlockOperation, flock};
use sha2::{Digest, Sha256};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;

const NONCE_BYTES: usize = 16;
const MAX_LINE_BYTES: usize = 128;
const SHA256_BLOCK_LEN: usize = 64;

/// Location of a helper's per-start secret key file.
#[derive(Clone, Debug)]
pub struct HelperKey {
    path: PathBuf,
}

/// Exclusive lock serializing concurrent launches of the same guest helper.
pub struct StartHold {
    _file: File,
}

impl HelperKey {
    pub fn of(context: &Context, slot: Option<Slot>, helper: &str) -> Self {
        Self { path: context.notes_folder(slot).join(format!("{helper}.key")) }
    }

    pub fn in_file(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn read(&self) -> Option<String> {
        let content = fs::read_to_string(&self.path).ok()?;
        let trimmed = content.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    pub fn hold_starts(&self) -> io::Result<StartHold> {
        self.ensure_parent()?;
        let lock_path = self.path.with_extension("key.lock");
        let file = OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(lock_path)?;
        flock(&file, FlockOperation::LockExclusive)?;
        Ok(StartHold { _file: file })
    }

    pub fn keep(&self, value: &str) -> io::Result<()> {
        if !is_lower_hex(value, NONCE_BYTES) {
            return Err(io::Error::new(ErrorKind::InvalidData, "invalid helper key format"));
        }
        self.ensure_parent()?;
        let tmp = self.path.with_extension(format!("key.{}.{}.tmp", std::process::id(), random_hex::<4>()));
        let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        let res = writeln!(f, "{value}").and_then(|()| fs::rename(&tmp, &self.path));
        if res.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        res
    }

    fn ensure_parent(&self) -> io::Result<()> {
        match self.path.parent() {
            Some(dir) => DirBuilder::new().recursive(true).mode(0o700).create(dir),
            None => Ok(()),
        }
    }
}

fn is_lower_hex(s: &str, byte_len: usize) -> bool {
    s.len() == byte_len * 2 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn read_line_bounded(stream: &mut impl Read) -> io::Result<String> {
    let mut buf = Vec::with_capacity(96);
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte)? {
            0 => return Err(io::Error::new(ErrorKind::UnexpectedEof, "helper closed connection")),
            _ if byte[0] == b'\n' => break,
            _ if byte[0] == b'\r' => continue,
            _ => {
                if buf.len() >= MAX_LINE_BYTES {
                    return Err(io::Error::new(ErrorKind::InvalidData, "handshake line too long"));
                }
                buf.push(byte[0]);
            }
        }
    }
    String::from_utf8(buf).map_err(|_| io::Error::new(ErrorKind::InvalidData, "non-utf8 handshake line"))
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    if ab.len() != bb.len() {
        return false;
    }
    ab.iter().zip(bb).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn compute_hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; SHA256_BLOCK_LEN];
    if key.len() > SHA256_BLOCK_LEN {
        k_block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; SHA256_BLOCK_LEN];
    let mut opad = [0x5cu8; SHA256_BLOCK_LEN];
    for i in 0..SHA256_BLOCK_LEN {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let inner = Sha256::new().chain_update(ipad).chain_update(msg).finalize();
    Sha256::new().chain_update(opad).chain_update(inner).finalize().into()
}

fn hex_mac(key: &str, label: &str) -> String {
    let mac = compute_hmac_sha256(key.as_bytes(), label.as_bytes());
    let mut out = String::with_capacity(64);
    for b in mac {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Runs the caller side of the mutual HMAC-SHA256 handshake over `stream`.
pub fn prove(stream: &mut (impl Read + Write), key: &str, extra: Option<&str>) -> io::Result<()> {
    let auth_err = || io::Error::new(ErrorKind::ConnectionRefused, "helper authentication failed");
    let helper_nonce = read_line_bounded(stream)?;
    if !is_lower_hex(&helper_nonce, NONCE_BYTES) {
        return Err(auth_err());
    }
    let caller_nonce = random_hex::<NONCE_BYTES>();
    let tag = hex_mac(key, &format!("caller {helper_nonce} {caller_nonce}"));
    let reply = match extra {
        Some(tail) => format!("{caller_nonce} {tag} {tail}\n"),
        None => format!("{caller_nonce} {tag}\n"),
    };
    stream.write_all(reply.as_bytes())?;
    let expected = hex_mac(key, &format!("helper {caller_nonce} {helper_nonce}"));
    let received = read_line_bounded(stream)?;
    if !constant_time_eq(&received, &expected) {
        return Err(auth_err());
    }
    Ok(())
}

/// Server-side helper handshake used by tests and mock helpers.
pub mod stand_in {
    use super::*;
    use std::net::TcpStream;

    pub fn answer(stream: &mut TcpStream, key: &str) -> Option<Vec<String>> {
        let helper_nonce = random_hex::<NONCE_BYTES>();
        stream.write_all(format!("{helper_nonce}\n").as_bytes()).ok()?;
        let line = read_line_bounded(stream).ok()?;
        let parts: Vec<&str> = line.split(' ').collect();
        if parts.len() < 2 {
            return None;
        }
        let expected = hex_mac(key, &format!("caller {helper_nonce} {}", parts[0]));
        if !constant_time_eq(parts[1], &expected) {
            return None;
        }
        let reply = hex_mac(key, &format!("helper {} {helper_nonce}", parts[0]));
        stream.write_all(format!("{reply}\n").as_bytes()).ok()?;
        Some(parts[2..].iter().map(|s| (*s).to_owned()).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Scratch;
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::thread;

    const SAMPLE_KEY: &str = "aabbccddeeff00112233445566778899";

    #[test]
    fn hmac_matches_rfc4231_vectors() {
        let short = compute_hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        let short_hex: String = short.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(short_hex, "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");

        let long =
            compute_hmac_sha256(&[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First");
        let long_hex: String = long.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(long_hex, "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54");
    }

    #[test]
    fn key_persistence_rejects_bad_input_and_sets_private_mode() {
        let scratch = Scratch::new();
        let hk = HelperKey::in_file(scratch.path("notes/helper.key"));
        assert!(hk.keep("not-hex").is_err());
        assert!(hk.keep("abcd").is_err());
        hk.keep(SAMPLE_KEY).unwrap();
        assert_eq!(hk.read().as_deref(), Some(SAMPLE_KEY));
        let mode = fs::metadata(scratch.path("notes/helper.key")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn mutual_handshake_succeeds_with_matching_key_and_rejects_wrong_key() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            stand_in::answer(&mut s, SAMPLE_KEY)
        });
        let mut cli = std::net::TcpStream::connect(addr).unwrap();
        prove(&mut cli, SAMPLE_KEY, Some("hello")).unwrap();
        assert_eq!(srv.join().unwrap(), Some(vec!["hello".to_owned()]));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            stand_in::answer(&mut s, "00000000000000000000000000000000")
        });
        let mut cli = std::net::TcpStream::connect(addr).unwrap();
        assert!(prove(&mut cli, SAMPLE_KEY, None).is_err());
        assert!(srv.join().unwrap().is_none());
    }
}
