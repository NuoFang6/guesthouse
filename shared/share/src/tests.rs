// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0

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
    serve(&Share::new(root, KEY, access).unwrap(), requests)
}

fn serve(share: &Share, requests: &[Vec<u8>]) -> Vec<(u16, Vec<u8>)> {
    let mut output = Vec::new();
    share.serve(Cursor::new(requests.concat()), &mut output).unwrap();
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
fn copy_depth_selects_the_folder_or_its_whole_tree() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    scratch.write("shared/sub/nested/file", "data");
    let copy =
        |source, target, depth| request("COPY", source, &[("Destination", target), ("Depth", depth)], b"");
    let requests = [
        copy("/sub", "http://x/empty", "0"),
        copy("/sub", "http://x/full", "infinity"),
        copy("/hello.txt", "http://x/file", "0"),
        copy("/sub", "http://x/one", "1"),
        copy("/sub", "http://x/full", "0"),
    ];
    let statuses = codes(&root, &requests);
    assert_eq!(sorted_names(&root.join("empty")), Vec::<String>::new());
    assert_eq!(statuses, [201, 201, 201, 400, 409]);
    assert_eq!(fs::read(root.join("full/nested/file")).unwrap(), b"data");
    assert_eq!(fs::read(root.join("file")).unwrap(), b"hi");
    assert!(!root.join("one").exists());
}

#[test]
fn move_and_copy_need_a_destination() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    for method in ["MOVE", "COPY"] {
        let missing = request(method, "/hello.txt", &[], b"");
        let empty = request(method, "/hello.txt", &[("Destination", "")], b"");
        assert_eq!(codes(&root, &[missing, empty]), [400, 400], "{method}");
    }
    assert_eq!(fs::read(root.join("hello.txt")).unwrap(), b"hi");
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
fn directory_listing_limits_count_entries_and_the_complete_encoded_xml() {
    use crate::listing::Listing;
    let scratch = Scratch::new();
    scratch.write("folder/one", "1");
    scratch.write("folder/two", "2");
    let folder = inside::Folder::new(scratch.root()).unwrap();
    let files = &folder.files;
    let path = Path::new("folder");
    assert_eq!(files.children(path, 2).unwrap().len(), 2);
    assert!(matches!(files.children(path, 1), Err(e) if e.kind() == io::ErrorKind::FileTooLarge));

    let info = files.info(path).unwrap();
    let href = b"/folder & more";
    let mut listing = Listing::new();
    listing.entry(info, href, 1024).unwrap();
    let xml = listing.finish();
    let mut exact = Listing::new();
    assert_eq!(exact.entry(info, href, xml.len() - 1).unwrap_err().kind(), io::ErrorKind::FileTooLarge);
    exact.entry(info, href, xml.len()).unwrap();
    assert_eq!(exact.finish(), xml);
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
fn a_large_range_keeps_the_open_version_across_a_host_rename() {
    use guesthouse_basics::capped_line::read_capped_line;
    use std::io::{BufReader, Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let scratch = Scratch::new();
    let root = shared(&scratch);
    let original: Vec<u8> = (0..=255).cycle().take((1 << 20) + 37).collect();
    fs::write(root.join("download"), &original).unwrap();
    fs::write(root.join("saved"), b"new").unwrap();
    let share = Share::new(&root, KEY, Access::ReadOnly).unwrap();
    let (ours, mut guest) = UnixStream::pair().unwrap();
    guest.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
    let worker = std::thread::spawn(move || share.serve_socket(&ours));
    guest.write_all(&request("GET", "/download", &[("Range", "bytes=7-")], b"")).unwrap();
    let mut reader = BufReader::new(&guest);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        headers.push_str(&read_capped_line(&mut reader, 1024).unwrap().unwrap());
        headers.push('\n');
    }
    assert!(headers.starts_with("HTTP/1.1 206 "));
    assert!(headers.contains(&format!("Content-Length: {}\r\n", original.len() - 7)));
    fs::rename(root.join("saved"), root.join("download")).unwrap();
    (&guest).write_all(&request("GET", "/download", &[("Connection", "close")], b"")).unwrap();
    let mut body = vec![0; original.len() - 7];
    reader.read_exact(&mut body).unwrap();
    assert_eq!(body.as_slice(), &original[7..]);
    let next = io::read_to_string(reader).unwrap();
    assert!(next.starts_with("HTTP/1.1 200 OK") && next.ends_with("\r\n\r\nnew"));
    worker.join().unwrap().unwrap();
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

#[test]
fn names_only_a_mac_gives_a_meaning_lead_nowhere() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    // A file's other fork and its attributes are reached through names under the file on a Mac.
    let fork = Command::new("xattr")
        .args(["-w", "com.apple.ResourceFork", "fork"])
        .arg(root.join("hello.txt"))
        .status()
        .is_ok_and(|status| status.success());
    for path in [
        "/hello.txt/..namedfork/rsrc",
        "/hello.txt/..namedfork/data",
        "/hello.txt/rsrc",
        "/hello.txt/",
        "/hello.txt/.",
        "/hello.txt%00.png",
        "/%00",
        "/sub%2f..%2f..%2fsecret.txt",
        "/%252e%252e/secret.txt",
        "/%2e%2e%5csecret.txt",
        "/sub/%2e%2e/%2e%2e/secret.txt",
        "/.%2e/secret.txt",
        "/leak%2fsecret.txt",
    ] {
        let replies = dav(&root, &[get(path), request("PUT", path, &[], b"changed")]);
        let codes: Vec<u16> = replies.iter().map(|reply| reply.0).collect();
        if path == "/hello.txt/" || path == "/hello.txt/." {
            // The same file, as a trailing slash names nothing more.
            assert_eq!(codes, [200, 204], "{path}");
            fs::write(root.join("hello.txt"), "hi").unwrap();
            continue;
        }
        assert!(matches!(codes[..], [404, 403 | 404 | 409]), "{path} answered {codes:?}");
    }
    assert_eq!(fs::read_to_string(scratch.path("secret.txt")).unwrap(), "secret");
    assert_eq!(fs::read_to_string(root.join("hello.txt")).unwrap(), "hi");
    if fork {
        let kept = Command::new("xattr")
            .args(["-p", "com.apple.ResourceFork"])
            .arg(root.join("hello.txt"))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&kept.stdout).trim(), "fork");
    }
    assert_eq!(sorted_names(&root), ["hello.txt", "inside.txt", "leak", "leak.txt", "sub"]);
}

