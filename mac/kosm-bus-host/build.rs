// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // Loaded only when they're used, as not every Windows has them. The camera's helper looks for them first.
        for library in ["mf.dll", "mfplat.dll", "mfreadwrite.dll"] {
            println!("cargo:rustc-link-arg-bin=guesthouse-camera-helper=/DELAYLOAD:{library}");
        }
        println!("cargo:rustc-link-arg-bin=guesthouse-camera-helper=delayimp.lib");
        // Its tests don't use all three, which the linker would warn of.
        println!("cargo:rustc-link-arg-bin=guesthouse-camera-helper=/IGNORE:4199");
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-lib=framework=CoreServices");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
        println!("cargo:rustc-link-lib=framework=AudioToolbox");
        println!("cargo:rustc-link-lib=framework=CoreAudio");
        println!("cargo:rustc-link-lib=framework=IOKit");
        println!("cargo:rustc-link-lib=framework=vmnet");

        let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
        let mac_arch = env::var("CARGO_CFG_TARGET_ARCH").ok().map(|arch| match arch.as_str() {
            "aarch64" => "arm64".to_owned(),
            "x86_64" => "x86_64".to_owned(),
            other => other.to_owned(),
        });

        compile_c_shim(
            &out_dir,
            mac_arch.as_deref(),
            "src/usb/iokit_usb.c",
            "iokit_usb.o",
            "gh_iokit_usb",
            &[],
        );
        compile_c_shim(
            &out_dir,
            mac_arch.as_deref(),
            "src/net/vmnet_bridged.c",
            "vmnet_bridged.o",
            "gh_vmnet_bridged",
            &["-fblocks"],
        );
    }
}

fn compile_c_shim(
    out_dir: &std::path::Path,
    mac_arch: Option<&str>,
    src_path: &str,
    obj_name: &str,
    lib_name: &str,
    extra_flags: &[&str],
) {
    let src = PathBuf::from(src_path);
    println!("cargo:rerun-if-changed={}", src.display());

    let obj = out_dir.join(obj_name);
    let lib = out_dir.join(format!("lib{lib_name}.a"));

    let mut clang = Command::new("/usr/bin/clang");
    clang.args(["-c", "-fPIC", "-O2", "-Wall", "-Wextra"]);
    clang.args(extra_flags);
    if let Some(arch) = mac_arch {
        clang.args(["-arch", arch]);
    }
    clang.arg("-o").arg(&obj).arg(&src);
    let status = clang.status().unwrap_or_else(|e| panic!("run /usr/bin/clang for {src_path}: {e}"));
    assert!(status.success(), "clang failed for {src_path} ({status})");

    let ar_status = Command::new("/usr/bin/ar")
        .args(["rcs"])
        .arg(&lib)
        .arg(&obj)
        .status()
        .unwrap_or_else(|e| panic!("run /usr/bin/ar for lib{lib_name}.a: {e}"));
    assert!(ar_status.success(), "ar failed for lib{lib_name}.a ({ar_status})");

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static={lib_name}");
}
