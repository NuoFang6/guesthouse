// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

const OBJECTIVE_C: [&str; 12] = [
    "shim/apps.m",
    "shim/presenter.m",
    "shim/window.m",
    "shim/pill.m",
    "shim/helpers.m",
    "shim/fast_input.m",
    "shim/pasteboard.m",
    "shim/xpc.m",
    "shim/resources.m",
    "shim/resource_card.m",
    "shim/capture.m",
    "shim/output_mixer.m",
];
const C_SOURCES: [&str; 2] = ["../rmframes/rmframes_sub.c", "../rmframes/rmframes_peer.c"];
const HEADERS: [&str; 14] = [
    "../Resources/Assets.xcassets/AppIcon.appiconset/icon_32x32@2x.png",
    "shim/apps_menu.h",
    "shim/apps_view.h",
    "shim/apps_windows.h",
    "shim/osmose_icon.h",
    "shim/screen_shim.h",
    "shim/screen_objc.h",
    "shim/fast_input.h",
    "shim/media_shim.h",
    "shim/output_mixer.h",
    "../host/include/guesthouse_core.h",
    "../rmframes/rmframes.h",
    "../rmframes/rmframes_sub.h",
    "../rmframes/rmframes_peer.h",
];
const FRAMEWORKS: [&str; 19] = [
    "AppKit",
    "ApplicationServices",
    "QuartzCore",
    "CoreGraphics",
    "GameController",
    "ImageIO",
    "Carbon",
    "Metal",
    "IOSurface",
    "Foundation",
    "CoreFoundation",
    "Security",
    "IOKit",
    "AVFoundation",
    "CoreAudio",
    "CoreMedia",
    "CoreVideo",
    "VideoToolbox",
    "AudioToolbox",
];

fn run(command: &mut Command) {
    let status = command.status().unwrap_or_else(|e| panic!("{command:?} failed to start: {e}"));
    assert!(status.success(), "{command:?} failed with {status}");
}

fn compile(source: &str, arc: bool, out: &Path) -> PathBuf {
    let stem = Path::new(source).file_stem().expect("file name").to_string_lossy().into_owned();
    let object = out.join(format!("{stem}.o"));
    let mut command = Command::new("xcrun");
    command.arg("clang").args([
        "-Wall",
        "-Wextra",
        "-Werror",
        "-O2",
        "-g",
        "-mmacosx-version-min=27.0",
        "-Ishim",
        "-I../rmframes",
    ]);
    if env::var("PROFILE").as_deref() == Ok("debug") {
        command.arg("-DGH_DEVELOPMENT");
    }
    if arc {
        command.arg("-fobjc-arc");
        if live_drag_test() {
            command.arg("-DGH_TEST_FULL_DRAG");
        }
    }
    run(command.args(["-c", source, "-o"]).arg(&object));
    object
}

fn live_drag_test() -> bool {
    env::var("PROFILE").as_deref() == Ok("debug") && env::var("GH_TEST_FULL_DRAG").as_deref() == Ok("1")
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(private_drag_board)");
    println!("cargo:rerun-if-env-changed=GH_TEST_FULL_DRAG");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Info.plist");
    for file in OBJECTIVE_C.iter().chain(&C_SOURCES).chain(&HEADERS) {
        println!("cargo:rerun-if-changed={file}");
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let mut objects: Vec<PathBuf> = OBJECTIVE_C.iter().map(|s| compile(s, true, &out)).collect();
    if live_drag_test() {
        println!("cargo:rustc-cfg=private_drag_board");
        println!("cargo:rerun-if-changed=tests/finder_drag.m");
        println!("cargo:rustc-link-lib=framework=ApplicationServices");
        objects.push(compile("tests/finder_drag.m", true, &out));
    }
    objects.extend(C_SOURCES.iter().map(|s| compile(s, false, &out)));

    let library = out.join("libscreen_shim.a");
    let _ = std::fs::remove_file(&library);
    run(Command::new("xcrun").args(["ar", "crs"]).arg(&library).args(&objects));

    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=screen_shim");
    for framework in FRAMEWORKS {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    println!(
        "cargo:rustc-link-arg-bins=-Wl,-sectcreate,__TEXT,__info_plist,{}",
        manifest.join("Info.plist").display()
    );
}
