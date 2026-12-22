// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Read the same mounted UDF volume for boot files, image metadata and Setup language.

use super::{LANGUAGES_FILE, check_installer, disc_ui_language};
use guesthouse_answers_core::linux_host::wim::{FIRST_WINDOWS_11_BUILD, WIM_ARM64, images_in, seek_wim_xml};
use std::fs::File;
use std::io::Read;
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
pub struct Installer {
    pub build: u32,
    pub language: Option<String>,
}

pub fn inspect_installer(image: &Path) -> Result<Installer, String> {
    inspect_image(&check_installer(image)?)
}

fn inspect_image(image: &Path) -> Result<Installer, String> {
    let dir = tempfile::Builder::new().prefix("guesthouse-disc-").tempdir().map_err(|e| e.to_string())?;
    let mount = dir.path();
    let attached = crate::environment::Child::Tool
        .command("/usr/bin/hdiutil")
        .args(["attach", "-readonly", "-nobrowse", "-noautoopen", "-quiet", "-mountpoint"])
        .arg(mount)
        .arg(image)
        .status()
        .map_err(|e| format!("Cannot open the ISO with hdiutil: {e}"))?;
    if !attached.success() {
        return Err(
            "Cannot open this ISO. Finish the download or choose another Windows 11 ARM64 ISO.".into()
        );
    }
    let result = inspect_volume(mount);
    for args in [&["detach", "-quiet"][..], &["detach", "-force", "-quiet"]] {
        if crate::environment::Child::Tool
            .command("/usr/bin/hdiutil")
            .args(args)
            .arg(mount)
            .status()
            .is_ok_and(|s| s.success())
        {
            return result;
        }
    }
    Err(format!("Could not eject the installer at {}.", dir.keep().display()))
}

fn inspect_volume(root: &Path) -> Result<Installer, String> {
    // Refuse links out of the volume. Never load a boot image or the system image into memory.
    let root = root.canonicalize().map_err(|why| why.to_string())?;
    let open = |name: &str| {
        let path = root.join(name).canonicalize().ok()?;
        if !path.starts_with(&root) || !path.is_file() {
            return None;
        }
        File::open(path).ok()
    };
    if open("efi/boot/bootaa64.efi").is_none() {
        return Err("Missing ARM64 boot loader. Choose Windows 11 for Arm-based PCs, not x64.".into());
    }
    if open("sources/boot.wim").is_none() {
        return Err("Windows Setup is missing (sources/boot.wim). Choose a complete installer ISO.".into());
    }
    let xml = ["sources/install.wim", "sources/install.esd"]
        .into_iter()
        .find_map(open)
        .and_then(|mut file| seek_wim_xml(&mut file))
        .ok_or(
            "Cannot read the Windows image list. Check the ISO against Microsoft's SHA-256 and try again.",
        )?;
    let images = images_in(&xml);
    let build = images
        .iter()
        .find(|(_, _, build, arch)| *build >= FIRST_WINDOWS_11_BUILD && arch == WIM_ARM64)
        .map(|(_, _, build, _)| *build)
        .ok_or("No ARM64 Windows 11 image was found. Choose a Windows 11 for Arm-based PCs ISO.")?;
    let language = open(LANGUAGES_FILE).and_then(|file| {
        let mut bytes = Vec::new();
        file.take(64 * 1024).read_to_end(&mut bytes).ok()?;
        disc_ui_language(&bytes)
    });
    Ok(Installer { build, language })
}

#[cfg(test)]
mod tests {
    use super::super::EDITION;
    use super::*;
    use guesthouse_answers_core::linux_host::wim::{WIM_HEADER_SIZE, WIM_MAGIC, WIM_XML_ENTRY};
    use std::fs;
    use std::io::{Seek, SeekFrom, Write};

    fn image(root: &Path, arch: &str, build: u32, name: &str, offset: u64) {
        fs::create_dir_all(root.join("efi/boot")).unwrap();
        fs::create_dir_all(root.join("sources")).unwrap();
        fs::write(root.join("efi/boot/bootaa64.efi"), b"boot").unwrap();
        fs::write(root.join("sources/boot.wim"), b"setup").unwrap();
        fs::write(root.join(LANGUAGES_FILE), "[Available UI Languages]\nde-de = 3\n").unwrap();
        let xml = format!(
            r#"<WIM><IMAGE INDEX="1"><NAME>{name}</NAME><WINDOWS><ARCH>{arch}</ARCH><VERSION><BUILD>{build}</BUILD></VERSION></WINDOWS></IMAGE></WIM>"#
        );
        let data: Vec<u8> = xml.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut header = [0; WIM_HEADER_SIZE];
        header[..8].copy_from_slice(WIM_MAGIC);
        header[WIM_XML_ENTRY..WIM_XML_ENTRY + 8].copy_from_slice(&(data.len() as u64).to_le_bytes());
        header[WIM_XML_ENTRY + 8..WIM_XML_ENTRY + 16].copy_from_slice(&offset.to_le_bytes());
        let mut file = File::create(root.join("sources/install.wim")).unwrap();
        file.write_all(&header).unwrap();
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(&data).unwrap();
    }

    #[test]
    fn express_checks_the_image_not_its_filename() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (arch, build, name) in [("9", 26100, EDITION), ("12", 19041, EDITION)] {
            image(root, arch, build, name, 512);
            assert!(inspect_volume(root).is_err());
        }
        for name in ["Windows 11 Home", "Windows 11 Pro N", "Windows 11 IoT Enterprise LTSC", EDITION] {
            image(root, "12", 26100, name, 512);
            assert_eq!(
                inspect_volume(root).unwrap(),
                Installer { build: 26100, language: Some("de-DE".into()) },
                "{name}"
            );
        }
        image(root, "12", 26100, EDITION, 6 << 30);
        let began = std::time::Instant::now();
        let expected = Installer { build: 26100, language: Some("de-DE".into()) };
        assert_eq!(inspect_volume(root).unwrap(), expected);
        eprintln!("6 GiB sparse WIM, metadata inspection: {:?}", began.elapsed());
        let esd = root.join("sources/install.esd");
        fs::rename(root.join("sources/install.wim"), &esd).unwrap();
        assert_eq!(inspect_volume(root).unwrap(), expected);
        File::options().write(true).open(&esd).unwrap().set_len((6 << 30) + 32).unwrap();
        assert!(inspect_volume(root).unwrap_err().contains("image list"));
        fs::remove_file(root.join("efi/boot/bootaa64.efi")).unwrap();
        assert!(inspect_volume(root).unwrap_err().contains("ARM64 boot"));
    }

    #[test]
    #[ignore = "mounts a small generated UDF image with hdiutil"]
    fn express_reads_a_mounted_udf_installer() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("disc");
        image(&root, "12", 26100, EDITION, 512);
        let iso = dir.path().join("Windows.iso");
        assert!(
            crate::environment::Child::Tool
                .command("/usr/bin/hdiutil")
                .args(["makehybrid", "-quiet", "-udf", "-o"])
                .arg(&iso)
                .arg(&root)
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(inspect_image(&iso).unwrap(), Installer { build: 26100, language: Some("de-DE".into()) });
    }
}
