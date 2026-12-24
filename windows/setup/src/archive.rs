//! The files the installer carries, appended to its own exe:
//!
//!     [the exe] [stream 0] [stream 1] [index] [padding] [trailer]
//!
//! Each file's content is a blob, kept once however many paths have it (any shared files
//! in optional `ui` and `payload` are deduplicated). Stream 0 has optional `ui` blobs when provided,
//! and the remaining stream has the payload blobs; each is one XZ stream (LZMA2, preset 9, behind
//! the x86 branch filter), its blobs one after the other, ordered by file name so that alike files
//! sit together. The index (JSON) lists the streams with their blobs (size, SHA-256) and the two
//! sets of paths: `ui` (optional extra UI files) and `payload` (the install folder's files). Every
//! file unpacked is checked against its SHA-256 as it is written.
//!
//! The trailer is the last 32 bytes before a code signature, if the file is ever signed (a
//! signature is appended after everything, and the padding keeps the end 8-byte aligned so
//! signing adds nothing before it): "RMSETUP1", the index's offset and length, and the length
//! of the bare exe. The uninstaller is the exe, stream 0 and an index with the `ui` set only.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use lzma_rust2::{FilterType, XzOptions, XzReader, XzWriter};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MAGIC: &[u8; 8] = b"RMSETUP1";
const TRAILER: u64 = 32;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Index {
    pub version: String,
    pub streams: Vec<Stream>,
    pub ui: Vec<Entry>,
    pub payload: Vec<Entry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Stream {
    /// From the start of the file.
    pub offset: u64,
    pub packed: u64,
    pub blobs: Vec<Blob>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Blob {
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    /// Relative, with backslashes.
    pub path: String,
    pub sha256: String,
}

pub struct Archive {
    pub file: PathBuf,
    pub exe_len: u64,
    pub index: Index,
}

/// A file unpacked: where, how big, and its SHA-256.
#[derive(Clone, Debug)]
pub struct Unpacked {
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
}

fn damaged(what: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("the setup file is damaged or incomplete ({what}); download it again"),
    )
}

impl Archive {
    pub fn open(path: &Path) -> io::Result<Archive> {
        let mut file = File::open(path)?;
        let end = archive_end(&mut file)?;
        if end < TRAILER {
            return Err(damaged("too short"));
        }
        file.seek(SeekFrom::Start(end - TRAILER))?;
        let mut trailer = [0u8; TRAILER as usize];
        file.read_exact(&mut trailer)?;
        if &trailer[..8] != MAGIC {
            return Err(damaged("no archive"));
        }
        let word = |i: usize| u64::from_le_bytes(trailer[i..i + 8].try_into().unwrap());
        let (offset, len, exe_len) = (word(8), word(16), word(24));
        if offset + len > end || exe_len > offset || len > 64 << 20 {
            return Err(damaged("bad trailer"));
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut json = vec![0u8; len as usize];
        file.read_exact(&mut json)?;
        let index: Index = serde_json::from_slice(&json).map_err(|e| damaged(format!("index: {e}")))?;
        Ok(Archive { file: path.to_path_buf(), exe_len, index })
    }

    /// Whether the files to install have Guesthouse (`app\`).
    pub fn has_app(&self) -> bool {
        self.index.payload.iter().any(|e| e.path.eq_ignore_ascii_case(crate::product::APP_EXE))
    }

    /// Whether they have remoteman, for a Windows guest's screen: its host's installer, which the
    /// service runs in each Windows guest, and its viewer, which the app starts.
    pub fn has_screen(&self) -> bool {
        let has = |path: &str| self.index.payload.iter().any(|e| e.path.eq_ignore_ascii_case(path));
        has(crate::product::SCREEN_HOST_SETUP) && has(crate::product::VIEWER_EXE)
    }

    /// The bare exe, as `out`.
    pub fn write_exe(&self, out: &Path) -> io::Result<()> {
        let mut from = File::open(&self.file)?.take(self.exe_len);
        let mut to = BufWriter::new(File::create(out)?);
        io::copy(&mut from, &mut to)?;
        to.flush()
    }

    /// The uninstaller: the exe, the stream with the runtime, and an index with only that.
    pub fn write_uninstaller(&self, out: &Path) -> io::Result<()> {
        let mut source = File::open(&self.file)?;
        let mut to = BufWriter::new(File::create(out)?);
        io::copy(&mut (&mut source).take(self.exe_len), &mut to)?;
        let needed: std::collections::HashSet<&str> =
            self.index.ui.iter().map(|e| e.sha256.as_str()).collect();
        let mut streams = Vec::new();
        let mut at = self.exe_len;
        for stream in &self.index.streams {
            if !stream.blobs.iter().any(|b| needed.contains(b.sha256.as_str())) {
                continue;
            }
            source.seek(SeekFrom::Start(stream.offset))?;
            let copied = io::copy(&mut (&mut source).take(stream.packed), &mut to)?;
            if copied != stream.packed {
                return Err(damaged("a stream is cut short"));
            }
            streams.push(Stream { offset: at, packed: stream.packed, blobs: stream.blobs.clone() });
            at += stream.packed;
        }
        let index = Index {
            version: self.index.version.clone(),
            streams,
            ui: self.index.ui.clone(),
            payload: Vec::new(),
        };
        finish(&mut to, at, &index, self.exe_len)?;
        to.flush()
    }

    /// Unpacks `entries` under `dest`, checking each against its SHA-256. `each` hears each
    /// file's path as it is written.
    pub fn unpack(
        &self,
        entries: &[Entry],
        dest: &Path,
        each: &mut dyn FnMut(&str),
    ) -> io::Result<Vec<Unpacked>> {
        // Where each wanted blob goes.
        let mut wanted: HashMap<&str, Vec<&Entry>> = HashMap::new();
        for e in entries {
            wanted.entry(e.sha256.as_str()).or_default().push(e);
        }
        let mut done = Vec::new();
        let mut source = File::open(&self.file)?;
        for stream in &self.index.streams {
            let last = stream.blobs.iter().rposition(|b| wanted.contains_key(b.sha256.as_str()));
            let Some(last) = last else { continue };
            source.seek(SeekFrom::Start(stream.offset))?;
            let packed = BufReader::with_capacity(1 << 20, (&mut source).take(stream.packed));
            let mut xz = XzReader::new(packed, false);
            for blob in &stream.blobs[..=last] {
                let mut part = (&mut xz).take(blob.size);
                match wanted.get(blob.sha256.as_str()) {
                    None => {
                        let skipped = io::copy(&mut part, &mut io::sink())?;
                        if skipped != blob.size {
                            return Err(damaged("a stream is cut short"));
                        }
                    }
                    Some(paths) => {
                        let first = dest.join(&paths[0].path);
                        each(&paths[0].path);
                        let (size, sha) = write_checked(&mut part, &first)?;
                        if size != blob.size || sha != blob.sha256 {
                            let _ = std::fs::remove_file(&first);
                            return Err(damaged(format!("{} does not match", paths[0].path)));
                        }
                        done.push(Unpacked { path: first.clone(), size, sha256: sha });
                        for other in &paths[1..] {
                            let to = dest.join(&other.path);
                            each(&other.path);
                            let mut from = retry(|| File::open(&first), &first)?;
                            let (size, sha256) = write_checked(&mut from, &to)?;
                            done.push(Unpacked { path: to, size, sha256 });
                        }
                    }
                }
            }
        }
        if done.len() != entries.len() {
            return Err(damaged(format!("{} of {} files found", done.len(), entries.len())));
        }
        Ok(done)
    }
}

impl Archive {
    /// Reads every stream through and checks each blob against the index, writing nothing: what
    /// a signed copy is read back with on the signing PC, which isn't Windows. The total size.
    pub fn verify(&self) -> io::Result<u64> {
        let mut source = File::open(&self.file)?;
        let mut total = 0;
        for stream in &self.index.streams {
            source.seek(SeekFrom::Start(stream.offset))?;
            let packed = BufReader::with_capacity(1 << 20, (&mut source).take(stream.packed));
            let mut xz = XzReader::new(packed, false);
            for blob in &stream.blobs {
                let mut hash = Sha256::new();
                let size = io::copy(&mut (&mut xz).take(blob.size), &mut HashWriter(&mut hash))?;
                if size != blob.size || hex(&hash.finalize()) != blob.sha256 {
                    return Err(damaged("a file does not match its index"));
                }
                total += size;
            }
        }
        let blobs: std::collections::HashSet<&str> =
            self.index.streams.iter().flat_map(|s| s.blobs.iter().map(|b| b.sha256.as_str())).collect();
        if let Some(lost) =
            self.index.payload.iter().chain(&self.index.ui).find(|e| !blobs.contains(e.sha256.as_str()))
        {
            return Err(damaged(format!("{} has no content", lost.path)));
        }
        Ok(total)
    }
}

/// `--check FILE`: what a packed setup holds, each file read back, on any system. 0 when it
/// reads whole, 1 when not.
pub fn check_command(file: &Path) -> i32 {
    #[cfg(windows)]
    crate::system::attach_console();
    let checked = Archive::open(file).and_then(|archive| archive.verify().map(|bytes| (archive, bytes)));
    match checked {
        Ok((archive, bytes)) => {
            println!(
                "{}: version {}, {} files to install, {:.1} MB, each read back and matching its index",
                file.display(),
                archive.index.version,
                archive.index.payload.len(),
                bytes as f64 / 1_048_576.0
            );
            for entry in &archive.index.payload {
                println!("  {}  {}", entry.sha256, entry.path);
            }
            0
        }
        Err(e) => {
            println!("{}: {e}", file.display());
            1
        }
    }
}

/// Writes `from` to `path` (making its folder), returning its size and SHA-256 once it's on the disk, and no longer
/// only in Windows' memory, should the power go.
fn write_checked(from: &mut dyn Read, path: &Path) -> io::Result<(u64, String)> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = retry(|| create(path), path)?;
    let mut to = BufWriter::with_capacity(1 << 20, file);
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    let mut size = 0u64;
    loop {
        let n = from.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        to.write_all(&buffer[..n]).map_err(|e| in_path(e, path))?;
        size += n as u64;
    }
    to.flush().and_then(|()| to.get_ref().sync_all()).map_err(|e| in_path(e, path))?;
    Ok((size, hex(&hash.finalize())))
}

/// Opens `path` to be written anew. A program that runs from it can't be written over (Windows'
/// sharing violation, 32), but can be renamed: it goes aside and the new file takes its name, as
/// the guest tools' agent runs from the install folder while this replaces it. One that can't be
/// renamed either gives the first error. A file marked read-only can't be written over either, as
/// one copied from an install disc is: the mark is taken off, and the new file has none.
fn create(path: &Path) -> io::Result<File> {
    match File::create(path) {
        Err(e) if e.raw_os_error() == Some(32) && path.is_file() => match set_aside(path) {
            Ok(_) => File::create(path),
            Err(_) => Err(e),
        },
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied && writable_again(path) => File::create(path),
        other => other,
    }
}

/// Takes the read-only mark off the file at `path`. Whether there was one and it is off now.
fn writable_again(path: &Path) -> bool {
    let Ok(found) = std::fs::metadata(path) else { return false };
    let mut permissions = found.permissions();
    if !found.is_file() || !permissions.readonly() {
        return false;
    }
    // On Windows this is the read-only attribute and nothing else. Elsewhere only the tests run it.
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(path, permissions).is_ok()
}

/// What a file set aside is called: its name with `.old-` and a number, the same as
/// guest/windows/guest-tools.ps1 names the programs it sets aside, so either takes away the other's.
const SET_ASIDE: &str = ".old-";

/// Renames `path` to a name of its own beside it, and gives that name.
pub fn set_aside(path: &Path) -> io::Result<PathBuf> {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!("{SET_ASIDE}{}", stamp.as_nanos()));
    let aside = path.with_file_name(name);
    std::fs::rename(path, &aside)?;
    Ok(aside)
}

