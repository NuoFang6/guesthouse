// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! End-to-end tests for a disposable Windows guest and its private clipboard port.

use super::*;
use crate::guest_files::bundle;
use std::fs;

#[test]
#[ignore = "requires an isolated Windows test guest running transfer-test.ps1"]
fn windows_transfer() {
    let run = PathBuf::from(std::env::var_os("GH_TRANSFER_RUN").unwrap());
    let scratch = tempfile::tempdir().unwrap();
    let config = scratch.path().join("machine.json");
    fs::write(&config, r#"{"clipboard":true}"#).unwrap();
    let cb = Clipboard::open(run.join("clip.sock"), config);
    let wait = |ready: &dyn Fn(&Session) -> bool| {
        let (_session, result) = cb
            .shared
            .changed
            .wait_timeout_while(locked(&cb.shared), Duration::from_secs(120), |s| !ready(s))
            .unwrap();
        assert!(!result.timed_out(), "no guest response");
    };
    wait(&|s| s.supports(FILES));
    let copy = |kind: &'static str, bytes: Vec<u8>| {
        if std::env::var_os("GH_TRANSFER_OFFERS").is_some() {
            let epoch = cb.offer_epoch().expect("a helper with delayed rendering");
            let transfer = cb.announce(vec![kind], policy(&cb.settings), epoch, || true).unwrap();
            wait(&Session::request_waiting);
            assert_eq!(transfer.take_request(), Some(kind));
            let id = cb.send_transfer(kind, bytes, transfer.clone()).unwrap();
            transfer.wait(id, kind == "text", Duration::from_secs(30)).unwrap();
        } else {
            cb.send_item(kind, bytes).unwrap();
        }
    };
    copy("text", b"Mac\nclipboard".to_vec());
    wait(&|s| s.texts().waiting_for_host().is_some());
    assert_eq!(cb.take().as_deref(), Some("Guest\nclipboard"));
    println!("Text and line ending round trip OK");
    let mut previous = 0;
    let mut reply = |kind: &str| {
        wait(&|s| s.current_offer().is_some_and(|o| o.id != previous));
        let offer = cb.take_offer().unwrap();
        assert_eq!(offer.kind, kind);
        previous = offer.id;
        cb.fetch(offer.id, Duration::from_secs(10)).unwrap()
    };
    let png = fs::read(std::env::var_os("GH_TRANSFER_PNG").unwrap()).unwrap();
    let start = Instant::now();
    copy(PNG, png);
    let picture = reply(PNG);
    assert!(wire::is_png(&picture));
    assert_eq!(&picture[16..24], &[0, 0, 0, 17, 0, 0, 0, 11]);
    println!("PNG round trip {:?}, {} bytes", start.elapsed(), picture.len());
    let folder = scratch.path().join("Mac");
    fs::create_dir_all(folder.join("empty")).unwrap();
    let bytes: Vec<u8> = (0..1048576).map(|i| (i % 251) as u8).collect();
    fs::write(folder.join("probe.bin"), &bytes).unwrap();
    let start = Instant::now();
    copy(FILES, bundle::pack(&[folder]).unwrap());
    let files = bundle::stage(&reply(FILES)).unwrap();
    assert_eq!(fs::read(files.roots[0].join("return.bin")).unwrap(), bytes);
    assert!(files.roots[0].join("empty").is_dir());
    println!(
        "1 MiB file and empty directory round trip {:?}, SHA256 {}",
        start.elapsed(),
        wire::hex(&wire::sha256(&bytes))
    );
    copy(RICH, b"Mac\0{\\rtf1\\ansi\\b Mac}".to_vec());
    let rich = reply(RICH);
    assert!(rich.starts_with(b"Guest\0{\\rtf") && rich.windows(2).any(|s| s == b"\\i"));
    println!("RTF and plain text round trip OK");
}

#[test]
#[ignore = "requires an isolated Windows test guest running drag-test.ps1"]
fn windows_drag() {
    let run = PathBuf::from(std::env::var_os("GH_TRANSFER_RUN").unwrap());
    let input = PathBuf::from(std::env::var_os("GH_TRANSFER_INPUT").unwrap());
    let output = PathBuf::from(std::env::var_os("GH_TRANSFER_OUTPUT").unwrap());
    let selected: Vec<PathBuf> =
        serde_json::from_slice(&fs::read(input.join("selection.json")).unwrap()).unwrap();
    assert_eq!(selected.len(), 2);
    let source = input.join(format!("{}-Source", input.file_name().unwrap().to_str().unwrap()));
    assert!(selected.contains(&source.join("probe.bin")) && selected.contains(&source.join("Folder")));
    let bytes: Vec<u8> = (0..262144).map(|i| (i % 251) as u8).collect();
    assert_eq!(fs::read(source.join("probe.bin")).unwrap(), bytes);
    let data = bundle::pack(&selected).unwrap();
    let cb = Clipboard::open(run.join("clip.sock"), output.join("machine.json"));
    let wait = |seconds, ready: &dyn Fn(&Session) -> bool| {
        let (_session, result) = cb
            .shared
            .changed
            .wait_timeout_while(locked(&cb.shared), Duration::from_secs(seconds), |s| !ready(s))
            .unwrap();
        assert!(!result.timed_out(), "no guest response");
    };
    // An auto-started helper may greet us before the fixture has opened Explorer.
    wait(180, &|s| {
        s.supports(DROP) && s.supports(DRAG) && s.texts().last_text() == Some("GH_EXPLORER_READY")
    });
    assert_eq!(cb.take().as_deref(), Some("GH_EXPLORER_READY"));
    let start = Instant::now();
    let id = cb.send_item(DROP, data).unwrap();
    cb.wait_delivery(id, Duration::from_secs(20)).unwrap();
    println!("Windows acknowledged drop {:?} sha256={}", start.elapsed(), wire::hex(&wire::sha256(&bytes)));
    let reply = |kind: &str| {
        wait(40, &|s| s.current_offer().is_some_and(|o| o.kind == kind));
        let offer = cb.take_offer().unwrap();
        cb.fetch(offer.id, Duration::from_secs(10)).unwrap()
    };
    let batch = reply(DRAG);
    let stage = bundle::stage(&batch).unwrap();
    assert_eq!(stage.roots.len(), 2);
    let dest = output.join("Return");
    fs::create_dir(&dest).unwrap();
    for path in &stage.roots {
        fs::rename(path, dest.join(path.file_name().unwrap())).unwrap();
    }
    assert_eq!(fs::read(dest.join("probe.bin")).unwrap(), b"KEEP");
    assert_eq!(fs::read(dest.join("Folder/keep.txt")).unwrap(), b"KEEP");
    assert_eq!(fs::read_dir(dest.join("Folder/empty")).unwrap().count(), 0);
    assert_eq!(fs::read(source.join("probe.bin")).unwrap(), bytes);
    println!("Windows OLE to Mac verified, sha256={}", wire::hex(&wire::sha256(&batch)));
    cb.offer("GH_DRAG_RECEIVED");
    let screenshot = reply(PNG);
    assert!(wire::is_png(&screenshot) && screenshot.len() > 1024);
    fs::write(output.join("Explorer.png"), &*screenshot).unwrap();
    cb.offer("GH_SCREEN_RECEIVED");
    println!("Windows desktop screenshot verified {} bytes", screenshot.len());
}
