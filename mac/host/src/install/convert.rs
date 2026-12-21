// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! A qcow2 disk image made into the raw disk a machine starts from, with QEMU itself: the Mac has
//! no `qemu-img`, and the app's QEMU is there. QEMU is run with no machine (the qtest accelerator,
//! which needs no JIT, so the app's signed QEMU runs it), the image and the raw file are block
//! nodes, and QMP's `blockdev-backup` copies one to the other: only the clusters the image holds
//! (`sync: top`), so the raw file, made sparse at the image's size first, keeps a hole for the
//! rest. Fedora's 5 GiB image takes 0.8 GB so.
//!
//! Fedora publishes its generic cloud image only as qcow2.

use crate::link::{connect_long, read_line, refused};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

/// How long QEMU has to open its socket, to answer one command, and to copy the whole image.
const SOCKET_WAIT: Duration = Duration::from_secs(10);
const ANSWER_WAIT: Duration = Duration::from_secs(30);
const COPY_WAIT: Duration = Duration::from_secs(20 * 60);
/// The longest line taken from QEMU's control socket.
const MOST_MESSAGE: usize = 1 << 20;

/// QEMU's command line for the copy: no machine, the qcow2 image read-only, QMP on `socket`.
pub fn qemu_args(source: &Path, socket: &Path) -> Vec<String> {
    let text = |path: &Path| path.display().to_string().replace(',', ",,");
    vec![
        "-M".into(),
        "none".into(),
        "-accel".into(),
        "qtest".into(),
        "-nodefaults".into(),
        "-display".into(),
        "none".into(),
        "-qmp".into(),
        format!("unix:{},server=on,wait=off", text(socket)),
        "-blockdev".into(),
        format!("driver=file,filename={},node-name=srcf,read-only=on", text(source)),
        "-blockdev".into(),
        "driver=qcow2,file=srcf,node-name=src,read-only=on".into(),
    ]
}

/// What in a qcow2 image's header makes QEMU open another file of the Mac by a path the image
/// chose, if anything does: a backing file, or an external data file (the header's incompatible
/// feature bit 2, from version 3). Either would put that file's bytes on the new disk, where the
/// guest reads them. The images taken here are whole in one file.
pub fn names_another_file(header: &[u8]) -> Option<&'static str> {
    let number = |at: usize, len: usize| {
        header
            .get(at..at + len)
            .map(|bytes| bytes.iter().fold(0u64, |sum, byte| (sum << 8) | u64::from(*byte)))
    };
    if number(8, 8)? != 0 || number(16, 4)? != 0 {
        return Some("a backing file");
    }
    if number(4, 4)? >= 3 && number(72, 8).is_none_or(|features| features & 0b100 != 0) {
        return Some("an external data file");
    }
    None
}

fn refuse_another_file(source: &Path) -> Result<(), String> {
    let mut header = Vec::new();
    File::open(source)
        .and_then(|file| io::Read::read_to_end(&mut io::Read::take(file, 104), &mut header))
        .map_err(|e| format!("Cannot read {}: {e}", source.display()))?;
    if header.len() < 20 {
        return Err(format!("{} is too short for a disk image.", source.display()));
    }
    match names_another_file(&header) {
        Some(what) => Err(format!(
            "{} names {what}. Guesthouse opens only images that are whole in one file.",
            source.display()
        )),
        None => Ok(()),
    }
}

/// The raw disk `target` from the qcow2 image `source`, as large as the image says, through the
/// QEMU at `qemu`, whose QMP socket is `socket` while it runs. `target` must not be there.
pub fn qcow2_to_raw(qemu: &Path, source: &Path, target: &Path, socket: &Path) -> Result<(), String> {
    if target.exists() {
        return Err(format!("{} is there already.", target.display()));
    }
    refuse_another_file(source)?;
    let _ = fs::remove_file(socket);
    let child = crate::environment::Child::Tool
        .command(qemu)
        .args(qemu_args(source, socket))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("QEMU could not be started: {e}"))?;
    let mut qemu = Running(child);
    let result = copy(&mut qemu, target, socket);
    let _ = fs::remove_file(socket);
    if result.is_err() {
        let _ = fs::remove_file(target);
    }
    result
}

