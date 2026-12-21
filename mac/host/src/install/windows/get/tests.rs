// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
use super::*;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::os::unix::fs::symlink;
use std::thread;

#[test]
fn the_arm64_table_and_mac_language_suggestions_are_pinned() {
    assert_eq!(languages().count(), 38);
    assert_eq!(
        hex(&Sha256::digest(RELEASE)),
        "94f4d32f1087f2e55549caf1cf7402d0387954e8782b92d877d37b666eacc6cc"
    );
    for (_, sum, name) in languages() {
        assert_eq!(sum.len(), 64);
        assert!(sum.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(microsoft_language(sum), Some(name));
    }
    assert_eq!(microsoft_language(&"0".repeat(64)), None);
    for (mac, name) in [
        ("de-AT", "German"),
        ("en_GB", "English International"),
        ("fr-BE", "French"),
        ("fr-CA", "French Canadian"),
        ("pt-BR", "Brazilian Portuguese"),
        ("zh-Hant-HK", "Chinese Traditional"),
    ] {
        assert_eq!(suggested_language(&["xx".into(), mac.into()]), name);
    }
    assert_eq!(suggested_language(&[]), "English");
}

#[test]
fn the_link_and_every_redirect_are_https_and_exact_hosts_only() {
    let site = http::Site::default();
    for host in ["software.download.prss.microsoft.com", "software-download.microsoft.com"] {
        site.validate(&format!("https://{host}/db/Win11_26H2_Arm64.iso?x=1&y=two")).unwrap();
    }
    for bad in [
        "http://software.download.prss.microsoft.com/a",
        "file:///a",
        "https://microsoft.com/a",
        "https://software-download.microsoft.com.example.org/a",
        "https://software-download.microsoft.com@other/a",
        "https://software-download.microsoft.com:8080/a",
        "https://software-download.microsoft.com/a\nnext",
        "https://software-download.microsoft.com/a\"b",
        "https://software-download.microsoft.com/a\\b",
        "https://other.invalid/?https://software-download.microsoft.com/a",
        "//other.invalid/path",
    ] {
        assert!(site.validate(bad).is_err());
    }
}

const HEAD: &str = "200 OK\r\nContent-Length: 6\r\nAccept-Ranges: bytes\r\n\r\n";
const COMPLETE: &str =
    "200 OK\r\nContent-Length: 6\r\nContent-Disposition: attachment; filename=../../escape.iso\r\n\r\nabcdef";
const CUT: &str = "200 OK\r\nContent-Length: 6\r\n\r\nabc";
const REST: &str = "206 Partial Content\r\nContent-Length: 3\r\nContent-Range: bytes 3-5/6\r\n\r\ndef";

fn serve(replies: Vec<&'static str>) -> (http::Site, String, thread::JoinHandle<Vec<String>>) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = server.local_addr().unwrap();
    let handle = thread::spawn(move || {
        replies
            .into_iter()
            .map(|reply| {
                let (mut client, _) = server.accept().unwrap();
                let request = BufReader::new(&client)
                    .lines()
                    .map(Result::unwrap)
                    .take_while(|line| !line.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                let _ = write!(client, "HTTP/1.1 {reply}");
                request
            })
            .collect()
    });
    (http::Site { local: Some(addr) }, format!("http://{addr}/db/unsafe%2Fname.iso?secret=1"), handle)
}

fn known(sum: &str) -> bool {
    sum == hex(&Sha256::digest(b"abcdef"))
}

#[test]
fn a_drop_or_sleep_leaves_a_part_and_a_fresh_link_resumes_then_rechecks_the_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let (site, url, requests) = serve(vec![HEAD, CUT, HEAD, REST, HEAD, HEAD, COMPLETE]);
    let mut seen = Vec::new();
    let mut run = |link| {
        acquire(
            &site,
            tmp.path(),
            link,
            &mut |p| {
                seen.push(p);
                true
            },
            free_bytes,
            known,
        )
    };
    assert_eq!(run(&url).unwrap_err(), INTERRUPTED);
    let folder = tmp.path().join("Windows");
    let part = fs::read_dir(&folder).unwrap().next().unwrap().unwrap().path();
    assert_eq!(part.extension().unwrap(), "part");
    assert_eq!(fs::read(&part).unwrap(), b"abc");
    let fresh = url.replace("secret=1", "secret=2");
    let (file, sum) = run(&fresh).unwrap();
    assert_eq!(file.parent().unwrap(), folder);
    assert_eq!(file.file_stem().unwrap().len(), 64);
    assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
    assert!(!part.exists() && known(&sum));
    assert_eq!(run(&fresh).unwrap().0, file);
    fs::write(&file, b"broken").unwrap();
    assert_eq!(run(&fresh).unwrap().0, file);
    assert_eq!(fs::read(&file).unwrap(), b"abcdef");
    let sent = requests.join().unwrap();
    assert!(sent[3].to_lowercase().contains("range: bytes=3-"));
    assert!(sent[4].starts_with("HEAD") && sent[5].starts_with("HEAD"));
    assert!(seen.contains(&Progress::Download(3, 6)) && seen.contains(&Progress::Verify(0, 6)));
}

#[test]
fn a_corrupt_part_or_a_bad_range_never_becomes_an_iso() {
    let tmp = tempfile::tempdir().unwrap();
    let (site, url, requests) = serve(vec![
        HEAD,
        CUT,
        HEAD,
        "206 Partial Content\r\nContent-Length: 3\r\nContent-Range: bytes 0-2/6\r\n\r\ndef",
        HEAD,
        REST,
    ]);
    let run = || acquire(&site, tmp.path(), &url, &mut |_| true, free_bytes, known);
    assert_eq!(run().unwrap_err(), INTERRUPTED);
    let folder = tmp.path().join("Windows");
    let part = fs::read_dir(&folder).unwrap().next().unwrap().unwrap().path();
    assert_eq!(run().unwrap_err(), PAGE_CHANGED);
    fs::write(&part, b"bad").unwrap();
    let reason = run().unwrap_err();
    assert!(reason.contains("matches no known Microsoft") && !reason.contains("secret"));
    assert_eq!(fs::read_dir(folder).unwrap().count(), 0);
    requests.join().unwrap();
}

#[test]
fn no_space_missing_size_expiry_or_a_changed_page_stops_before_get() {
    let tmp = tempfile::tempdir().unwrap();
    for (response, reason) in [
        (HEAD, "Not enough space"),
        ("200 OK\r\n\r\n", PAGE_CHANGED),
        ("403 Forbidden\r\n\r\n", EXPIRED),
        ("200 OK\r\nContent-Length: 6\r\nContent-Type: text/html\r\n\r\n", PAGE_CHANGED),
        ("302 Found\r\nLocation: https://example.invalid/secret\r\n\r\n", PAGE_CHANGED),
    ] {
        let (site, url, requests) = serve(vec![response]);
        let error = acquire(&site, tmp.path(), &url, &mut |_| true, |_| Some(256 * 1024 * 1024 + 5), known)
            .unwrap_err();
        assert!(error.contains(reason) && !error.contains("secret"), "{error}");
        assert!(requests.join().unwrap()[0].starts_with("HEAD"));
        assert_eq!(site.head(&url).unwrap_err(), INTERRUPTED);
    }
    assert!(room(6, 3, Some(256 * 1024 * 1024 + 3)).is_ok());
    assert!(room(6, 3, None).is_err());
}

#[test]
fn a_relative_redirect_is_checked_and_an_ignored_range_restarts() {
    let tmp = tempfile::tempdir().unwrap();
    let (site, url, requests) =
        serve(vec![HEAD, CUT, HEAD, "302 Found\r\nLocation: /next\r\n\r\n", COMPLETE]);
    let run = || acquire(&site, tmp.path(), &url, &mut |_| true, free_bytes, known);
    assert_eq!(run().unwrap_err(), INTERRUPTED);
    let (file, _) = run().unwrap();
    assert_eq!(fs::read(file).unwrap(), b"abcdef");
    assert!(requests.join().unwrap()[4].starts_with("GET /next "));
    assert!(!tmp.path().join("escape.iso").exists());
}

#[test]
fn replacing_a_selected_iso_during_or_after_the_check_invalidates_approval() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("mine.iso");
    fs::write(&file, b"abcdef").unwrap();
    let sum = digest(&file, &mut |_| true).unwrap();
    assert!(known(&sum));
    recheck(&file, &sum, &mut |_| true).unwrap();
    let other = tmp.path().join("other.iso");
    fs::write(&other, b"123456").unwrap();
    assert_eq!(
        digest(&file, &mut |_| {
            fs::rename(&other, &file).unwrap();
            true
        })
        .unwrap_err(),
        CHANGED
    );
    assert_eq!(recheck(&file, &sum, &mut |_| true).unwrap_err(), CHANGED);
    symlink(&file, &other).unwrap();
    assert!(digest(&other, &mut |_| true).is_err());
}
