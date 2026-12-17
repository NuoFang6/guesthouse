//! ZIPs from a file manager may have no Unix permissions and one wrapping folder.
use guesthouse_plugins_core::{archive::open, folder_sha256, install};
use std::fs::File;
use std::io::Write;
use std::path::Path;
use zip::{ZipWriter, write::SimpleFileOptions};

const MANIFEST: &str =
    "api=1\nid='sample'\nname='Sample'\nversion='1.0.0'\nrun='bin/host'\ncapabilities=['events']\n";

fn zip(file: &Path, entries: &[(&str, &str)]) {
    let mut w = ZipWriter::new(File::create(file).unwrap());
    for (name, text) in entries {
        w.start_file(
            *name,
            SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .unix_permissions(0o644),
        )
        .unwrap();
        w.write_all(text.as_bytes()).unwrap();
    }
    w.finish().unwrap();
}

#[test]
fn ordinary_zip_and_wrapped_zip_install_identically() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("plugin.zip");
    let mut previous = None;
    for prefix in ["", "sample/"] {
        zip(
            &file,
            &[
                (&format!("{prefix}plugin.toml"), MANIFEST),
                (&format!("{prefix}bin/host"), "#!/bin/sh\nexit 0\n"),
            ],
        );
        let package = open(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        let item = install(package.folder(), &tmp.path().join("installed")).unwrap();
        assert_eq!(folder_sha256(&item.folder).unwrap(), package.sha256);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(item.folder.join("bin/host").metadata().unwrap().permissions().mode() & 0o100, 0);
        }
        if let Some(digest) = previous.replace(package.sha256.clone()) {
            assert_eq!(digest, package.sha256);
        }
        let folder = package.folder().to_owned();
        drop(package);
        assert!(!folder.exists());
    }
}

#[test]
fn unsafe_or_ambiguous_archives_are_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("plugin.zip");
    for path in ["../escape", "a/../b", "/absolute", "C:/bad", "bin\\host", "BIN/HOST", "two/plugin.toml"] {
        zip(&file, &[("plugin.toml", MANIFEST), ("bin/host", "ok"), (path, "bad")]);
        assert!(open(&file).is_err(), "accepted {path}");
    }
    zip(&file, &[("plugin.toml", MANIFEST)]);
    assert!(open(&file).is_err());
}

#[test]
fn payload_hash_is_checked_before_install() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("plugin.zip");
    let manifest = format!(
        "api=1\nid='sample'\nname='Sample'\nversion='1.0.0'\ncapabilities=['guest-install']\n[guest.windows]\nversion='1.0.0'\nsession='app.exe'\n[guest.windows.sha256]\n'app.exe'='{}'\n",
        "0".repeat(64)
    );
    guesthouse_plugins_core::Manifest::parse(&manifest).unwrap();
    zip(&file, &[("plugin.toml", &manifest), ("guest/windows/app.exe", "changed")]);
    assert!(open(&file).is_err());
}

#[cfg(unix)]
#[test]
fn a_link_to_the_chosen_zip_follows_the_same_checks_as_its_target() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sample.zip");
    let link = dir.path().join("latest.zip");
    symlink(&file, &link).unwrap();
    assert!(open(&link).is_err());
    zip(&file, &[("plugin.toml", MANIFEST), ("bin/host", "program")]);
    assert_eq!(open(&link).unwrap().sha256, open(&file).unwrap().sha256);
    File::create(&file).unwrap().set_len((520 << 20) + 1).unwrap();
    assert!(open(&link).err().unwrap().0.contains("520 MiB"));
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    assert!(open(&link).is_err());
}

#[test]
fn a_link_inside_the_zip_is_still_refused() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("plugin.zip");
    let mut writer = ZipWriter::new(File::create(&file).unwrap());
    writer.start_file("plugin.toml", SimpleFileOptions::default()).unwrap();
    writer.write_all(MANIFEST.as_bytes()).unwrap();
    writer.add_symlink("bin/host", "other", SimpleFileOptions::default()).unwrap();
    writer.finish().unwrap();
    assert!(open(&file).unwrap_err().0.contains("plain files"));
}