/// Ends QEMU if it is still there when the copy is left, whichever way.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn copy(qemu: &mut Running, target: &Path, socket: &Path) -> Result<(), String> {
    let mut qmp = Qmp::connect(qemu, socket).map_err(|e| format!("QEMU's control socket: {e}"))?;
    let nodes = qmp.call("query-named-block-nodes", None)?;
    let size = nodes
        .as_array()
        .and_then(|nodes| nodes.iter().find(|node| node["node-name"] == "src"))
        .and_then(|node| node["image"]["virtual-size"].as_u64())
        .ok_or("QEMU did not say how large the image is.")?;
    // The backup wants two disks of one size.
    File::create(target)
        .and_then(|file| file.set_len(size))
        .map_err(|e| format!("Cannot make {}: {e}", target.display()))?;
    let unmap = |node: Value| {
        let mut node = node;
        node["discard"] = "unmap".into();
        node["detect-zeroes"] = "unmap".into();
        node
    };
    qmp.call(
        "blockdev-add",
        Some(unmap(json!({"driver": "file", "filename": target.display().to_string(), "node-name": "dstf"}))),
    )?;
    qmp.call("blockdev-add", Some(unmap(json!({"driver": "raw", "file": "dstf", "node-name": "dst"}))))?;
    qmp.call(
        "blockdev-backup",
        Some(json!({"job-id": "copy", "device": "src", "target": "dst", "sync": "top"})),
    )?;
    let until = Instant::now() + COPY_WAIT;
    loop {
        if Instant::now() > until {
            return Err("Making the disk took more than 20 minutes.".into());
        }
        let Some(message) = qmp.next(Duration::from_secs(5))? else {
            continue;
        };
        if message["event"] == "BLOCK_JOB_COMPLETED" {
            if let Some(error) = message["data"]["error"].as_str() {
                return Err(format!("The image could not be copied: {error}"));
            }
            break;
        }
    }
    let _ = qmp.call("quit", None);
    let _ = qemu.0.wait();
    Ok(())
}

/// One QMP conversation, with the events QEMU sends between answers.
struct Qmp {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
    /// What came of a line before a wait ran out, kept for the next read.
    pending: Vec<u8>,
}

impl Qmp {
    fn connect(qemu: &mut Running, socket: &Path) -> io::Result<Qmp> {
        let until = Instant::now() + SOCKET_WAIT;
        let stream = loop {
            match connect_long(socket) {
                Ok(stream) => break stream,
                Err(_) if Instant::now() < until && qemu.0.try_wait()?.is_none() => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(error) => {
                    let mut said = String::new();
                    if let Some(mut stderr) = qemu.0.stderr.take() {
                        let _ = io::Read::read_to_string(&mut stderr, &mut said);
                    }
                    return Err(if said.trim().is_empty() { error } else { refused(said.trim()) });
                }
            }
        };
        stream.set_read_timeout(Some(ANSWER_WAIT))?;
        let mut qmp = Qmp { reader: BufReader::new(stream.try_clone()?), stream, pending: Vec::new() };
        if !read_line(&mut qmp.reader)?.contains("\"QMP\"") {
            return Err(refused("no QMP greeting"));
        }
        qmp.call("qmp_capabilities", None).map_err(|e| refused(&e))?;
        Ok(qmp)
    }