/// Deletes the files set aside in `dir` (not in its folders) once nothing runs them: those still
/// in use stay until a later run. How many went.
pub fn remove_set_aside(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((_, number)) = name.rsplit_once(SET_ASIDE) else { continue };
        let numbered = !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
        if numbered
            && entry.file_type().is_ok_and(|t| t.is_file())
            && std::fs::remove_file(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

/// A file that is held open for a moment (an antivirus scanning it) is tried again for a few
/// seconds before the error is given, naming the file.
pub fn retry<T>(mut f: impl FnMut() -> io::Result<T>, path: &Path) -> io::Result<T> {
    let mut tries = 0;
    loop {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) if tries < 15 && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Err(e) => return Err(in_path(e, path)),
        }
    }
}

fn in_path(e: io::Error, path: &Path) -> io::Error {
    let what = match e.raw_os_error() {
        Some(32 | 33) => "it is in use by another program".to_string(),
        Some(5) => "access is denied".to_string(),
        _ => e.to_string(),
    };
    io::Error::new(e.kind(), format!("{}: {what}", path.display()))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A file's size and SHA-256, read back from the disk.
pub fn hash_file(path: &Path) -> io::Result<(u64, String)> {
    let mut file = BufReader::with_capacity(1 << 20, File::open(path)?);
    let mut hash = Sha256::new();
    let size = io::copy(&mut file, &mut HashWriter(&mut hash))?;
    Ok((size, hex(&hash.finalize())))
}

struct HashWriter<'a>(&'a mut Sha256);
impl Write for HashWriter<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.update(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Where the archive ends: the end of the file, or where a code signature appended to it starts.
fn archive_end(file: &mut File) -> io::Result<u64> {
    let len = file.metadata()?.len();
    let mut head = vec![0u8; 4096.min(len as usize)];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut head)?;
    let u16_at = |i: usize| head.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |i: usize| head.get(i..i + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let Some(pe) = u32_at(0x3c).map(|v| v as usize) else { return Ok(len) };
    if head.get(pe..pe + 4) != Some(b"PE\0\0") {
        return Ok(len);
    }
    let optional = pe + 24;
    let directories = match u16_at(optional) {
        Some(0x20b) => optional + 112,
        Some(0x10b) => optional + 96,
        _ => return Ok(len),
    };
    // The fifth directory: the certificate table, a file offset and size.
    let (Some(offset), Some(size)) = (u32_at(directories + 4 * 8), u32_at(directories + 4 * 8 + 4)) else {
        return Ok(len);
    };
    if offset != 0 && size != 0 && offset as u64 + size as u64 == len {
        return Ok(offset as u64);
    }
    Ok(len)
}

/// The index, the padding and the trailer, after the streams (written up to `at`).
fn finish(to: &mut dyn Write, at: u64, index: &Index, exe_len: u64) -> io::Result<()> {
    let json = serde_json::to_vec(index).map_err(io::Error::other)?;
    to.write_all(&json)?;
    let end = at + json.len() as u64;
    let pad = (8 - (end + TRAILER) % 8) % 8;
    to.write_all(&vec![0u8; pad as usize])?;
    to.write_all(MAGIC)?;
    to.write_all(&at.to_le_bytes())?;
    to.write_all(&(json.len() as u64).to_le_bytes())?;
    to.write_all(&exe_len.to_le_bytes())?;
    Ok(())
}

// ---- Packing (the build) ----

/// A packed path, which has backslashes, as a path of the system the packer runs on.
fn native(rel: &str) -> PathBuf {
    if cfg!(windows) { PathBuf::from(rel) } else { PathBuf::from(rel.replace('\\', "/")) }
}

/// Every file under `root`, relative, with backslashes.
fn files_under(root: &Path) -> io::Result<Vec<String>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('/', "\\");
                out.push(rel);
            }
        }
    }
    out.sort();
    Ok(out)
}

