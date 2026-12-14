// SPDX-License-Identifier: GPL-2.0-or-later

use crate::inside;
use crate::{Access, Share, limit_quiet};
use std::fs;
use std::io::{self, Cursor};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

type Fields<'a> = &'a [(&'a str, &'a str)];

const KEY: &str = "k3y";
static COUNTER: AtomicU64 = AtomicU64::new(0);

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("gh-share-test-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.path(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, content).unwrap();
        p
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn sorted_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// One request, as the guest would send it, under the share's key.
fn request(method: &str, path: &str, fields: Fields, body: &[u8]) -> Vec<u8> {
    let keyed = |text: &str| text.replacen("http://x/", &format!("http://x/{KEY}/"), 1);
    let fields: Vec<(&str, String)> = fields.iter().map(|(name, value)| (*name, keyed(value))).collect();
    let fields: Vec<(&str, &str)> = fields.iter().map(|(name, value)| (*name, value.as_str())).collect();
    let path = if path.starts_with('/') { format!("/{KEY}{path}") } else { path.to_owned() };
    unkeyed(method, &path, &fields, body)
}

/// One request as it is written, with or without a key.
fn unkeyed(method: &str, path: &str, fields: Fields, body: &[u8]) -> Vec<u8> {
    let mut text = format!("{method} {path} HTTP/1.1\r\nHost: x\r\n");
    if !fields.iter().any(|(name, _)| *name == "Content-Length") {
        text += &format!("Content-Length: {}\r\n", body.len());
    }
    for (name, value) in fields {
        text += &format!("{name}: {value}\r\n");
    }
    [text.as_bytes(), b"\r\n", body].concat()
}

/// Sends requests to the share, and returns each reply's status and body.
fn dav(root: &Path, requests: &[Vec<u8>]) -> Vec<(u16, Vec<u8>)> {
    dav_as(root, Access::ReadWrite, requests)
}

fn dav_as(root: &Path, access: Access, requests: &[Vec<u8>]) -> Vec<(u16, Vec<u8>)> {
    let mut output = Vec::new();
    Share::new(root, KEY, access).unwrap().serve(Cursor::new(requests.concat()), &mut output).unwrap();
    let mut replies = Vec::new();
    let mut data = &output[..];
    while !data.is_empty() {
        let end = data.windows(4).position(|part| part == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&data[..end]).into_owned();
        data = &data[end + 4..];
        let code = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        let length = head.lines().find_map(|line| line.strip_prefix("Content-Length: "));
        let size: usize = if code == 204 {
            assert!(length.is_none());
            0
        } else {
            length.unwrap().parse().unwrap()
        };
        replies.push((code, data[..size].to_vec()));
        data = &data[size..];
    }
    replies
}

fn codes(root: &Path, requests: &[Vec<u8>]) -> Vec<u16> {
    dav(root, requests).into_iter().map(|reply| reply.0).collect()
}

fn get(path: &str) -> Vec<u8> {
    request("GET", path, &[], b"")
}

/// A shared folder, with links out of it and one inside it.
fn shared(scratch: &Scratch) -> PathBuf {
    let root = scratch.path("shared");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("hello.txt"), "hi").unwrap();
    let secret = scratch.write("secret.txt", "secret");
    symlink(&secret, root.join("leak.txt")).unwrap();
    symlink(scratch.root(), root.join("leak")).unwrap();
    symlink(root.join("hello.txt"), root.join("inside.txt")).unwrap();
    root
}

#[test]
fn files_and_listings_are_served() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    assert_eq!(dav(&root, &[get("/hello.txt")]), [(200, b"hi".to_vec())]);
    let replies = dav(&root, &[request("PROPFIND", "/", &[("Depth", "1")], b"")]);
    let listing = String::from_utf8_lossy(&replies[0].1);
    assert_eq!(replies[0].0, 207);
    assert!(listing.contains("hello.txt") && listing.contains("sub/"));
    assert!(!listing.contains("leak"), "a link out of the folder must not even show");
}