#[test]
fn a_deleted_or_overwritten_tree_leaves_what_its_links_point_at() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    scratch.write("outside/kept.txt", "kept");
    scratch.write("shared/tree/file.txt", "new");
    scratch.write("shared/old/deep/file.txt", "old");
    symlink(scratch.path("outside"), root.join("old/out")).unwrap();
    symlink(scratch.path("secret.txt"), root.join("old/file.txt")).unwrap();
    // A copy onto a tree that holds a link where a file would go: the link is not written through.
    let copy = request("COPY", "/tree", &[("Destination", "http://x/old")], b"");
    assert_eq!(codes(&root, &[copy]), [409]);
    assert_eq!(fs::read_to_string(scratch.path("secret.txt")).unwrap(), "secret");
    assert_eq!(codes(&root, &[request("DELETE", "/old", &[], b"")]), [204]);
    assert!(!root.join("old").exists());
    assert_eq!(fs::read_to_string(scratch.path("outside/kept.txt")).unwrap(), "kept");
    assert_eq!(fs::read_to_string(scratch.path("secret.txt")).unwrap(), "secret");
}

#[test]
fn methods_this_server_does_not_know_change_nothing() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    for method in ["POST", "PATCH", "TRACE", "CONNECT", "put", "Delete", "MKCALENDAR", "BMOVE"] {
        for access in [Access::ReadWrite, Access::ReadOnly] {
            let sent = request(method, "/hello.txt", &[("Destination", "http://x/gone.txt")], b"");
            assert_eq!(dav_as(&root, access, &[sent]), [(501, Vec::new())], "{method}");
        }
    }
    assert_eq!(sorted_names(&root), ["hello.txt", "inside.txt", "leak", "leak.txt", "sub"]);
    assert_eq!(fs::read_to_string(root.join("hello.txt")).unwrap(), "hi");
}