pub struct PackReport {
    pub exe: u64,
    /// Per stream: files, bytes before, bytes packed.
    pub streams: Vec<(usize, u64, u64)>,
    pub total: u64,
    pub ui_files: usize,
    pub payload_files: usize,
    pub payload_bytes: u64,
}

/// Packs optional `runtime` and `payload` (the install folder's files) onto `exe`, as `out`.
/// A blob to pack: its size, a file that has it, and that file's name.
type Source = (u64, PathBuf, String);

/// What the tests pack with; the command packs with `pack_onto`.
#[cfg(test)]
pub fn pack(
    exe: &Path,
    runtime: Option<&Path>,
    payload: &Path,
    version: &str,
    out: &Path,
) -> io::Result<PackReport> {
    pack_onto(exe, runtime, Some(payload), version, out)
}

fn pack_onto(
    exe: &Path,
    runtime: Option<&Path>,
    payload: Option<&Path>,
    version: &str,
    out: &Path,
) -> io::Result<PackReport> {
    let mut blobs: BTreeMap<String, Source> = BTreeMap::new(); // by SHA-256
    let mut collect = |root: &Path| -> io::Result<Vec<Entry>> {
        let mut entries = Vec::new();
        for rel in files_under(root)? {
            let path = root.join(native(&rel));
            let (size, sha) = hash_file(&path)?;
            let name = rel.rsplit('\\').next().unwrap_or(&rel).to_ascii_lowercase();
            blobs.entry(sha.clone()).or_insert((size, path, name));
            entries.push(Entry { path: rel, sha256: sha });
        }
        Ok(entries)
    };
    let ui = if let Some(runtime) = runtime { collect(runtime)? } else { Vec::new() };
    let payload_entries = match payload {
        Some(payload) => {
            let entries = collect(payload)?;
            if !entries.iter().any(|e| e.path.eq_ignore_ascii_case("setup.ps1")) {
                return Err(io::Error::other(format!("{} has no setup.ps1", payload.display())));
            }
            entries
        }
        None => Vec::new(),
    };
    let in_ui: std::collections::HashSet<&str> = ui.iter().map(|e| e.sha256.as_str()).collect();
    // Alike files together: by name, then by where they come from.
    let mut order: Vec<(&String, &Source)> = blobs.iter().collect();
    order.sort_by(|a, b| (&a.1.2, &a.1.1).cmp(&(&b.1.2, &b.1.1)));
    let groups: [Vec<(&String, &Source)>; 2] = [
        order.iter().filter(|(sha, _)| in_ui.contains(sha.as_str())).cloned().collect(),
        order.iter().filter(|(sha, _)| !in_ui.contains(sha.as_str())).cloned().collect(),
    ];

    let exe_bytes = std::fs::read(exe)?;
    // An exe that already carries an archive is cut back to the bare exe.
    let exe_len = match Archive::open(exe) {
        Ok(a) => a.exe_len,
        Err(_) => exe_bytes.len() as u64,
    };
    let mut to = BufWriter::new(File::create(out)?);
    to.write_all(&exe_bytes[..exe_len as usize])?;
    let mut at = exe_len;
    let mut streams = Vec::new();
    let mut report = Vec::new();
    for group in groups {
        if group.is_empty() {
            continue;
        }
        let total: u64 = group.iter().map(|(_, b)| b.0).sum();
        let mut options = XzOptions::with_preset(9);
        options.prepend_pre_filter(FilterType::BcjX86, 0);
        let mut counter = Counter { inner: &mut to, count: 0 };
        let mut xz = XzWriter::new(&mut counter, options)?;
        let mut list = Vec::new();
        for (sha, (size, path, _)) in &group {
            let copied = io::copy(&mut BufReader::new(File::open(path)?), &mut xz)?;
            if copied != *size {
                return Err(io::Error::other(format!("{} changed while it was packed", path.display())));
            }
            list.push(Blob { sha256: (*sha).clone(), size: *size });
        }
        xz.finish()?;
        let packed = counter.count;
        streams.push(Stream { offset: at, packed, blobs: list });
        report.push((group.len(), total, packed));
        at += packed;
    }
    let index =
        Index { version: version.to_string(), streams, ui: ui.clone(), payload: payload_entries.clone() };
    finish(&mut to, at, &index, exe_len)?;
    to.flush()?;
    drop(to);
    // Read back, as the installer will.
    let check = Archive::open(out)?;
    if check.index.payload.len() != payload_entries.len() {
        return Err(io::Error::other("the packed file doesn't read back"));
    }
    let payload_bytes = payload_entries.iter().map(|e| blobs[&e.sha256].0).sum();
    Ok(PackReport {
        exe: exe_len,
        streams: report,
        total: std::fs::metadata(out)?.len(),
        ui_files: ui.len(),
        payload_files: payload_entries.len(),
        payload_bytes,
    })
}