#[test]
fn nothing_outside_the_folder_can_be_read() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    for path in [
        "/../secret.txt",
        "/%2e%2e/secret.txt",
        "/sub/../../secret.txt",
        "/leak.txt",
        "/leak/secret.txt",
        "/..%5csecret.txt",
        "/%2e%2e%2fsecret.txt",
    ] {
        assert_eq!(dav(&root, &[get(path)]), [(404, Vec::new())], "{path} leads out of the folder");
    }
}

#[test]
fn nothing_outside_the_folder_can_be_changed() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let requests = [
        request("PUT", "/../out.txt", &[], b"x"),
        request("PUT", "/leak.txt", &[], b"x"),
        request("DELETE", "/leak.txt", &[], b""),
        request("DELETE", "/", &[], b""),
        request("MKCOL", "/../made", &[], b""),
        request("MOVE", "/hello.txt", &[("Destination", "http://x/../moved")], b""),
        request("MOVE", "/leak.txt", &[("Destination", "http://x/kept.txt")], b""),
        request("COPY", "/hello.txt", &[("Destination", "http://x/leak/copied")], b""),
    ];
    assert_eq!(codes(&root, &requests), [403; 8]);
    let names = sorted_names(&root);
    assert_eq!(names, ["hello.txt", "inside.txt", "leak", "leak.txt", "sub"]);
    assert_eq!(fs::read_to_string(scratch.path("secret.txt")).unwrap(), "secret");
}

#[test]
fn a_link_to_nowhere_outside_cannot_be_written_through() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    symlink(scratch.path("not-yet"), root.join("dangling")).unwrap();
    assert_eq!(codes(&root, &[request("PUT", "/dangling", &[], b"x")]), [403]);
    assert!(!scratch.path("not-yet").exists());
}

#[test]
fn a_loop_of_links_leads_nowhere() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    symlink(root.join("b"), root.join("a")).unwrap();
    symlink(root.join("a"), root.join("b")).unwrap();
    assert_eq!(codes(&root, &[get("/a")]), [404]);
}

#[test]
fn a_link_inside_the_folder_is_fine() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    assert_eq!(dav(&root, &[get("/inside.txt")]), [(200, b"hi".to_vec())]);
}

#[test]
fn a_copy_as_windows_makes_it_goes_through() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let requests = [
        request("MKCOL", "/new%20folder", &[], b""),
        request("PUT", "/new%20folder/f%C3%BC.txt", &[], b"data"),
        request("PROPPATCH", "/new%20folder/f%C3%BC.txt", &[], WINDOWS_PATCH),
        request("LOCK", "/new%20folder/f%C3%BC.txt", &[], b""),
        request("UNLOCK", "/new%20folder/f%C3%BC.txt", &[], b""),
        request("MOVE", "/new%20folder/f%C3%BC.txt", &[("Destination", "http://x/new%20folder/b.txt")], b""),
        request("COPY", "/new%20folder/b.txt", &[("Destination", "http://x/c.txt"), ("Overwrite", "F")], b""),
        request("COPY", "/hello.txt", &[("Destination", "http://x/c.txt"), ("Overwrite", "F")], b""),
        request("DELETE", "/new%20folder", &[], b""),
    ];
    assert_eq!(codes(&root, &requests), [201, 201, 207, 200, 204, 201, 201, 412, 204]);
    assert_eq!(fs::read_to_string(root.join("c.txt")).unwrap(), "data");
    assert!(!root.join("new folder").exists());
}

#[test]
fn the_simple_answers_are_right() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    assert_eq!(codes(&root, &[request("OPTIONS", "/", &[], b""), get("/gone")]), [200, 404]);
}