    /// The next message, or none within `wait`.
    fn next(&mut self, wait: Duration) -> Result<Option<Value>, String> {
        self.stream.set_read_timeout(Some(wait)).map_err(|e| e.to_string())?;
        // What has come of a line when the wait runs out is kept for the next call, so the line
        // is read from the reader's own buffer and not by a call that would drop that part.
        loop {
            let held = match self.reader.fill_buf() {
                Ok([]) => return Err("QEMU closed its control socket.".into()),
                Ok(held) => held,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                    return Ok(None);
                }
                Err(error) => return Err(format!("QEMU's control socket: {error}")),
            };
            let end = held.iter().position(|byte| *byte == b'\n');
            let taken = end.map_or(held.len(), |at| at + 1);
            self.pending.extend_from_slice(&held[..taken]);
            self.reader.consume(taken);
            if self.pending.len() > MOST_MESSAGE {
                return Err("QEMU said a line longer than allowed.".into());
            }
            if end.is_some() {
                break;
            }
        }
        let line = std::mem::take(&mut self.pending);
        serde_json::from_slice(&line).map(Some).map_err(|e| format!("QEMU said something unreadable: {e}"))
    }

    /// Runs a command and returns what it answered, skipping events.
    fn call(&mut self, command: &str, arguments: Option<Value>) -> Result<Value, String> {
        let mut request = json!({"execute": command});
        if let Some(arguments) = arguments {
            request["arguments"] = arguments;
        }
        (&self.stream)
            .write_all(format!("{request}\r\n").as_bytes())
            .map_err(|e| format!("{command}: {e}"))?;
        let until = Instant::now() + ANSWER_WAIT;
        loop {
            match self.next(ANSWER_WAIT)? {
                Some(answer) if answer.get("return").is_some() => return Ok(answer["return"].clone()),
                Some(answer) if answer.get("error").is_some() => {
                    return Err(format!(
                        "{command}: {}",
                        answer["error"]["desc"].as_str().unwrap_or("refused")
                    ));
                }
                _ if Instant::now() > until => return Err(format!("{command}: QEMU did not answer.")),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qemu_runs_with_no_machine_and_no_jit_and_reads_the_image_only() {
        let args = qemu_args(Path::new("/d/Fedora,1.qcow2"), Path::new("/r/f/convert.sock"));
        let line = args.join(" ");
        assert!(line.starts_with("-M none -accel qtest -nodefaults -display none"));
        assert!(line.contains("-qmp unix:/r/f/convert.sock,server=on,wait=off"));
        // A comma in a path is doubled, as QEMU's options want it.
        assert!(line.contains("filename=/d/Fedora,,1.qcow2,node-name=srcf,read-only=on"));
        assert!(line.contains("driver=qcow2,file=srcf,node-name=src,read-only=on"));
    }

    /// With a real QEMU and image: `GH_QEMU=... GH_QCOW2=... cargo test real_image -- --ignored`.
    #[test]
    #[ignore]
    fn a_real_image_is_copied_whole_and_sparse() {
        let (Some(qemu), Some(image)) = (std::env::var_os("GH_QEMU"), std::env::var_os("GH_QCOW2")) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("gh-convert-real-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("disk.img");
        qcow2_to_raw(Path::new(&qemu), Path::new(&image), &target, &dir.join("s")).unwrap();
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata(&target).unwrap();
        eprintln!("{} bytes long, {} used", meta.len(), meta.blocks() * 512);
        assert!(meta.len() > 1 << 30 && meta.blocks() * 512 < meta.len());
        let mut head = [0u8; 512 + 8];
        io::Read::read_exact(&mut File::open(&target).unwrap(), &mut head).unwrap();
        assert_eq!(&head[512..520], b"EFI PART", "a GPT disk");
        let _ = fs::remove_dir_all(dir);
    }

    /// A qcow2 header of `version` with the fields that name another file set as given.
    fn header(version: u32, backing_offset: u64, backing_size: u32, incompatible: u64) -> Vec<u8> {
        let mut bytes = vec![0u8; 104];
        bytes[..4].copy_from_slice(b"QFI\xfb");
        bytes[4..8].copy_from_slice(&version.to_be_bytes());
        bytes[8..16].copy_from_slice(&backing_offset.to_be_bytes());
        bytes[16..20].copy_from_slice(&backing_size.to_be_bytes());
        bytes[72..80].copy_from_slice(&incompatible.to_be_bytes());
        bytes
    }

    #[test]
    fn an_image_that_names_another_file_is_refused_before_qemu_opens_it() {
        assert_eq!(names_another_file(&header(3, 0, 0, 0)), None);
        // Bits 0 and 1 (dirty, corrupt) name no file.
        assert_eq!(names_another_file(&header(3, 0, 0, 0b011)), None);
        assert_eq!(names_another_file(&header(2, 0, 0, 0)[..72]), None);
        assert_eq!(names_another_file(&header(3, 0x200, 17, 0)), Some("a backing file"));
        assert_eq!(names_another_file(&header(2, 0, 9, 0)), Some("a backing file"));
        assert_eq!(names_another_file(&header(3, 0, 0, 0b100)), Some("an external data file"));
        // A version 3 header cut before its feature bits cannot say it has none.
        assert_eq!(names_another_file(&header(3, 0, 0, 0)[..72]), Some("an external data file"));

        let dir = std::env::temp_dir().join(format!("gh-convert-ref-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let image = dir.join("image.qcow2");
        fs::write(&image, header(3, 0x200, 17, 0)).unwrap();
        let target = dir.join("disk.img");
        // The QEMU named does not exist: the refusal comes before it would be started.
        let error =
            qcow2_to_raw(Path::new("/nonexistent/qemu"), &image, &target, &dir.join("s")).unwrap_err();
        assert!(error.contains("a backing file"), "{error}");
        assert!(!target.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_target_that_is_there_is_not_written_over() {
        let dir = std::env::temp_dir().join(format!("gh-convert-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("disk.img");
        fs::write(&target, b"keep").unwrap();
        let error =
            qcow2_to_raw(Path::new("/nonexistent/qemu"), &dir.join("x.qcow2"), &target, &dir.join("s"))
                .unwrap_err();
        assert!(error.contains("there already"));
        assert_eq!(fs::read(&target).unwrap(), b"keep");
        let _ = fs::remove_dir_all(dir);
    }
}