struct Counter<'a, W: Write> {
    inner: &'a mut W,
    count: u64,
}
impl<W: Write> Write for Counter<'_, W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(b)?;
        self.count += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// `--pack`: the build's command. Prints what went where.
///
/// The program the files are packed onto is this one, or `--exe FILE`: a build of it for Windows,
/// which is how a setup is packed on another system.
pub fn pack_command(args: &crate::Args) -> i32 {
    #[cfg(windows)]
    crate::system::attach_console();
    let (Some(version), Some(out)) = (&args.version, &args.out) else { return pack_usage() };
    if args.payload.is_none() && !args.uninstaller {
        return pack_usage();
    }
    let exe = match &args.exe {
        Some(exe) => exe.clone(),
        None if cfg!(windows) => std::env::current_exe().expect("this exe"),
        None => {
            println!("--pack needs --exe FILE here: the setup program built for Windows");
            return 2;
        }
    };
    let started = std::time::Instant::now();
    match pack_onto(&exe, args.runtime.as_deref(), args.payload.as_deref(), version, out) {
        Ok(r) => {
            let mb = |b: u64| b as f64 / 1_048_576.0;
            println!(
                "packed {} in {:.0} s: {:.1} MB ({} bytes)",
                out.display(),
                started.elapsed().as_secs_f64(),
                mb(r.total),
                r.total
            );
            println!("  the program: {:.1} MB", mb(r.exe));
            let names: &[&str] = if r.ui_files == 0 {
                &["the files to install"]
            } else {
                &["the extra runtime files", "the rest of the files to install"]
            };
            for (i, (files, bytes, packed)) in r.streams.iter().enumerate() {
                println!(
                    "  {}: {files} files, {:.1} MB packed into {:.1} MB",
                    names.get(i).unwrap_or(&"more"),
                    mb(*bytes),
                    mb(*packed)
                );
            }
            println!(
                "  {} extra UI files; {} files to install, {:.1} MB",
                r.ui_files,
                r.payload_files,
                mb(r.payload_bytes)
            );
            0
        }
        Err(e) => {
            println!("packing failed: {e}");
            1
        }
    }
}