#[test]
fn what_follows_a_refusal_is_never_read() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let after = request("MKCOL", "/after", &[], b"");
    let too_long = ((256u64 << 10) + 1).to_string();
    let far_too_long = (1u64 << 62).to_string();
    for length in [too_long.as_str(), &far_too_long] {
        let first = request("PROPPATCH", "/hello.txt", &[("Content-Length", length)], b"");
        assert_eq!(codes(&root, &[first, after.clone()]), [413]);
    }
    let huge = "9".repeat(5000);
    for length in ["many", "-1", "0x10", "1_0", "", huge.as_str()] {
        for method in ["PUT", "PROPPATCH", "MKCOL"] {
            let first = request(method, "/bad.txt", &[("Content-Length", length)], b"");
            assert_eq!(codes(&root, &[first, after.clone()]), [400], "{length}");
        }
    }
    let body = vec![b'x'; 256 << 10];
    assert_eq!(
        codes(&root, &[request("PROPPATCH", "/hello.txt", &[], &body)]),
        [207],
        "the limit itself is fine"
    );
    assert!(!root.join("after").exists() && !root.join("bad.txt").exists());
}

#[test]
fn a_refused_put_does_not_leave_its_body_to_be_read_as_a_request() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let body = request("MKCOL", "/smuggled", &[], b"");
    let requests = [request("PUT", "/sub", &[], &body), get("/hello.txt")];
    assert_eq!(codes(&root, &requests), [403, 200]);
    assert!(!root.join("smuggled").exists());
}

#[test]
fn a_folder_cannot_be_copied_into_itself() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    assert_eq!(codes(&root, &[request("COPY", "/", &[("Destination", "http://x/sub/all")], b"")]), [403]);
    assert!(!root.join("sub/all").exists());
}

#[test]
fn a_copied_link_stays_a_link() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let copy = request("COPY", "/sub", &[("Destination", "http://x/other")], b"");
    fs::write(root.join("sub/file"), "x").unwrap();
    symlink("../hello.txt", root.join("sub/link")).unwrap();
    assert_eq!(codes(&root, &[copy]), [201]);
    assert!(root.join("other/link").is_symlink());
}

#[test]
fn a_client_that_asks_is_told_to_go_on() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let mut output = Vec::new();
    let put = request("PUT", "/new.txt", &[("Expect", "100-continue")], b"data");
    Share::new(&root, KEY, Access::ReadWrite).unwrap().serve(Cursor::new(put), &mut output).unwrap();
    assert!(output.starts_with(b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 201"));
}

#[test]
fn a_request_with_too_many_headers_is_dropped() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let mut request = b"GET /a.txt HTTP/1.1\r\n".to_vec();
    for number in 0..100_000 {
        request.extend(format!("X-Field-{number}: value\r\n").as_bytes());
    }
    request.extend(b"\r\n");
    assert!(dav(&root, &[request]).is_empty());
}

#[test]
fn a_request_with_too_many_header_bytes_is_dropped() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let mut request = b"GET /a.txt HTTP/1.1\r\n".to_vec();
    for _ in 0..40 {
        request.extend(format!("X-Field: {}\r\n", "a".repeat(10_000)).as_bytes());
    }
    request.extend(b"\r\n");
    assert!(dav(&root, &[request]).is_empty());
}

#[test]
fn a_path_checked_before_a_link_moved_in_stays_inside() {
    let scratch = Scratch::new();
    let root = scratch.path("outer/shared");
    fs::create_dir_all(root.join("x")).unwrap();
    fs::create_dir_all(root.join("d")).unwrap();
    symlink("..", root.join("d/l")).unwrap();
    let folder = inside::Folder::new(&root).unwrap();
    let checked = folder.path_of("/x/f").unwrap();
    fs::remove_dir(root.join("x")).unwrap();
    fs::rename(root.join("d/l"), root.join("x")).unwrap();
    folder.files.create(&checked).unwrap();
    assert!(!scratch.path("outer/f").exists(), "nothing may appear outside the folder");
    assert!(root.join("f").exists(), "the link's way up stops at the folder");
}

