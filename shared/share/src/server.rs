// SPDX-License-Identifier: GPL-2.0-or-later
//! A small WebDAV server for the folder a machine shares with its guest.
//!
//! QEMU forwards connections through a private socket or a command's stdin and stdout.
//! Neither needs a TCP port on the host. Windows has a WebDAV client
//! built in, which works with no account and no change to the guest's security settings.
//!
//! The folder is served under the machine's share key, at `/KEY/`, and nothing is served without it:
//! a program in the guest that wasn't given the address gets no file. Windows' client sends no
//! password over plain HTTP, so the key is a part of the path. A read-only share refuses every
//! request that would change the folder.
//!
//! The guest isn't trusted: nothing here reaches outside the folder, links included.

use crate::anchored::{Child, Info};
use crate::http::{Request, reply};
use crate::inside::{Folder, url_path};
use crate::listing::{Listing, WINDOWS, etag, http_date, lock_body, proppatch_body};
use crate::{Access, MOST_QUIET};
use jiff::{Timestamp, civil::DateTime, tz::TimeZone};
use std::env;
use std::fs::FileTimes;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom, Write, copy};
use std::ops::RangeInclusive;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

/// Windows sends a few hundred bytes. This is the only body held whole.
const MOST_PROPPATCH: u64 = 256 << 10;
// Windows can leave over a hundred guestfwd connections idle each second.
// Each one owns a process. Only wait this long for the start of a request.
const FIRST_REQUEST: Duration = Duration::from_secs(2);
const IDLE_BETWEEN_REQUESTS: Duration = Duration::from_millis(500);
const UPLOAD_BUFFER: usize = 128 << 10;
const ALLOWED_METHODS: &str = "OPTIONS,GET,HEAD,PUT,DELETE,MKCOL,MOVE,COPY,PROPFIND,PROPPATCH,LOCK,UNLOCK";
const READ_ONLY_METHODS: &str = "OPTIONS,GET,HEAD,PROPFIND,LOCK,UNLOCK";
/// What changes the folder, which a read-only share refuses. A lock that would make a file is
/// refused there on its own.
const CHANGES: [&str; 6] = ["PUT", "DELETE", "MKCOL", "MOVE", "COPY", "PROPPATCH"];
const XML: &str = "application/xml; charset=\"utf-8\"";
/// There's no way to tell what kind a guest's file is, and a WebDAV client doesn't ask.
const ANY_FILE: &str = "application/octet-stream";
/// Locks are granted and not kept: one guest, one user.
const LOCK_TOKEN: &str = "opaquelocktoken:guesthouse";
const CLOSE: [(&str, &str); 1] = [("Connection", "close")];

