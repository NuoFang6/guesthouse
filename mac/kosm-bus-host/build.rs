// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-lib=framework=CoreServices");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
        println!("cargo:rustc-link-lib=framework=AudioToolbox");
        println!("cargo:rustc-link-lib=framework=CoreAudio");
        println!("cargo:rustc-link-lib=framework=IOKit");

        let src = PathBuf::from("src/usb/iokit_usb.c");
        println!("cargo:rerun-if-changed={}", src.display());

        let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
        let obj = out_dir.join("iokit_usb.o");
        let lib = out_dir.join("libgh_iokit_usb.a");

        let mut clang = Command::new("/usr/bin/clang");
        clang.args(["-c", "-fPIC", "-O2", "-Wall", "-Wextra"]);
        if let Ok(arch) = env::var("CARGO_CFG_TARGET_ARCH") {
            let mac_arch = match arch.as_str() {
                "aarch64" => "arm64",
                "x86_64" => "x86_64",
                other => other,
            };
            clang.args(["-arch", mac_arch]);
        }
        clang.arg("-o").arg(&obj).arg(&src);
        let status = clang.status().expect("run /usr/bin/clang for iokit_usb.c");
        assert!(status.success(), "clang failed for iokit_usb.c ({status})");

        let ar_status = Command::new("/usr/bin/ar")
            .args(["rcs"])
            .arg(&lib)
            .arg(&obj)
            .status()
            .expect("run /usr/bin/ar for libgh_iokit_usb.a");
        assert!(ar_status.success(), "ar failed for libgh_iokit_usb.a ({ar_status})");

        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=gh_iokit_usb");
    }
}
