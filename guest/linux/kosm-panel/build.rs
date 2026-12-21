// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0

fn main() {
    println!("cargo:rerun-if-env-changed=RC_PATH");
    println!("cargo:rerun-if-changed=assets/kosmodrom.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    // GPUI supplies the application manifest and loads the window icon from resource ID 1.
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon_with_id("assets/kosmodrom.ico", "1");
    resource.set("ProductName", "Kosmodrom");
    resource.set("FileDescription", "Kosmodrom graphics settings");
    resource.set("OriginalFilename", "guesthouse-kosm-panel.exe");
    resource.compile_for("guesthouse-kosm-panel").expect("embed the Kosmodrom icon");
}
