//! Plugins are found in the app's folder and the user's, a folder that isn't one is said with its name,
//! and a plugin's folder is one SHA-256 that changes with any of its files and refuses a link.

mod common;

use guesthouse_plugins_core::{Source, folder_sha256, install, list, remove};
use std::fs;
use std::path::Path;

fn plugin(folder: &Path, manifest: &str) {
    fs::create_dir_all(folder.join("bin")).unwrap();
    fs::write(folder.join("plugin.toml"), common::read(&format!("{manifest}.plugin.toml"))).unwrap();
    fs::write(folder.join("bin/echo"), "#!/bin/sh\n").unwrap();
}

#[test]
fn the_users_plugin_takes_the_place_of_the_apps_and_a_bad_folder_is_said() {
    let root = common::folder("shelf-list");
    let (app, yours) = (root.join("app"), root.join("yours"));
    plugin(&app.join("echo"), "echo");
    plugin(&app.join("screen-watcher"), "external");
    plugin(&yours.join("echo"), "echo");
    plugin(&yours.join("misnamed"), "echo");
    fs::create_dir_all(yours.join(".new-echo")).unwrap();
    fs::create_dir_all(yours.join("empty")).unwrap();
    let listing = list(&app, &yours);
    let found: Vec<(&str, Source)> =
        listing.entries.iter().map(|entry| (entry.manifest.id.as_str(), entry.source)).collect();
    assert_eq!(found, [("echo", Source::Yours), ("screen-watcher", Source::App)]);
    assert_eq!(
        listing.problems,
        [
            "yours/empty: There is no plugin.toml in the folder.",
            "yours/misnamed: The folder is called misnamed, and its plugin's id is echo. A plugin's folder has its \
         id for a name.",
        ]
    );
    assert!(list(&root.join("none"), &root.join("none")).entries.is_empty());
}

#[test]
fn a_plugin_is_added_from_any_folder_in_place_of_its_earlier_copy() {
    let root = common::folder("shelf-install");
    let yours = root.join("yours");
    let download = root.join("echo-0.1.0");
    plugin(&download, "echo");
    let entry = install(&download, &yours).unwrap();
    assert_eq!((entry.source, entry.folder.clone()), (Source::Yours, yours.join("echo")));
    assert_eq!(folder_sha256(&download).unwrap(), folder_sha256(&yours.join("echo")).unwrap());
    fs::write(download.join("bin/echo"), "#!/bin/sh\necho newer\n").unwrap();
    install(&download, &yours).unwrap();
    assert_eq!(fs::read_to_string(yours.join("echo/bin/echo")).unwrap(), "#!/bin/sh\necho newer\n");
    let left: Vec<String> = fs::read_dir(&yours)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(left, ["echo"], "nothing is left beside it");
    let error = install(&yours.join("echo"), &yours).unwrap_err();
    assert_eq!(error.0, "Echo is already one of your plugins.");
    assert!(install(&root.join("nothing"), &yours).is_err());
    remove(&yours, "echo").unwrap();
    assert!(!yours.join("echo").exists());
    assert_eq!(remove(&yours, "echo").unwrap_err().0, "echo is not one of your plugins.");
    assert!(remove(&yours, "../yours").is_err(), "an id is never a path");
}

#[test]
fn a_folder_that_fails_is_never_copied() {
    let root = common::folder("shelf-refused");
    let yours = root.join("yours");
    let bad = root.join("bad");
    plugin(&bad, "echo");
    fs::write(bad.join("plugin.toml"), "api = 2\n").unwrap();
    let error = install(&bad, &yours).unwrap_err();
    assert_eq!(error.0, "The plugin is made for plugin API 2, and this Guesthouse speaks 1.");
    assert!(!yours.join("echo").exists());
}

#[cfg(unix)]
#[test]
fn the_folders_sha256_follows_every_file_and_refuses_a_link() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = common::folder("shelf-sha");
    let folder = root.join("echo");
    plugin(&folder, "echo");
    let first = folder_sha256(&folder).unwrap();
    assert_eq!(first.len(), 64);
    assert_eq!(folder_sha256(&folder).unwrap(), first, "the same files, the same SHA-256");
    fs::set_permissions(folder.join("bin/echo"), fs::Permissions::from_mode(0o755)).unwrap();
    let runnable = folder_sha256(&folder).unwrap();
    assert_ne!(runnable, first, "whether a file may run is part of it");
    fs::write(folder.join("bin/other"), "").unwrap();
    assert_ne!(folder_sha256(&folder).unwrap(), runnable, "a new empty file is part of it");
    fs::remove_file(folder.join("bin/other")).unwrap();
    assert_eq!(folder_sha256(&folder).unwrap(), runnable);
    symlink("/etc/passwd", folder.join("bin/passwd")).unwrap();
    let error = folder_sha256(&folder).unwrap_err();
    assert_eq!(error.0, "bin/passwd in the plugin's folder is a link, which a plugin can't hold.");
    let error = install(&folder, &root.join("yours")).unwrap_err();
    assert_eq!(error.0, "bin/passwd in the plugin's folder is a link, which a plugin can't hold.");
}

#[test]
fn a_payload_is_added_only_with_the_files_its_manifest_hashes() {
    let root = common::folder("shelf-payload");
    let yours = root.join("yours");
    let download = root.join("guest-fonts");
    let windows = download.join("guest/windows");
    fs::create_dir_all(&windows).unwrap();
    // The golden's setup.exe stands for no file in particular: here it is one that says "setup".
    let manifest = common::read("payload-only.plugin.toml").replace(
        "578319c91bf5096d2c04ebe67fa5f6228fb58d50bd4c617b05054710ac4ced9f",
        "8fb6d5f37e8055ce720bd0b1d56587f88c0071f285966ba17e72b2b12672aa73",
    );
    fs::write(download.join("plugin.toml"), manifest).unwrap();
    fs::write(windows.join("fonts-service.exe"), "fonts").unwrap();
    let error = install(&download, &yours).unwrap_err();
    assert_eq!(error.0, "The plugin's Windows payload has no file setup.exe in its guest/windows folder.");
    fs::write(windows.join("setup.exe"), "set up").unwrap();
    let error = install(&download, &yours).unwrap_err();
    assert_eq!(
        error.0,
        "The SHA-256 of setup.exe in the plugin's guest/windows folder is not the one its manifest gives."
    );
    assert!(!yours.join("guest-fonts").exists(), "nothing was copied");
    fs::write(windows.join("setup.exe"), "setup").unwrap();
    let entry = install(&download, &yours).unwrap();
    let payload = entry.manifest.guest.windows.unwrap();
    assert_eq!(payload.check_files(&entry.folder), Ok(()));
}

#[test]
fn installation_checks_the_manifest_before_creating_the_shelf() {
    let tmp = tempfile::tempdir().unwrap();
    let yours = tmp.path().join("shelf");
    let file = tmp.path().join("plugin.toml");
    fs::File::create(&file).unwrap().set_len(65537).unwrap();
    assert!(install(tmp.path(), &yours).unwrap_err().0.contains("not a plugin's manifest"));
    assert!(!yours.exists());
    #[cfg(unix)]
    {
        fs::remove_file(&file).unwrap();
        fs::write(tmp.path().join("other"), common::read("echo.plugin.toml")).unwrap();
        std::os::unix::fs::symlink("other", &file).unwrap();
        assert!(install(tmp.path(), &yours).unwrap_err().0.contains("not a plugin's manifest"));
        assert!(!yours.exists());
    }
}