/// What the share answers, or `None` if it is still busy after a few seconds.
fn codes_in_time(root: &Path, requests: Vec<Vec<u8>>) -> Option<Vec<u16>> {
    let (sender, receiver) = std::sync::mpsc::channel();
    let root = root.to_owned();
    std::thread::spawn(move || sender.send(codes(&root, &requests)));
    receiver.recv_timeout(std::time::Duration::from_secs(5)).ok()
}

#[test]
fn only_regular_files_are_opened() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let fifo = root.join("pipe");
    assert!(Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    let requests = vec![
        request("PUT", "/pipe", &[], b"x"),
        request("COPY", "/pipe", &[("Destination", "http://x/copied")], b""),
        get("/pipe"),
        get("/hello.txt"),
    ];
    let answered = codes_in_time(&root, requests).expect("a pipe in the folder must not hold the connection");
    assert_eq!(answered[2..], [404, 200]);
    assert!(answered[..2].iter().all(|code| *code >= 400), "{answered:?}");
    assert!(!root.join("copied").exists());
}

#[test]
fn a_link_copied_or_moved_still_leads_inside_the_folder() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    fs::create_dir_all(root.join("sub/deep")).unwrap();
    symlink("../../hello.txt", root.join("sub/deep/link")).unwrap();
    let requests = [
        request("COPY", "/sub/deep/link", &[("Destination", "http://x/copied")], b""),
        request("MOVE", "/sub/deep/link", &[("Destination", "http://x/moved")], b""),
        request("COPY", "/sub", &[("Destination", "http://x/top")], b""),
        request("COPY", "/sub/deep/link", &[("Destination", "http://x/sub/deep/again")], b""),
        request("MOVE", "/sub", &[("Destination", "http://x/new%20sub")], b""),
    ];
    assert_eq!(codes(&root, &requests), [403, 403, 201, 201, 201]);
    assert!(
        fs::symlink_metadata(root.join("copied")).is_err()
            && fs::symlink_metadata(root.join("moved")).is_err()
    );
    assert_eq!(fs::read_to_string(root.join("new sub/deep/again")).unwrap(), "hi");
}

#[test]
fn a_folder_cannot_be_copied_into_itself_through_a_link() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    symlink("sub", root.join("alias")).unwrap();
    let copy = request("COPY", "/sub", &[("Destination", "http://x/alias/all")], b"");
    assert_eq!(codes_in_time(&root, vec![copy]), Some(vec![403]));
    assert!(!root.join("sub/all").exists());
}

#[test]
fn a_quiet_connection_ends() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let (ours, guest) = std::os::unix::net::UnixStream::pair().unwrap();
    limit_quiet(&ours, std::time::Duration::from_millis(200)).unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let ended =
            Share::new(&root, KEY, Access::ReadWrite).unwrap().serve(io::BufReader::new(&ours), &ours);
        sender.send(ended.is_ok())
    });
    let ended = receiver.recv_timeout(std::time::Duration::from_secs(5));
    assert_eq!(ended, Ok(true), "a connection that says nothing must end by itself");
    drop(guest);
}

#[test]
fn shared_socket_releases_an_idle_worker_after_the_last_response() {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let scratch = Scratch::new();
    let share = Share::new(&shared(&scratch), KEY, Access::ReadOnly).unwrap();
    let (ours, mut guest) = UnixStream::pair().unwrap();
    guest.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
    let worker = std::thread::spawn(move || share.serve_socket(&ours));
    guest.write_all(b"GET /k3y/hello.txt HTTP/1.1\r\n\r\n").unwrap();
    let response = io::read_to_string(guest).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK"));
    assert!(response.ends_with("hi"));
    worker.join().unwrap().unwrap();
}

