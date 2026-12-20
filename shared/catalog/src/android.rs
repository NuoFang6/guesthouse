//! Guesthouse's Android image, as the Linux host fetches it: its name, its SHA-256 and where it is.

/// Guesthouse's Android image (LineageOS for VMs with its setup app, microG and ARM64 translation, built
/// from `guest/android/` in Guesthouse's source), as a compressed qcow2 of its system disk. A new one gets
/// a new name, so one fetched before is never taken for it.
pub const ANDROID_IMAGE_NAME: &str = "guesthouse-android-17-2026-12-19.qcow2";
pub const ANDROID_IMAGE_SHA256: &str = "f7df02addd0b1e1d3cde3b24cfd1014625e5eeaaa1a7e1fb9c1045602b038af4";
pub const ANDROID_IMAGE_HOST: &str = "https://files.ruxn.com/p/guesthouse/";
