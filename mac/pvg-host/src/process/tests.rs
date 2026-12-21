// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
use super::*;
use std::os::unix::net::UnixStream;

fn sizes(list: &[Mode]) -> Vec<(u16, u16)> {
    list.iter().map(|mode| (mode.width, mode.height)).collect()
}

#[test]
fn one_mode_on_the_control_socket_is_a_size_and_several_are_the_list() {
    let started = [(2560, 1440, 60), (1920, 1080, 60), (1280, 800, 60)];
    let list = modes_asked("1510x731@60", &started).expect("one mode");
    assert_eq!(sizes(&list), [(1504, 731)]);
    let list = modes_asked("1920x1200@50", &started).expect("one mode");
    assert_eq!(sizes(&list), [(1920, 1200), (1920, 1080), (1280, 800)]);
    assert_eq!(list[0].hertz, 50);
    assert_eq!(list[1].hertz, 60);
    let list = modes_asked("1024x768@60,640x480@60", &started).expect("a list");
    assert_eq!(sizes(&list), [(1024, 768), (640, 480)]);
    assert!(modes_asked("many", &started).is_err());
    assert_eq!(modes_text(&list), "1024x768@60,640x480@60");
}

#[test]
fn a_size_s_mode_is_a_multiple_of_eight_wide_and_as_high_as_the_size() {
    let list = [(2560, 1440, 60), (1920, 1080, 60), (1280, 800, 60)];
    // The sizes a person made on 2026-11-27, in pixels of a screen of scale 1.
    assert_eq!(sizes(&modes_for_size(1510, 731, &list)), [(1504, 731)]);
    assert_eq!(sizes(&modes_for_size(1782, 832, &list)), [(1776, 832), (1280, 800)]);
    assert_eq!(sizes(&modes_for_size(689, 456, &list)), [(688, 456)]);
    assert_eq!(sizes(&modes_for_size(1316, 852, &list)), [(1312, 852), (1280, 800)]);
    // A size of a listed mode has it once, first.
    assert_eq!(sizes(&modes_for_size(1920, 1080, &list)), [(1920, 1080), (1280, 800)]);
    // Too small or too large is held to what a desktop and the display take.
    assert_eq!(sizes(&modes_for_size(100, 50, &list)), [(320, 320)]);
    assert_eq!(
        sizes(&modes_for_size(9000, 9000, &list)),
        [(5120, 2880), (2560, 1440), (1920, 1080), (1280, 800)]
    );
    assert_eq!(
        sizes(&modes_for_size(3440, 1440, &list)),
        [(3440, 1440), (2560, 1440), (1920, 1080), (1280, 800)]
    );
    assert_eq!(sizes(&modes_for_size(6016, 3384, &list))[0], (5120, 2880));
    for mode in modes_for_size(1511, 733, &list) {
        assert_eq!(mode.hertz, 60);
        assert_eq!(mode.width % 8, 0);
    }
}

#[test]
fn a_socket_is_its_users_alone_and_the_mask_is_put_back() {
    let folder = std::env::temp_dir().join(format!("pvg-host-mode-{}", std::process::id()));
    fs::create_dir_all(&folder).expect("a folder");
    let path = folder.join("s.sock");
    fs::write(&path, b"an old file").expect("an old file");
    // SAFETY: as in bind_private; no other test here binds or sets the mask.
    let before = unsafe { libc::umask(0o022) };
    let listener = bind_private(&path).expect("bound");
    // SAFETY: the same.
    let after = unsafe { libc::umask(before) };
    assert_eq!(after, 0o022, "the mask is the one before the bind");
    let mode = fs::metadata(&path).expect("the socket").permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "{mode:o}");
    UnixStream::connect(&path).expect("its user connects");
    drop(listener);
    fs::remove_dir_all(&folder).expect("cleaned up");
}
