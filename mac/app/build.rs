// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    println!("cargo:rerun-if-changed=bridge/osmose_launcher.m");
    println!("cargo:rerun-if-changed=../screen/shim/osmose_icon.h");
    println!("cargo:rerun-if-changed=../Resources/Assets.xcassets/AppIcon.appiconset/icon_32x32@2x.png");
    let status = Command::new("clang")
        .args([
            "-fobjc-arc",
            "-Os",
            "-Wall",
            "-Wextra",
            "-mmacosx-version-min=27.0",
            "bridge/osmose_launcher.m",
            "-framework",
            "AppKit",
            "-o",
        ])
        .arg(out_dir.join("Osmose"))
        .status()
        .expect("compile Osmose launcher");
    assert!(status.success(), "clang failed compiling Osmose launcher");
    let sources = ["bridge/mac_bridge.m", "bridge/xpc_bridge.m", "bridge/osmose_icon.m"];
    println!("cargo:rerun-if-changed=bridge/mac_bridge.h");
    for src in &sources {
        println!("cargo:rerun-if-changed={src}");
    }

    let mut objs = Vec::new();
    for src in &sources {
        let stem = PathBuf::from(src).file_stem().unwrap().to_string_lossy().into_owned();
        let obj = out_dir.join(format!("{stem}.o"));
        let status = Command::new("clang")
            .args([
                "-fobjc-arc",
                "-O2",
                "-Wall",
                "-Wextra",
                "-mmacosx-version-min=27.0",
                "-Ibridge",
                "-c",
                src,
                "-o",
            ])
            .arg(&obj)
            .status()
            .expect("invoke clang for mac_bridge");
        assert!(status.success(), "clang failed compiling {src}");
        objs.push(obj);
    }

    let lib = out_dir.join("libmac_bridge.a");
    let status =
        Command::new("ar").arg("rcs").arg(&lib).args(&objs).status().expect("invoke ar for libmac_bridge.a");
    assert!(status.success(), "ar failed archiving libmac_bridge.a");

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=mac_bridge");
    for fw in [
        "CoreServices",
        "Foundation",
        "AppKit",
        "Security",
        "Metal",
        "UserNotifications",
        "ServiceManagement",
        "Carbon",
    ] {
        println!("cargo:rustc-link-lib=framework={fw}");
    }
}