#[test]
fn idle_connections_end_but_an_upload_can_pause_and_pipeline_another_request() {
    use std::io::{BufReader, Write};
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let scratch = Scratch::new();
    let root = shared(&scratch);
    let (ours, mut guest) = UnixStream::pair().unwrap();
    guest.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
    let share = Share::new(&root, KEY, Access::ReadWrite).unwrap();
    let worker = std::thread::spawn(move || {
        share.serve_inner(BufReader::new(&ours), &ours, Some((ours.as_fd(), Duration::from_millis(150))))
    });
    write!(guest, "PUT /k3y/slow HTTP/1.1\r\nContent-Length: 4\r\nExpect: 100-continue\r\n\r\n").unwrap();
    let mut reader = BufReader::new(&guest);
    let line = guesthouse_basics::capped_line::read_capped_line(&mut reader, 128).unwrap().unwrap();
    assert_eq!(line, "HTTP/1.1 100 Continue\r");
    std::thread::sleep(Duration::from_millis(350));
    write!(&guest, "dataGET /k3y/slow HTTP/1.1\r\n\r\n").unwrap();
    let response = io::read_to_string(reader).unwrap();
    assert!(response.contains("HTTP/1.1 201 Created"));
    assert!(response.contains("HTTP/1.1 200 OK"));
    assert!(response.ends_with("data"));
    worker.join().unwrap().unwrap();
}

#[test]
fn nothing_is_served_without_the_key() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let requests = [
        unkeyed("GET", "/hello.txt", &[], b""),
        unkeyed("GET", "/k3/hello.txt", &[], b""),
        unkeyed("GET", "/k3yy/hello.txt", &[], b""),
        unkeyed("GET", "http://x/hello.txt", &[], b""),
        unkeyed("PUT", "/hello.txt", &[], b"changed"),
        unkeyed("DELETE", "/sub", &[], b""),
        unkeyed("MKCOL", "/made", &[], b""),
        request("MOVE", "/hello.txt", &[("Destination", "/moved.txt")], b""),
        request("COPY", "/hello.txt", &[("Destination", "http://y/elsewhere/copied.txt")], b""),
    ];
    assert_eq!(codes(&root, &requests), [404, 404, 404, 404, 404, 404, 404, 403, 403]);
    let names = sorted_names(&root);
    assert_eq!(names, ["hello.txt", "inside.txt", "leak", "leak.txt", "sub"]);
    assert_eq!(fs::read_to_string(root.join("hello.txt")).unwrap(), "hi");
    let replies = dav(&root, &[unkeyed("PROPFIND", "/", &[("Depth", "1")], b"")]);
    let listing = String::from_utf8_lossy(&replies[0].1);
    assert_eq!(replies[0].0, 207);
    assert!(!listing.contains("hello") && !listing.contains("sub"), "{listing}");
}

#[test]
fn a_listing_gives_addresses_under_the_key() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let replies = dav(&root, &[request("PROPFIND", "/", &[("Depth", "1")], b"")]);
    let listing = String::from_utf8_lossy(&replies[0].1);
    assert!(listing.contains("<D:href>/k3y/</D:href>"), "{listing}");
    assert!(listing.contains("<D:href>/k3y/hello.txt</D:href>"), "{listing}");
    assert_eq!(
        dav(&root, &[unkeyed("GET", "http://10.0.2.4/k3y/hello.txt", &[], b"")]),
        [(200, b"hi".to_vec())]
    );
}

#[test]
fn a_read_only_share_refuses_every_change() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let requests = [
        request("PUT", "/hello.txt", &[], b"changed"),
        request("PUT", "/new.txt", &[], b"new"),
        request("DELETE", "/hello.txt", &[], b""),
        request("MKCOL", "/made", &[], b""),
        request("MOVE", "/hello.txt", &[("Destination", "http://x/moved.txt")], b""),
        request("COPY", "/hello.txt", &[("Destination", "http://x/copied.txt")], b""),
        request("PROPPATCH", "/hello.txt", &[], WINDOWS_PATCH),
        request("LOCK", "/locked.txt", &[], b""),
        request("LOCK", "/hello.txt", &[], b""),
        get("/hello.txt"),
        request("PROPFIND", "/", &[("Depth", "1")], b""),
    ];
    let answered: Vec<u16> =
        dav_as(&root, Access::ReadOnly, &requests).into_iter().map(|reply| reply.0).collect();
    assert_eq!(answered, [403, 403, 403, 403, 403, 403, 403, 403, 200, 200, 207]);
    let names = sorted_names(&root);
    assert_eq!(names, ["hello.txt", "inside.txt", "leak", "leak.txt", "sub"]);
    assert_eq!(fs::read_to_string(root.join("hello.txt")).unwrap(), "hi");
}