/// Runs the stdin/stdout WebDAV server configured by `SHARE`, `SHARE_KEY`, and `SHARE_ACCESS`.
pub fn run_stdio() -> ExitCode {
    // Before the first word to it: QEMU's user network gives the command the guest's connection
    // as standard error too, where a message would land in the middle of an answer.
    if keep_errors_off_the_connection().is_err() {
        return ExitCode::FAILURE;
    }
    let Some(folder) = env::var_os("SHARE") else {
        eprintln!("SHARE must name the folder to share");
        return ExitCode::from(2);
    };
    let key = env::var("SHARE_KEY").unwrap_or_default();
    let Some(access) = env::var("SHARE_ACCESS").ok().as_deref().and_then(Access::from_word) else {
        eprintln!("SHARE_ACCESS must be read-write or read-only");
        return ExitCode::from(2);
    };
    if let Err(error) = limit_quiet(io::stdin(), MOST_QUIET) {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }
    let stdin = io::stdin();
    let reader = BufReader::with_capacity(UPLOAD_BUFFER, stdin.lock());
    let idle = is_socket(&stdin).then_some((stdin.as_fd(), FIRST_REQUEST));
    // stdout is line buffered. Send the headers and short listings together.
    // serve_inner flushes each response and Request::read flushes 100 Continue.
    let writer = io::BufWriter::with_capacity(16 * 1024, io::stdout().lock());
    match Share::new(folder.as_ref(), &key, access).and_then(|share| share.serve_inner(reader, writer, idle))
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// Whether this is a socket, as the guest's connection is.
pub(crate) fn is_socket(file: impl AsFd) -> bool {
    rustix::fs::fstat(&file)
        .is_ok_and(|about| rustix::fs::FileType::from_raw_mode(about.st_mode) == rustix::fs::FileType::Socket)
}

/// Standard error that is a socket goes nowhere from here on. One that is a terminal or a file,
/// as when the helper is run by hand, stays.
fn keep_errors_off_the_connection() -> io::Result<()> {
    if is_socket(io::stderr()) {
        let nowhere = std::fs::OpenOptions::new().write(true).open("/dev/null")?;
        rustix::stdio::dup2_stderr(&nowhere)?;
    }
    Ok(())
}

/// Ends the connection's reads and writes after `quiet` of silence. A connection that isn't a socket, such as a
/// pipe given by hand, is left as it is.
pub fn limit_quiet(connection: impl AsFd, quiet: Duration) -> io::Result<()> {
    use rustix::net::sockopt::{Timeout, set_socket_timeout};
    // The same for a write nobody reads, so a stalled client cannot hold the process either.
    for which in [Timeout::Recv, Timeout::Send] {
        match set_socket_timeout(&connection, which, Some(quiet)) {
            Err(rustix::io::Errno::NOTSOCK) => return Ok(()),
            done => done?,
        }
    }
    Ok(())
}

/// A read that ended because the connection was quiet for too long.
fn is_quiet(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
}

pub struct Share {
    folder: Folder,
    key: Vec<u8>,
    access: Access,
}

/// Compares every byte, so how long it takes says nothing of how much of the key was right.
fn same_key(given: &[u8], key: &[u8]) -> bool {
    given.len() == key.len()
        && given.iter().zip(key).fold(0, |differ, (one, other)| differ | (one ^ other)) == 0
}

impl Share {
    /// A share of `root` under `key`, which must not be empty.
    pub fn new(root: &Path, key: &str, access: Access) -> io::Result<Self> {
        if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "the share's key must be letters and digits",
            ));
        }
        Ok(Self { folder: Folder::new(root)?, key: key.as_bytes().to_vec(), access })
    }

    /// The path in the folder of a URL under the key, as a URL's path: `/KEY/a/b` is `/a/b`. `None`
    /// for one that isn't under the key.
    fn under_key(&self, target: &str) -> Option<String> {
        let raw = String::from_utf8(crate::inside::raw_url_path(target)).ok()?;
        let rest = raw.strip_prefix('/')?;
        let (first, after) = rest.split_once('/').unwrap_or((rest, ""));
        same_key(&url_path(first), &self.key).then(|| format!("/{after}"))
    }

    /// The key's part of every address the guest is given back.
    fn base(&self) -> Vec<u8> {
        [b"/".as_slice(), &self.key].concat()
    }

    /// Answers requests until the connection ends.
    pub fn serve(&self, input: impl BufRead, output: impl Write) -> io::Result<()> {
        self.serve_inner(input, output, None)
    }

    /// One connection from the shared Unix listener. Give each worker its
    /// own buffers and the same idle limits as the stdio fallback.
    pub fn serve_socket(&self, stream: &std::os::unix::net::UnixStream) -> io::Result<()> {
        self.serve_inner(
            BufReader::with_capacity(UPLOAD_BUFFER, stream),
            io::BufWriter::with_capacity(16 * 1024, stream),
            Some((stream.as_fd(), FIRST_REQUEST)),
        )
    }

    pub(crate) fn serve_inner(
        &self,
        mut input: impl BufRead,
        mut output: impl Write,
        mut idle: Option<(BorrowedFd<'_>, Duration)>,
    ) -> io::Result<()> {
        use rustix::net::sockopt::{Timeout, set_socket_timeout};
        loop {
            if let Some((socket, wait)) = idle {
                // Peek through the buffer so pipelined bytes are never lost. Keep the
                // full timeout for the remaining headers, uploads and all writes.
                set_socket_timeout(socket, Timeout::Recv, Some(wait))?;
                let first = input.fill_buf();
                set_socket_timeout(socket, Timeout::Recv, Some(MOST_QUIET))?;
                match first {
                    Ok([]) => return Ok(()),
                    Ok(_) => (),
                    Err(error) if is_quiet(&error) => return Ok(()),
                    Err(error) => return Err(error),
                }
            }
            let mut request = match Request::read(&mut input, &mut output) {
                Ok(Some(request)) => request,
                Ok(None) => return Ok(()),
                Err(error) if is_quiet(&error) => return Ok(()),
                Err(error) => return Err(error),
            };
            let keep_going = self.answer(&mut request, &mut input, &mut output)?;
            output.flush()?;
            // Shorten only the gap after a complete response. A newly spawned
            // guestfwd process still gets the full connection setup interval.
            if let Some((_, wait)) = &mut idle {
                *wait = (*wait).min(IDLE_BETWEEN_REQUESTS);
            }
            if !keep_going || request.close {
                return Ok(());
            }
        }
    }

    /// Says whether the connection can go on.
    fn answer(
        &self,
        request: &mut Request,
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> io::Result<bool> {
        if !request.length_is_valid() {
            reply(output, 400, b"", &CLOSE)?;
            return Ok(false);
        }
        let method = request.method.clone();
        if method == "OPTIONS" {
            self.options(request, input, output)?;
            return Ok(true);
        }
        let Some(target) = self.under_key(&request.target) else {
            request.discard_body(input)?;
            // A client may look at the server's own root before the address it was given.
            if method == "PROPFIND" && url_path(&request.target) == b"/" {
                let nothing = Info {
                    is_folder: true,
                    is_file: false,
                    size: 0,
                    modified: 0,
                    created: 0,
                    version: (0, 0, 0, 0),
                };
                let mut listing = Listing::new();
                listing.entry(nothing, b"/");
                reply(output, 207, listing.finish().as_bytes(), &[("Content-Type", XML)])?;
            } else {
                reply(output, 404, b"", &[])?;
            }
            return Ok(true);
        };
        request.target = target;
        if self.access == Access::ReadOnly && CHANGES.contains(&method.as_str()) {
            request.discard_body(input)?;
            reply(output, 403, b"", &[])?;
            return Ok(true);
        }
        match method.as_str() {
            "PROPFIND" => self.propfind(request, input, output)?,
            "PROPPATCH" => return self.proppatch(request, input, output),
            "HEAD" | "GET" => {
                request.discard_body(input)?;
                self.get(request, output, method == "GET")?;
            }
            "PUT" => return self.put(request, input, output),
            "DELETE" => self.delete(request, input, output)?,
            "MKCOL" => self.make_folder(request, input, output)?,
            "MOVE" => self.move_entry(request, input, output)?,
            "COPY" => self.copy_entry(request, input, output)?,
            "LOCK" => self.lock(request, input, output)?,
            "UNLOCK" => {
                request.discard_body(input)?;
                reply(output, 204, b"", &[])?;
            }
            _ => {
                reply(output, 501, b"", &CLOSE)?;
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn options(
        &self,
        request: &Request,
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> io::Result<()> {
        request.discard_body(input)?;
        let allowed = if self.access == Access::ReadOnly { READ_ONLY_METHODS } else { ALLOWED_METHODS };
        reply(output, 200, b"", &[("DAV", "1,2"), ("MS-Author-Via", "DAV"), ("Allow", allowed)])
    }

    fn propfind(
        &self,
        request: &Request,
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> io::Result<()> {
        request.discard_body(input)?;
        let files = &self.folder.files;
        let found =
            self.folder.followed_path_of(&request.target).and_then(|path| Some((files.info(&path)?, path)));
        let Some((info, path)) = found else {
            return reply(output, 404, b"", &[]);
        };
        let (base, href) = (self.base(), url_path(&request.target));
        let mut listing = Listing::new();
        listing.entry(info, &[base.as_slice(), &href].concat());
        if request.header("Depth").is_some_and(|depth| !matches!(depth, "0" | "1")) {
            return reply(
                output,
                403,
                b"<D:error xmlns:D=\"DAV:\"><D:propfind-finite-depth/></D:error>",
                &[("Content-Type", XML)],
            );
        }
        if info.is_folder && request.header("Depth") != Some("0") {
            let parent = href.strip_suffix(b"/").unwrap_or(&href);
            let mut child_href = [base.as_slice(), parent, b"/"].concat();
            let prefix = child_href.len();
            for (name, child) in files.children(&path)? {
                child_href.truncate(prefix);
                child_href.extend_from_slice(name.as_bytes());
                let info = match child {
                    Child::Entry(info) => Some(info),
                    Child::Link => self
                        .folder
                        .followed_path_of(&crate::inside::quote(&child_href[base.len()..]))
                        .and_then(|path| files.info(&path)),
                };
                if let Some(info) = info {
                    listing.entry(info, &child_href);
                }
            }
        }
        reply(output, 207, listing.finish().as_bytes(), &[("Content-Type", XML)])
    }

    /// Windows sets file times this way, and a refusal fails the whole copy.
    fn proppatch(
        &self,
        request: &Request,
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> io::Result<bool> {
        let length = request.length();
        if length > MOST_PROPPATCH {
            reply(output, 413, b"", &CLOSE)?;
            return Ok(false);
        }
        let mut body = Vec::new();
        input.by_ref().take(length).read_to_end(&mut body)?;
        if body.len() as u64 != length {
            reply(output, 400, b"", &CLOSE)?;
            return Ok(false);
        }
        let Some(path) = self.folder.followed_path_of(&request.target) else {
            reply(output, 403, b"", &[])?;
            return Ok(true);
        };
        // Windows fails the whole copy when this is refused, so what cannot be read or set is
        // skipped and the answer stays 207, as it was before the times were honoured.
        let document = std::str::from_utf8(&body).ok().and_then(|text| roxmltree::Document::parse(text).ok());
        let properties = document
            .iter()
            .map(roxmltree::Document::root_element)
            .filter(|root| root.has_tag_name(("DAV:", "propertyupdate")))
            .flat_map(|root| root.children())
            .filter(|node| node.has_tag_name(("DAV:", "set")))
            .flat_map(|node| node.children().filter(|node| node.has_tag_name(("DAV:", "prop"))))
            .flat_map(|node| node.children().filter(|prop| prop.tag_name().namespace() == Some(WINDOWS)));
        let mut names = Vec::new();
        let mut times = FileTimes::new();
        let mut change_times = false;
        for property in properties {
            let name = property.tag_name().name();
            match name {
                "Win32LastAccessTime" | "Win32LastModifiedTime" => {
                    if let Some(time) = property.text().and_then(windows_time) {
                        times = if name == "Win32LastAccessTime" {
                            times.set_accessed(time)
                        } else {
                            times.set_modified(time)
                        };
                        change_times = true;
                    }
                }
                // Acknowledge these for the Windows copy sequence as before. They have no
                // portable mapping to the file metadata supported by this helper.
                "Win32CreationTime" | "Win32FileAttributes" => {}
                _ => continue,
            }
            names.push(name);
        }
        let files = &self.folder.files;
        // The shared folder's own times are the user's, not the guest's.
        if change_times && !self.folder.is_root(&path) {
            match files.set_times(&path, times) {
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    reply_error(output, &error)?;
                    return Ok(true);
                }
                Err(error) => eprintln!("guesthouse-share: times not set: {error}"),
                Ok(()) => {}
            }
        } else if files.info(&path).is_none() {
            reply(output, 404, b"", &[])?;
            return Ok(true);
        }
        let href = [self.base(), crate::inside::raw_url_path(&request.target)].concat();
        let href = String::from_utf8_lossy(&href);
        reply(output, 207, proppatch_body(&href, &names).as_bytes(), &[("Content-Type", XML)])?;
        Ok(true)
    }

    fn get(&self, request: &Request, output: &mut impl Write, send: bool) -> io::Result<()> {
        let found =
            self.folder.followed_path_of(&request.target).and_then(|path| self.folder.files.read(&path).ok());
        let Some((mut file, info)) = found else {
            return reply(output, 404, b"", &[]);
        };
        let (modified, tag) = (http_date(info.modified), etag(info));
        let mut headers = vec![
            ("Content-Type", ANY_FILE),
            ("Last-Modified", &modified),
            ("ETag", &tag),
            ("Accept-Ranges", "bytes"),
        ];
        // The metadata ETag is weak. If-Range needs a strong validator, so fall back to a full GET.
        let range = request
            .header("Range")
            .filter(|_| send && request.header("If-Range").is_none())
            .and_then(|value| byte_range(value, info.size));
        let (status, size, content_range) = match range {
            Some(Ok(range)) => {
                let (start, end) = range.into_inner();
                file.seek(SeekFrom::Start(start))?;
                (206, end - start + 1, Some(format!("bytes {start}-{end}/{}", info.size)))
            }
            Some(Err(())) => {
                let value = format!("bytes */{}", info.size);
                return reply(output, 416, b"", &[("Content-Range", &value)]);
            }
            None => (200, info.size, None),
        };
        let length = size.to_string();
        headers.push(("Content-Length", &length));
        if let Some(value) = &content_range {
            headers.push(("Content-Range", value));
        }
        crate::http::headers(output, status, &headers)?;
        if send && copy(&mut file.take(size), output)? != size {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }

    fn put(&self, request: &Request, input: &mut impl BufRead, output: &mut impl Write) -> io::Result<bool> {
        let files = &self.folder.files;
        let Some(path) = self.folder.followed_path_of(&request.target) else {
            request.discard_body(input)?;
            reply(output, 403, b"", &[])?;
            return Ok(true);
        };
        let info = files.info(&path);
        if info.is_some_and(|info| !info.is_file) {
            request.discard_body(input)?;
            reply(output, 403, b"", &[])?;
            return Ok(true);
        }
        match files.create(&path) {
            Ok(mut file) => {
                let mut remaining = request.length();
                while remaining != 0 {
                    let buffer = input.fill_buf()?;
                    if buffer.is_empty() {
                        reply(output, 400, b"", &CLOSE)?;
                        return Ok(false);
                    }
                    let count = usize::try_from(remaining).unwrap_or(usize::MAX).min(buffer.len());
                    file.write_all(&buffer[..count])?;
                    input.consume(count);
                    remaining -= count as u64;
                }
                reply(output, if info.is_none() { 201 } else { 204 }, b"", &[])?;
            }
            Err(error) => {
                request.discard_body(input)?;
                reply_error(output, &error)?;
            }
        }
        Ok(true)
    }

    fn delete(&self, request: &Request, input: &mut impl BufRead, output: &mut impl Write) -> io::Result<()> {
        request.discard_body(input)?;
        let Some(path) = self.folder.path_of(&request.target).filter(|path| !self.folder.is_root(path))
        else {
            return reply(output, 403, b"", &[]);
        };
        answered(output, self.folder.files.remove(&path), 204)
    }

    fn make_folder(
        &self,
        request: &Request,
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> io::Result<()> {
        request.discard_body(input)?;
        let Some(path) = self.folder.path_of(&request.target) else { return reply(output, 403, b"", &[]) };
        answered(output, self.folder.files.make_folder(&path), 201)
    }

    fn destination(&self, request: &Request) -> Option<std::path::PathBuf> {
        let target = match request.header("Destination").filter(|text| !text.is_empty()) {
            Some(text) => self.under_key(text)?,
            None => request.target.clone(),
        };
        self.folder.path_of(&target).filter(|path| !self.folder.is_root(path))
    }

    fn move_entry(
        &self,
        request: &Request,
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> io::Result<()> {
        request.discard_body(input)?;
        let path = self.folder.path_of(&request.target).filter(|path| !self.folder.is_root(path));
        let (Some(path), Some(target)) = (path, self.destination(request)) else {
            return reply(output, 403, b"", &[]);
        };
        if !self.folder.links_stay_inside(&path, &target) {
            return reply(output, 403, b"", &[]);
        }
        let replaced = self.folder.files.info(&target).is_some();
        if replaced && request.header("Overwrite") == Some("F") {
            return reply(output, 412, b"", &[]);
        }
        answered(output, self.folder.files.rename(&path, &target), if replaced { 204 } else { 201 })
    }

    fn copy_entry(
        &self,
        request: &Request,
        input: &mut impl BufRead,
        output: &mut impl Write,
    ) -> io::Result<()> {
        request.discard_body(input)?;
        let (Some(path), Some(target)) = (self.folder.path_of(&request.target), self.destination(request))
        else {
            return reply(output, 403, b"", &[]);
        };
        // A folder copied into itself would go on until the disk was full. `copy` checks that again on
        // the folders themselves, links and all.
        let files = &self.folder.files;
        if target.starts_with(&path) && files.info(&path).is_some_and(|info| info.is_folder) {
            return reply(output, 403, b"", &[]);
        }
        if !self.folder.links_stay_inside(&path, &target) {
            return reply(output, 403, b"", &[]);
        }
        let replaced = files.info(&target).is_some();
        if replaced && request.header("Overwrite") == Some("F") {
            return reply(output, 412, b"", &[]);
        }
        answered(output, files.copy(&path, &target), if replaced { 204 } else { 201 })
    }

    fn lock(&self, request: &Request, input: &mut impl BufRead, output: &mut impl Write) -> io::Result<()> {
        request.discard_body(input)?;
        let Some(path) = self.folder.followed_path_of(&request.target) else {
            return reply(output, 403, b"", &[]);
        };
        let created = self.folder.files.info(&path).is_none();
        if created && self.access == Access::ReadOnly {
            return reply(output, 403, b"", &[]);
        }
        if created && let Err(error) = self.folder.files.touch(&path) {
            return reply_error(output, &error);
        }
        let token = format!("<{LOCK_TOKEN}>");
        let headers = [("Lock-Token", token.as_str()), ("Content-Type", XML)];
        reply(output, if created { 201 } else { 200 }, lock_body(LOCK_TOKEN).as_bytes(), &headers)
    }
}

fn windows_time(value: &str) -> Option<SystemTime> {
    let value = value.trim();
    let timestamp = value.parse::<Timestamp>().ok().or_else(|| {
        TimeZone::UTC.to_timestamp(DateTime::strptime("%a, %d %b %Y %H:%M:%S GMT", value).ok()?).ok()
    })?;
    SystemTime::try_from(timestamp).ok()
}

/// One byte range. Ignore unsupported units, multiple ranges, and malformed syntax.
fn byte_range(value: &str, size: u64) -> Option<Result<RangeInclusive<u64>, ()>> {
    let (unit, range) = value.split_once('=')?;
    if !unit.eq_ignore_ascii_case("bytes") || range.contains(',') {
        return None;
    }
    let (start, end) = range.split_once('-')?;
    let number = |text: &str| {
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        // A decimal beyond u64 is larger than any file this server can open.
        Some(text.parse::<u64>().unwrap_or(u64::MAX))
    };
    if start.is_empty() {
        let suffix = number(end)?;
        return Some(if suffix == 0 || size == 0 {
            Err(())
        } else {
            Ok(size.saturating_sub(suffix)..=size - 1)
        });
    }
    let start = number(start)?;
    let end = if end.is_empty() { u64::MAX } else { number(end)? };
    if end < start {
        return None;
    }
    Some(if start >= size { Err(()) } else { Ok(start..=end.min(size - 1)) })
}

/// What went wrong on the file system, in HTTP.
fn reply_error(output: &mut impl Write, error: &io::Error) -> io::Result<()> {
    let code = match error.kind() {
        ErrorKind::NotFound => 404,
        ErrorKind::PermissionDenied => 403,
        _ => 409,
    };
    reply(output, code, b"", &[])
}

fn answered(output: &mut impl Write, done: io::Result<()>, code: u16) -> io::Result<()> {
    match done {
        Ok(()) => reply(output, code, b"", &[]),
        Err(error) => reply_error(output, &error),
    }
}
