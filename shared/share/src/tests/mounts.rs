// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

#[test]
fn drive_reports_are_keyed_fixed_size_and_never_part_of_the_share() {
    let dir = Scratch::new();
    let run = Scratch::new();
    let status = run.path(crate::drive::STATUS);
    let share =
        Share::new(dir.root(), KEY, Access::ReadOnly).unwrap().with_drive_status(Some(status.clone()));
    let send = |req: Vec<u8>, code| {
        let mut output = Vec::new();
        share.serve(Cursor::new(req), &mut output).unwrap();
        assert!(output.starts_with(format!("HTTP/1.1 {code} ").as_bytes()));
    };
    assert_eq!(crate::drive::current(run.root()), None);
    send(unkeyed("GHDRIVE", "/wrong/", &[], b"1:S"), 404);
    for bad in [b"".as_slice(), b"1:a", b"1:0", b"E:X", b"E:m", b"1: ", b"2:X", b"1:X:", b"1:X\n", b"1:\xff"]
    {
        send(request("GHDRIVE", "/", &[], bad), 400);
    }
    send(request("GHDRIVE", "/", &[("Content-Length", "999999999")], b""), 400);
    assert!(!status.exists());
    for drive in b'A'..=b'Z' {
        send(request("GHDRIVE", "/", &[], &[b'1', b':', drive]), 204);
        assert_eq!(crate::drive::current(run.root()), Some(char::from(drive)));
    }
    use crate::drive::Report;
    for (wire, expected) in [
        (b"!\x04\xb3", Report::WindowsError(1203)),
        (b"E:L", Report::NoLetter),
        (b"E:M", Report::MappingFailed),
        (b"E:R", Report::Unreachable),
    ] {
        send(request("GHDRIVE", "/", &[], wire), 204);
        assert_eq!(crate::drive::last_report(run.root()), Some(expected));
        assert_eq!(crate::drive::current(run.root()), None);
    }
    assert!(sorted_names(dir.root()).is_empty());
    fs::File::open(&status).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
    assert_eq!(crate::drive::current(run.root()), None);
    fs::write(status, b"1:A\n").unwrap();
    assert_eq!(crate::drive::current(run.root()), None);
}

#[test]
fn drive_status_rejects_replaced_files_and_pipes() {
    let run = Scratch::new();
    let status = run.path(crate::drive::STATUS);
    let original = run.write("other", "1:Q");
    let check = || {
        assert_eq!(crate::drive::current(run.root()), None);
        assert!(crate::drive::record(&status, b"1:X").is_err());
        assert_eq!(fs::read(&original).unwrap(), b"1:Q");
        fs::remove_file(&status).unwrap();
    };
    symlink(&original, &status).unwrap();
    check();
    fs::hard_link(&original, &status).unwrap();
    check();
    assert!(Command::new("mkfifo").arg(&status).status().unwrap().success());
    check();
}

fn selected<'a>(name: &'a str, path: &'a Path, access: Access) -> crate::SelectedFolder<'a> {
    use std::os::unix::fs::MetadataExt;
    let metadata = path.metadata().unwrap();
    crate::SelectedFolder { name, path, device: metadata.dev(), inode: metadata.ino(), access }
}