const WINDOWS_PATCH: &[u8] = br#"<D:propertyupdate xmlns:D="DAV:" xmlns:Z="urn:schemas-microsoft-com:">
<D:set><D:prop><Z:Win32LastModifiedTime>Sun, 06 Nov 1994 08:49:37 GMT</Z:Win32LastModifiedTime>
<Z:Win32LastAccessTime>1994-11-06T09:49:37Z</Z:Win32LastAccessTime></D:prop></D:set></D:propertyupdate>"#;

#[test]
fn windows_timestamp_patch_updates_the_file() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let patch = |path| request("PROPPATCH", path, &[], WINDOWS_PATCH);
    assert_eq!(codes(&root, &[patch("/inside.txt"), patch("/missing"), patch("/leak.txt")]), [207, 404, 403]);
    let metadata = fs::metadata(root.join("hello.txt")).unwrap();
    let seconds =
        |value: std::time::SystemTime| value.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    assert_eq!(seconds(metadata.modified().unwrap()), 784_111_777);
    assert_eq!(seconds(metadata.accessed().unwrap()), 784_115_377);
}

#[test]
fn a_patch_that_cannot_be_applied_is_still_acknowledged() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let before = fs::metadata(&root).unwrap().modified().unwrap();
    let patch = |path, body: &[u8]| request("PROPPATCH", path, &[], body);
    let bad_date =
        String::from_utf8_lossy(WINDOWS_PATCH).replace("Sun, 06 Nov 1994 08:49:37 GMT", "129876543210000000");
    let requests = [
        // The shared folder itself keeps its times, also through a link that leads to it.
        patch("/", WINDOWS_PATCH),
        patch("/inside.txt", bad_date.as_bytes()),
        patch("/inside.txt", b""),
        patch("/inside.txt", b"not xml"),
        patch("/missing", b"not xml"),
    ];
    assert_eq!(codes(&root, &requests), [207, 207, 207, 207, 404]);
    assert_eq!(fs::metadata(&root).unwrap().modified().unwrap(), before);
}

#[test]
fn listings_return_finite_depth_and_round_trip_quoted_names() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    scratch.write("shared/sub/ü &%.txt", "child");
    let list = |path, depth| request("PROPFIND", path, &[("Depth", depth)], b"");
    let replies = dav(&root, &[list("/", "0"), list("/", "1"), list("/sub/", "1"), list("/", "infinity")]);
    assert_eq!(replies.iter().map(|reply| reply.0).collect::<Vec<_>>(), [207, 207, 207, 403]);
    let xml = |index: usize| String::from_utf8_lossy(&replies[index].1);
    assert!(!xml(0).contains("hello.txt"));
    assert!(xml(1).contains("inside.txt") && !xml(1).contains("leak"));
    assert!(!xml(1).contains("%25.txt"));
    assert!(xml(2).contains("%20%26%25.txt</D:href>"));
    assert!(xml(2).contains("<D:getetag>W/\""));
    assert_eq!(dav(&root, &[get("/sub/%C3%BC%20%26%25.txt")])[0].1, b"child");
    assert_eq!(codes(&root, &[get("/sub%2f%C3%BC%20%26%25.txt")]), [404]);
}

