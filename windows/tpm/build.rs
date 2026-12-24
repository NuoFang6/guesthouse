// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Links the reference TPM that build.ps1 made, if GUESTHOUSE_TPM_LIB says where it is. Without that the program
//! builds as well, as everybody's checkout has to, and says when it's started that it has no TPM in it.

use std::path::Path;

mod recipe;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(tpm_built)");
    println!("cargo::rerun-if-env-changed=GUESTHOUSE_TPM_LIB");
    let target = |what: &str| std::env::var(format!("CARGO_CFG_TARGET_{what}")).unwrap_or_default();
    let Some(folder) = std::env::var_os("GUESTHOUSE_TPM_LIB") else { return };
    if target("ENV") != "msvc" || target("ARCH") != "x86_64" {
        return;
    }
    let library = Path::new(&folder).join("guesthouse_tpm.lib");
    if !library.is_file() {
        println!("cargo::error=there is no {}", library.display());
        return;
    }
    println!("cargo::rerun-if-changed={}", library.display());
    println!("cargo::rerun-if-changed={}", library.with_file_name("built-from.txt").display());
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    println!("cargo::rerun-if-changed={}", here.join("patches").display());
    for (_, file) in recipe::files(here).unwrap_or_default() {
        println!("cargo::rerun-if-changed={}", file.display());
    }
    if let Err(why) = recipe::check(Path::new(&folder), here) {
        println!("cargo::error={why}");
        return;
    }
    println!("cargo::rustc-link-search=native={}", library.parent().unwrap().display());
    println!("cargo::rustc-link-lib=static:-bundle=guesthouse_tpm");
    println!("cargo::rustc-cfg=tpm_built");
    // Control Flow Guard, an address that nobody can guess, and return addresses that the CPU checks. check.ps1
    // looks whether they are there.
    for flag in ["/guard:cf", "/HIGHENTROPYVA", "/DYNAMICBASE", "/NXCOMPAT", "/CETCOMPAT"] {
        println!("cargo::rustc-link-arg-bins={flag}");
    }
}