#[test]
fn mac_folders_are_separate_roots_even_on_one_connection() {
    let home = Scratch::new();
    let desktop = home.path("Desktop");
    let docs = home.path("Documents");
    let downloads = home.path("Downloads");
    home.write("Desktop/read", "desk");
    home.write("Documents/private", "secret");
    home.write("Downloads/write", "ok");
    symlink("../Documents", downloads.join("alias")).unwrap();
    symlink(docs.join("private"), desktop.join("alias")).unwrap();
    fs::hard_link(docs.join("private"), downloads.join("hard")).unwrap();
    let share = Share::selected(
        KEY,
        &[
            selected("Desktop", &desktop, Access::ReadOnly),
            selected("Downloads", &downloads, Access::ReadWrite),
        ],
    )
    .unwrap();
    let other = Share::selected("other", &[selected("Documents", &docs, Access::ReadWrite)]).unwrap();
    let find = |path| request("PROPFIND", path, &[("Depth", "1")], b"");
    let replies = serve(
        &share,
        &[
            find("/"),
            find("/Downloads/"),
            get("/Desktop/read"),
            request("PUT", "/Downloads/new", &[], b"new"),
            get("/Downloads/new"),
        ],
    );
    let root = String::from_utf8_lossy(&replies[0].1);
    assert!(root.contains("/k3y/Desktop/") && root.contains("/k3y/Downloads/"));
    assert!(!root.contains("Documents"));
    let sub = String::from_utf8_lossy(&replies[1].1);
    assert!(sub.contains("/k3y/Downloads/write") && !sub.contains("alias") && !sub.contains("hard"));
    assert_eq!(replies[2..], [(200, b"desk".to_vec()), (201, vec![]), (200, b"new".to_vec())]);
    for path in [
        "/Documents/private",
        "/Downloads/../Documents/private",
        "/Downloads/%2e%2e/Documents/private",
        "/Downloads%2F../Documents/private",
        "/Downloads/alias/private",
        "/Desktop/alias",
        "/Downloads/hard",
    ] {
        for (code, _) in serve(&share, &[get(path), find(path), request("PUT", path, &[], b"change")]) {
            assert!(code >= 400, "{path} returned {code}");
        }
    }
    assert_eq!(serve(&other, &[get("/Downloads/write")])[0].0, 404);
    assert_eq!(serve(&share, &[unkeyed("GET", "/other/Documents/private", &[], b"")])[0].0, 404);
    for method in ["COPY", "MOVE"] {
        for dest in [
            "http://x/Desktop/new",
            "http://x/Documents/new",
            "/other/Documents/new",
            "http://x/Downloads/alias/new",
        ] {
            assert!(
                serve(&share, &[request(method, "/Downloads/write", &[("Destination", dest)], b"")])[0].0
                    >= 400
            );
        }
    }
    assert_eq!(fs::read(docs.join("private")).unwrap(), b"secret");
    assert_eq!(sorted_names(&docs), ["private"]);
    let old = selected("Downloads", &downloads, Access::ReadWrite);
    fs::rename(&downloads, home.path("old")).unwrap();
    fs::rename(&docs, &downloads).unwrap();
    assert!(Share::selected(KEY, &[old]).is_err());
    assert_eq!(serve(&share, &[get("/Downloads/private")])[0].0, 404);
}

#[test]
fn read_only_mount_rejects_all_writes_beside_a_writable_mount() {
    let home = Scratch::new();
    home.write("Desktop/a", "original");
    home.write("Downloads/a", "writable");
    let share = Share::selected(
        KEY,
        &[
            selected("Desktop", &home.path("Desktop"), Access::ReadOnly),
            selected("Downloads", &home.path("Downloads"), Access::ReadWrite),
        ],
    )
    .unwrap();
    let requests = [
        request("PUT", "/Desktop/a", &[], b"change"),
        request("DELETE", "/Desktop/a", &[], b""),
        request("MKCOL", "/Desktop/new", &[], b""),
        request("PROPPATCH", "/Desktop/a", &[], WINDOWS_PATCH),
        request("MOVE", "/Desktop/a", &[("Destination", "http://x/Desktop/b")], b""),
        request("COPY", "/Desktop/a", &[("Destination", "http://x/Desktop/b")], b""),
        request("LOCK", "/Desktop/new", &[], b""),
        request("LOCK", "/Desktop/a", &[], b""),
        request("UNLOCK", "/Desktop/a", &[], b""),
        request("OPTIONS", "/Desktop/", &[], b""),
        get("/Desktop/a"),
        request("PROPFIND", "/Desktop/", &[], b""),
    ];
    let codes = serve(&share, &requests).iter().map(|r| r.0).collect::<Vec<_>>();
    assert_eq!(codes, [403, 403, 403, 403, 403, 403, 403, 200, 204, 200, 200, 207]);
    assert_eq!(sorted_names(&home.path("Desktop")), ["a"]);
    assert_eq!(fs::read(home.path("Desktop/a")).unwrap(), b"original");
}

#[test]
fn transfers_keep_the_checked_parent_and_serialize_other_connections() {
    let scratch = Scratch::new();
    let root = shared(&scratch);
    let first = inside::Folder::new(&root).unwrap();
    let second = inside::Folder::new(&root).unwrap();
    let lock = first.files.mutation().unwrap();
    let other = fs::File::open(&root).unwrap();
    assert!(matches!(other.try_lock(), Err(std::fs::TryLockError::WouldBlock)));
    let copy = first.files.transfer(Path::new("hello.txt"), Path::new("sub/copied")).unwrap();
    let rename = first.files.transfer(Path::new("hello.txt"), Path::new("sub/moved")).unwrap();
    assert!(!copy.exists().unwrap() && !rename.exists().unwrap());
    // Simulate even a host change that doesn't participate in the server's lock.
    fs::rename(root.join("sub"), root.join("checked")).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    copy.copy(true).unwrap();
    rename.rename().unwrap();
    assert!(sorted_names(&root.join("sub")).is_empty());
    assert_eq!(fs::read(root.join("checked/copied")).unwrap(), b"hi");
    assert_eq!(fs::read(root.join("checked/moved")).unwrap(), b"hi");
    drop(lock);
    let _next = second.files.mutation().unwrap();
}

