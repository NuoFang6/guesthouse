//! Tests of what has no Windows in it: the messages, the JSON and XML read, the cells' order and

use super::*;

const MANIFEST: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
         xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
  <Properties>
    <DisplayName>ms-resource:PackageName</DisplayName>
    <Logo>Assets\StoreLogo.png</Logo>
  </Properties>
  <Applications>
    <Application Id="First">
      <uap:VisualElements DisplayName="First app" Square44x44Logo="Assets\Small.png" Square150x150Logo="Assets\Big.png"/>
    </Application>
    <Application Id="Second">
      <uap:VisualElements DisplayName="Second &amp; more"/>
    </Application>
    <Application Id="Third"/>
  </Applications>
</Package>"#;

#[test]
fn a_manifest_names_its_apps() {
    let document = super::super::xml::parse(MANIFEST).unwrap();
    assert_eq!(manifest_display_name(&document, "First"), "First app");
    assert_eq!(manifest_display_name(&document, "Second"), "Second & more");
    assert_eq!(manifest_display_name(&document, ""), "First app");
    // an app with no name of its own has the package's
    assert_eq!(manifest_display_name(&document, "Third"), "ms-resource:PackageName");
    assert_eq!(manifest_display_name(&document, "Missing"), "ms-resource:PackageName");
    assert_eq!(manifest_logos(&document, ""), vec![r"Assets\Small.png", r"Assets\Big.png"]);
    assert!(super::super::xml::parse("<a><b></a>").is_none());
}

#[test]
fn the_logo_nearest_the_size() {
    // at or above the size wins over below it, unplated wins a tie
    assert!(logo_score(64, 48, "x.png") < logo_score(44, 48, "x.png"));
    assert!(
        logo_score(48, 48, "Small.targetsize-48_altform-unplated.png")
            < logo_score(48, 48, "Small.targetsize-48.png")
    );
    assert!(logo_score(48, 48, "x.png") < logo_score(64, 48, "x.png"));
}

// ================================================================ The proof, on a loopback connection
#[test]
fn the_proof_on_a_connection() {
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    let key = "ab".repeat(32);
    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else { return };
    let address = listener.local_addr().unwrap();
    let caller_key = key.clone();
    let caller = std::thread::spawn(move || {
        let stream = TcpStream::connect(address).unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut lines = Lines::new(stream);
        let helper_nonce = lines.read_line(256, None).unwrap();
        let mine = "c".repeat(32);
        let proof = crate::viewer::proof(&caller_key, &format!("caller {helper_nonce} {mine}"));
        writer.write_all(format!("{mine} {proof} side\n").as_bytes()).unwrap();
        let answer = lines.read_line(256, None).unwrap();
        crate::viewer::proof_holds(&caller_key, &format!("helper {mine} {helper_nonce}"), &answer)
    });
    let (mut stream, _) = listener.accept().unwrap();
    let mut lines = Lines::new(stream.try_clone().unwrap());
    let more = answer_caller(&mut stream, &mut lines, &key, &"d".repeat(32));
    assert_eq!(more, Some(vec!["side".to_owned()]));
    assert!(caller.join().unwrap());
}

#[test]
fn a_wrong_proof_is_refused() {
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else { return };
    let address = listener.local_addr().unwrap();
    let caller = std::thread::spawn(move || {
        let mut stream = TcpStream::connect(address).unwrap();
        stream.write_all(format!("{} {}\n", "c".repeat(32), "0".repeat(64)).as_bytes()).unwrap();
        stream
    });
    let (mut stream, _) = listener.accept().unwrap();
    let mut lines = Lines::new(stream.try_clone().unwrap());
    assert_eq!(answer_caller(&mut stream, &mut lines, &"ab".repeat(32), &"d".repeat(32)), None);
    drop(caller.join());
}

#[test]
fn a_line_too_long_is_refused() {
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else { return };
    let address = listener.local_addr().unwrap();
    let caller = std::thread::spawn(move || {
        let mut stream = TcpStream::connect(address).unwrap();
        stream.write_all(b"short\r\n").unwrap();
        stream.write_all(&[b'x'; 300]).unwrap();
        stream.write_all(b"\n").unwrap();
        stream
    });
    let (stream, _) = listener.accept().unwrap();
    let mut lines = Lines::new(stream);
    assert_eq!(lines.read_line(256, None).as_deref(), Some("short"));
    assert_eq!(lines.read_line(256, None), None);
    drop(caller.join());
}