fn pack_usage() -> i32 {
    println!(
        "usage: guesthouse-setup --pack [--exe FILE] [--runtime DIR] --payload DIR --version V --out FILE"
    );
    println!(
        "       guesthouse-setup --pack --uninstaller [--exe FILE] [--runtime DIR] --version V --out FILE"
    );
    println!("       guesthouse-setup --check FILE");
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file set aside keeps its name with a number after it, beside where it was, and only such
    /// files go again: not the new one, not a file whose name only looks like one, not a folder.
    #[test]
    fn a_file_set_aside_goes_at_the_next_run() {
        let dir = std::env::temp_dir().join(format!("rm-aside-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("idd.old-1")).unwrap();
        let program = dir.join("guesthouse-guest.exe");
        std::fs::write(&program, b"running").unwrap();
        let aside = set_aside(&program).unwrap();
        assert!(!program.exists());
        assert_eq!(aside.parent(), Some(dir.as_path()));
        let name = aside.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("guesthouse-guest.exe.old-"), "{name}");
        std::fs::write(&program, b"new").unwrap();
        std::fs::write(dir.join("notes.old-first"), b"not one").unwrap();
        assert_eq!(remove_set_aside(&dir), 1);
        assert!(!aside.exists());
        assert_eq!(std::fs::read(&program).unwrap(), b"new");
        assert!(dir.join("notes.old-first").exists() && dir.join("idd.old-1").is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file an install disc's script copied into the install folder keeps the disc's read-only
    /// mark. It is written over all the same, and the new file is not read-only.
    #[test]
    fn a_read_only_file_is_written_over() {
        let dir = std::env::temp_dir().join(format!("read-only-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("setmode.ps1");
        std::fs::write(&script, b"from the disc").unwrap();
        let mut permissions = std::fs::metadata(&script).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&script, permissions).unwrap();
        create(&script).unwrap().write_all(b"from the setup").unwrap();
        assert_eq!(std::fs::read(&script).unwrap(), b"from the setup");
        assert!(!std::fs::metadata(&script).unwrap().permissions().readonly());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn tree(root: &Path, files: &[(&str, &[u8])]) {
        for (path, bytes) in files {
            let p = root.join(native(path));
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, bytes).unwrap();
        }
    }

    // Unpacking is Windows' part: the paths it writes have backslashes.
    #[cfg(windows)]
    #[test]
    fn packs_unpacks_and_carries_shared_files_once() {
        let dir = std::env::temp_dir().join(format!("rm-archive-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shared: Vec<u8> = (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect();
        tree(&dir.join("runtime"), &[("a.dll", &shared), (r"en-us\a.dll.mui", b"strings")]);
        tree(
            &dir.join("payload"),
            &[
                ("setup.ps1", b"param()"),
                ("host.exe", b"host"),
                (r"app\a.dll", &shared),
                (r"app\guesthouse-app.exe", b"app"),
            ],
        );
        tree(&dir, &[("stub.exe", b"MZ not really an exe")]);
        // Without remoteman's two sets there's no screen.
        let plain = dir.join("plain.exe");
        pack(&dir.join("stub.exe"), Some(&dir.join("runtime")), &dir.join("payload"), "9.9.9", &plain)
            .unwrap();
        assert!(!Archive::open(&plain).unwrap().has_screen());
        tree(
            &dir.join("payload"),
            &[
                (r"screen\remoteman-host-setup.exe", b"param()"),
                (r"viewer\remoteman.exe", b"viewer"),
                (r"viewer\a.dll", &shared),
            ],
        );
        let out = dir.join("setup.exe");
        let report =
            pack(&dir.join("stub.exe"), Some(&dir.join("runtime")), &dir.join("payload"), "9.9.9", &out)
                .unwrap();
        // The shared DLL is in the runtime's stream only, though the app and the viewer have it too.
        assert_eq!(report.streams.len(), 2);
        assert_eq!(report.streams[0].0, 2);
        assert_eq!(report.streams[1].0, 4);
        assert_eq!(std::fs::metadata(&out).unwrap().len() % 8, 0);

        let archive = Archive::open(&out).unwrap();
        assert_eq!(archive.index.version, "9.9.9");
        assert!(archive.has_app());
        assert!(archive.has_screen());
        assert_eq!(archive.exe_len, b"MZ not really an exe".len() as u64);
        let unpacked = archive.unpack(&archive.index.payload, &dir.join("into"), &mut |_| {}).unwrap();
        assert_eq!(unpacked.len(), 7);
        assert_eq!(std::fs::read(dir.join(r"into\app\a.dll")).unwrap(), shared);
        assert_eq!(std::fs::read(dir.join(r"into\viewer\a.dll")).unwrap(), shared);
        assert_eq!(std::fs::read(dir.join(r"into\screen\remoteman-host-setup.exe")).unwrap(), b"param()");
        assert_eq!(std::fs::read(dir.join(r"into\setup.ps1")).unwrap(), b"param()");

        let uninstaller = dir.join("uninstall.exe");
        archive.write_uninstaller(&uninstaller).unwrap();
        let small = Archive::open(&uninstaller).unwrap();
        assert!(small.index.payload.is_empty());
        assert_eq!(small.index.streams.len(), 1);
        small.unpack(&small.index.ui, &dir.join("ui"), &mut |_| {}).unwrap();
        assert_eq!(std::fs::read(dir.join(r"ui\en-us\a.dll.mui")).unwrap(), b"strings");
        archive.write_exe(&dir.join("bare.exe")).unwrap();
        assert_eq!(std::fs::read(dir.join("bare.exe")).unwrap(), b"MZ not really an exe");

        // A byte changed in a stream is found.
        let mut bytes = std::fs::read(&out).unwrap();
        let at = archive.index.streams[1].offset as usize + 40;
        bytes[at] ^= 0x55;
        std::fs::write(&out, &bytes).unwrap();
        let damaged = Archive::open(&out).unwrap();
        assert!(damaged.unpack(&damaged.index.payload, &dir.join("into2"), &mut |_| {}).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn packs_and_unpacks_without_runtime() {
        let dir = std::env::temp_dir().join(format!("rm-archive-noruntime-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // The product's own app, whichever product this is built as.
        tree(&dir.join("payload"), &[("setup.ps1", b"param()"), (crate::product::APP_EXE, b"app")]);
        tree(&dir, &[("stub.exe", b"MZ bare")]);
        let out = dir.join("setup.exe");
        let report = pack(&dir.join("stub.exe"), None, &dir.join("payload"), "1.0.0", &out).unwrap();
        assert_eq!(report.ui_files, 0);
        assert_eq!(report.streams.len(), 1);
        let archive = Archive::open(&out).unwrap();
        assert!(archive.index.ui.is_empty());
        assert!(archive.has_app());
        let uninstaller = dir.join("uninstall.exe");
        archive.write_uninstaller(&uninstaller).unwrap();
        let small = Archive::open(&uninstaller).unwrap();
        assert!(small.index.ui.is_empty());
        assert!(small.index.payload.is_empty());
        assert!(small.index.streams.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A setup signed after it was packed (a signature is appended, and the PE header's
    /// certificate table names it) still reads back whole; a byte changed in a file's stream
    /// does not.
    #[test]
    fn a_signed_setup_reads_back() {
        let dir = std::env::temp_dir().join(format!("rm-archive-signed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        tree(&dir.join("payload"), &[("setup.ps1", b"param()"), ("driver/pkg/a.dll", b"MZ driver")]);
        // A bare PE32+ header: the PE header at 0x40, an optional header of 240 bytes.
        let mut stub = vec![0u8; 0x200];
        stub[..2].copy_from_slice(b"MZ");
        stub[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        stub[0x40..0x44].copy_from_slice(b"PE\0\0");
        stub[0x40 + 20..0x40 + 22].copy_from_slice(&240u16.to_le_bytes());
        stub[0x58..0x5a].copy_from_slice(&0x20bu16.to_le_bytes());
        std::fs::write(dir.join("stub.exe"), &stub).unwrap();
        let out = dir.join("setup.exe");
        pack(&dir.join("stub.exe"), None, &dir.join("payload"), "2.0.0", &out).unwrap();
        let unsigned = Archive::open(&out).unwrap();
        assert_eq!(unsigned.verify().unwrap(), 7 + 9);

        let mut bytes = std::fs::read(&out).unwrap();
        let table = 0x58 + 112 + 4 * 8;
        let signature = vec![0xa5u8; 1024];
        let end = bytes.len() as u32;
        bytes[table..table + 4].copy_from_slice(&end.to_le_bytes());
        bytes[table + 4..table + 8].copy_from_slice(&(signature.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&signature);
        std::fs::write(&out, &bytes).unwrap();
        let signed = Archive::open(&out).unwrap();
        assert_eq!(signed.index.version, "2.0.0");
        assert_eq!(signed.index.payload.len(), 2);
        assert_eq!(signed.verify().unwrap(), 7 + 9);
        assert_eq!(check_command(&out), 0);

        let at = signed.index.streams[0].offset as usize + 30;
        bytes[at] ^= 0x55;
        std::fs::write(&out, &bytes).unwrap();
        assert!(Archive::open(&out).unwrap().verify().is_err());
        assert_eq!(check_command(&out), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