#[test]
fn webdav_tree_depth_counts_existing_parents_and_the_transferred_subtree() {
    use crate::anchored::TREE_DEPTH;
    let scratch = Scratch::new();
    let root = scratch.root();
    let parent = "d/".repeat(TREE_DEPTH - 1);
    fs::create_dir_all(root.join(&parent)).unwrap();
    scratch.write("tree/file", "original");
    let deep = format!("/{parent}last");
    let too_deep = format!("{deep}/one");
    let dest = format!("http://x{deep}");
    let requests = [
        request("COPY", "/tree", &[("Destination", &dest)], b""),
        request("MOVE", "/tree", &[("Destination", &dest)], b""),
        request("COPY", "/tree", &[("Destination", &dest), ("Depth", "0")], b""),
        request("MKCOL", &too_deep, &[], b""),
        request("PUT", &too_deep, &[], b"blocked"),
        request("LOCK", &too_deep, &[], b""),
        get("/tree/file"),
    ];
    assert_eq!(codes(root, &requests), [507, 507, 201, 507, 507, 507, 200]);
    assert!(sorted_names(&root.join(&parent).join("last")).is_empty());
    symlink(format!("{parent}last"), root.join("short")).unwrap();
    assert_eq!(codes(root, &[request("MKCOL", "/short/one", &[], b"")]), [507]);
    assert_eq!(codes(root, &[request("DELETE", "/d", &[], b"")]), [204]);
}

#[test]
fn recursive_requests_count_the_whole_tree_before_copying_or_deleting() {
    use crate::anchored::TREE_ENTRIES;
    let scratch = Scratch::new();
    let root = scratch.root();
    for dir in ["tree/a", "tree/b"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    for n in 0..TREE_ENTRIES - 2 {
        let dir = if n % 2 == 0 { "a" } else { "b" };
        fs::File::create(root.join(format!("tree/{dir}/{n}"))).unwrap();
    }
    let delete = || request("DELETE", "/tree", &[], b"");
    let requests = [
        request("COPY", "/tree", &[("Destination", "http://x/new")], b""),
        request("MOVE", "/tree", &[("Destination", "http://x/new")], b""),
        delete(),
    ];
    assert_eq!(codes(root, &requests), [507, 507, 507]);
    assert!(!root.join("new").exists());
    assert_eq!(
        sorted_names(&root.join("tree/a")).len() + sorted_names(&root.join("tree/b")).len(),
        TREE_ENTRIES - 2
    );
    fs::remove_file(root.join("tree/a/0")).unwrap();
    assert_eq!(codes(root, &[delete()]), [204]);
}

#[cfg(target_os = "macos")]
#[test]
fn quarantine_is_opt_in_and_marks_put_lock_and_recursive_copies_on_the_mac() {
    use rustix::fs::getxattr;
    let scratch = Scratch::new();
    let root = scratch.root();
    let marked = |name| {
        let mut bytes = [0; 128];
        let Ok(n) = getxattr(root.join(name), "com.apple.quarantine", &mut bytes[..]) else { return false };
        let s = std::str::from_utf8(&bytes[..n]).unwrap();
        s.starts_with("0083;") && s.ends_with(";Guesthouse;")
    };
    assert_eq!(Access::policy("read-write-quarantine"), Some((Access::ReadWrite, true)));
    assert_eq!(Access::from_word("read-write-quarantine"), None);
    assert_eq!(codes(root, &[request("PUT", "/normal", &[], b"test")]), [201]);
    assert!(!marked("normal"));
    scratch.write("tree/file", "from the Mac");
    let share = Share::new(root, KEY, Access::ReadWrite).unwrap().with_quarantine(true);
    let replies = serve(
        &share,
        &[
            request("PUT", "/normal", &[], b"replace"),
            request("PUT", "/new", &[], b"new"),
            request("LOCK", "/locked", &[], b""),
            request("COPY", "/tree", &[("Destination", "http://x/copy")], b""),
            request("MOVE", "/new", &[("Destination", "http://x/moved")], b""),
        ],
    );
    assert_eq!(replies.iter().map(|r| r.0).collect::<Vec<_>>(), [204, 201, 201, 201, 201]);
    for name in ["normal", "locked", "copy/file", "moved"] {
        assert!(marked(name), "{name}");
    }
    assert!(!marked("tree/file"));
}