#[test]
fn a_copy_onto_the_same_file_preserves_its_contents() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    fs::hard_link(root.join("hello.txt"), root.join("alias.txt")).unwrap();
    let copy = request("COPY", "/hello.txt", &[("Destination", "http://x/alias.txt")], b"");
    assert_eq!(codes(&root, &[copy]), [409]);
    assert_eq!(fs::read(root.join("hello.txt")).unwrap(), b"hi");
}

#[test]
fn ranges_and_head_use_the_size_from_the_open_file() {
    use std::io::{Seek, SeekFrom, Write};
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let mut file = fs::File::create(root.join("large")).unwrap();
    file.seek(SeekFrom::Start(1 << 32)).unwrap();
    file.write_all(b"abc").unwrap();
    let range = |path, value| request("GET", path, &[("Range", value)], b"");
    assert_eq!(
        dav(
            &root,
            &[
                range("/large", "bytes=4294967297-"),
                range("/large", "bytes=-1"),
                range("/large", "bytes=4294967299-"),
                range("/hello.txt", "bytes=0-0,1-1")
            ]
        ),
        [(206, b"bc".to_vec()), (206, b"c".to_vec()), (416, Vec::new()), (200, b"hi".to_vec())]
    );
    let mut out = Vec::new();
    let first = request("HEAD", "/large", &[("Range", "bytes=0-0")], b"");
    let second = range("/large", "bytes=4294967298-");
    Share::new(&root, KEY, Access::ReadWrite)
        .unwrap()
        .serve(Cursor::new([first, second].concat()), &mut out)
        .unwrap();
    let text = std::str::from_utf8(&out).unwrap();
    assert!(text.starts_with("HTTP/1.1 200 OK"));
    assert!(text.contains("Content-Length: 4294967299\r\n\r\nHTTP/1.1 206 Partial Content"));
    assert!(text.contains("Content-Range: bytes 4294967298-4294967298/4294967299"));
    assert!(text.ends_with("\r\n\r\nc"));
}

#[test]
fn request_framing_keeps_the_next_request_separate() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    for fields in
        [&[("Transfer-Encoding", "chunked")][..], &[("Content-Length", "0"), ("content-length", "0")][..]]
    {
        assert_eq!(codes(&root, &[request("PUT", "/bad", fields, b""), get("/hello.txt")]), [400]);
    }
    // A name with a space before its colon, or a line that is no header, must not hide a length.
    let spaced = request("PUT", "/bad", &[("Transfer-Encoding ", "chunked")], b"");
    assert_eq!(codes(&root, &[spaced, get("/hello.txt")]), [400]);
    let hidden = format!("PUT /{KEY}/bad HTTP/1.1\r\nX\r\nContent-Length: 4\r\n\r\nabcd").into_bytes();
    assert_eq!(codes(&root, &[hidden, get("/hello.txt")]), [400]);
    assert!(!root.join("bad").exists());
    let first = request("GET", "/hello.txt", &[], b"body");
    assert_eq!(codes(&root, &[first, get("/hello.txt")]), [200, 200]);
    let truncated = request("PUT", "/partial", &[("Content-Length", "2")], b"1");
    assert_eq!(codes(&root, &[truncated]), [400]);
}

#[test]
fn only_a_socket_counts_as_the_guests_connection() {
    let (ours, _theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    assert!(crate::server::is_socket(&ours));
    let scratch = Scratch::new();
    let root = shared(&scratch);
    assert!(!crate::server::is_socket(fs::File::open(root.join("hello.txt")).unwrap()));
}

#[test]
fn a_key_must_be_given() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    for key in ["", "a/b", "a b", "%41"] {
        assert!(Share::new(&root, key, Access::ReadWrite).is_err(), "{key:?}");
    }
    assert_eq!(Access::from_word("read-only"), Some(Access::ReadOnly));
    assert_eq!(Access::from_word(Access::ReadWrite.word()), Some(Access::ReadWrite));
    assert_eq!(Access::from_word(""), None);
}