#[test]
fn a_body_with_no_stated_length_is_refused_and_the_connection_ends() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let chunked = request(
        "PUT",
        "/hello.txt",
        &[("Transfer-Encoding", "chunked"), ("Content-Length", "0")],
        b"7\r\nchanged\r\n0\r\n\r\n",
    );
    let smuggled = request("DELETE", "/hello.txt", &[], b"");
    for first in [
        chunked,
        request("PUT", "/hello.txt", &[("Content-Length", "-1")], b""),
        request("PUT", "/hello.txt", &[("Content-Length", "1, 1")], b"x"),
        request("PUT", "/hello.txt", &[("Content-Length", "0x10")], b"x"),
        request("PUT", "/hello.txt", &[("Content-Length", "99999999999999999999")], b"x"),
        request("PUT", "/hello.txt", &[("Content-Length", "1"), ("content-length", "1")], b"x"),
    ] {
        assert_eq!(codes(&root, &[first, smuggled.clone()]), [400]);
        assert_eq!(fs::read_to_string(root.join("hello.txt")).unwrap(), "hi");
    }
    // A request line past the limit ends the connection with no answer at all.
    let long = get(&format!("/{}", "a".repeat(70_000)));
    let mut output = Vec::new();
    let share = Share::new(&root, KEY, Access::ReadWrite).unwrap();
    assert!(share.serve(Cursor::new([long, smuggled].concat()), &mut output).is_err());
    assert!(output.is_empty() && root.join("hello.txt").exists());
}

#[test]
fn a_patch_of_nothing_but_elements_is_not_held_as_a_tree() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let before = fs::metadata(root.join("hello.txt")).unwrap().modified().unwrap();
    // As deep and as wide as the size limit allows, with a real property at the end of each.
    let set = "<D:set><D:prop><Z:Win32LastModifiedTime>Sun, 06 Nov 1994 08:49:37 GMT\
               </Z:Win32LastModifiedTime></D:prop></D:set>";
    let open = "<D:propertyupdate xmlns:D=\"DAV:\" xmlns:Z=\"urn:schemas-microsoft-com:\">";
    let deep = format!("{open}{}{}{set}</D:propertyupdate>", "<a>".repeat(35_000), "</a>".repeat(35_000));
    let wide = format!("{open}{}{set}</D:propertyupdate>", "<a/>".repeat(60_000));
    for body in [deep, wide] {
        assert!(body.len() < 256 << 10);
        let replies = dav(&root, &[request("PROPPATCH", "/hello.txt", &[], body.as_bytes())]);
        assert_eq!(replies[0].0, 207);
        assert!(!String::from_utf8_lossy(&replies[0].1).contains("Win32LastModifiedTime"));
    }
    assert_eq!(fs::metadata(root.join("hello.txt")).unwrap().modified().unwrap(), before);
}

#[test]
fn a_lock_makes_no_file_through_a_link_that_leads_out() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    symlink(scratch.path("not-yet"), root.join("dangling")).unwrap();
    let lock = |path| request("LOCK", path, &[], b"");
    let requests = [lock("/leak.txt"), lock("/leak/made.txt"), lock("/dangling"), lock("/../made.txt")];
    assert_eq!(codes(&root, &requests), [403; 4]);
    assert!(!scratch.path("not-yet").exists() && !scratch.path("made.txt").exists());
    assert_eq!(fs::read_to_string(scratch.path("secret.txt")).unwrap(), "secret");
    assert_eq!(sorted_names(scratch.root()), ["secret.txt", "shared"]);
}

include!("tests/connections.rs");
include!("tests/mounts.rs");
