//! A Linux guest on an AMD card: its screen is a virtio GPU whose 3D virglrenderer runs on the card,
//! in the plain screen's place on the bus, and QEMU's D-Bus display reads the frames back for the
//! viewer. Nothing of NVIDIA's goes in, and QEMU's Mesa can only see the AMD card: its jail grants that
//! one render node, and its environment names RADV and Mesa's EGL as the only drivers to load.
//!
//! An Intel card on the xe driver goes the same way, with ANV in RADV's place, and the guest is told
//! the maker, as its Mesa needs another build for it (`crate::linux::xe`).

use super::arguments::words;
use super::{Boot, UbuntuBoot, VmPlan};
use crate::gpu_maker::GpuMaker;
use crate::linux::amd::{AmdCard, AmdMode};
use crate::text::qemu_value;
use guesthouse_jail::{Grant, Plan};
use std::path::{Path, PathBuf};

const GL_DEVICE: &str = "virtio-vga-gl";
/// The window the guest maps the card's memory through.
const HOST_MEMORY: &str = "8G";
/// Where the guest reads which way its 3D goes.
const MODE_NAME: &str = "opt/guesthouse/amd-mode";
/// Where the guest reads whose card it is, when it isn't AMD's.
const MAKER_NAME: &str = "opt/guesthouse/gpu-maker";
const INTEL_MAKER: &str = "intel";
/// Mesa's EGL, so glvnd never loads another vendor's. NixOS keeps its graphics drivers' files under
/// `/run/opengl-driver`.
const MESA_EGL: [&str; 2] = [
    "/usr/share/glvnd/egl_vendor.d/50_mesa.json",
    "/run/opengl-driver/share/glvnd/egl_vendor.d/50_mesa.json",
];
/// Where Venus's render server is, beside QEMU. The library names where it was built.
pub const RENDER_SERVER: &str = "virgl_render_server";
/// The shaders QEMU's Mesa compiles, kept in the run folder, which is QEMU's to write.
pub(super) const SHADER_CACHE: &str = "cache";
/// Where the Vulkan loader finds its drivers, and RADV's manifest among them.
pub(super) const VULKAN_DRIVER_FOLDERS: [&str; 3] =
    ["/usr/share/vulkan/icd.d", "/etc/vulkan/icd.d", "/run/opengl-driver/share/vulkan/icd.d"];
/// RADV's manifest is this and QEMU's own architecture. The 32-bit one sits next to it, and the
/// loader in a 64-bit QEMU can't load the library it names.
const RADV_MANIFEST_PREFIX: &str = "radeon_icd";
/// ANV's manifest, named the same way.
const ANV_MANIFEST_PREFIX: &str = "intel_icd";
/// A Linux guest's own setup image, when the user installed it.
const SETUP_DRIVE: &str = "gsetup";

/// What a boot on an AMD card needs, or on an Intel card on xe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmdBoot {
    /// Whose card it is: AMD's or Intel's.
    pub maker: GpuMaker,
    pub card: AmdCard,
    pub mode: AmdMode,
    /// The guest's scripts, for a Linux the user installed to set itself up from.
    pub setup_image: Option<PathBuf>,
}

/// RADV's manifest on this PC, the only Vulkan driver QEMU may load. With none, the loader is pointed
/// at nothing, so Venus finds no device rather than another vendor's.
pub fn radv_manifest(folders: &[&Path]) -> PathBuf {
    mesa_manifest(folders, RADV_MANIFEST_PREFIX)
}

/// The manifest of the Mesa Vulkan driver with this prefix, or a name that is no file. A distro that
/// builds a driver for one architecture only may leave the architecture out of the name.
fn mesa_manifest(folders: &[&Path], prefix: &str) -> PathBuf {
    let found = folders.iter().find_map(|folder| {
        let own = format!("{prefix}.{}.json", std::env::consts::ARCH);
        let plain = format!("{prefix}.json");
        [own, plain].iter().map(|name| folder.join(name)).find(|path| path.exists())
    });
    found.unwrap_or_else(|| PathBuf::from(VULKAN_DRIVER_FOLDERS[0]).join(format!("{prefix}.none.json")))
}

/// The one Vulkan driver QEMU may load for this maker's card: RADV, or ANV for Intel's.
fn vulkan_manifest(maker: GpuMaker, folders: &[&Path]) -> PathBuf {
    match maker {
        GpuMaker::Intel => mesa_manifest(folders, ANV_MANIFEST_PREFIX),
        GpuMaker::Amd | GpuMaker::Nvidia => radv_manifest(folders),
    }
}

/// Mesa's EGL manifest on this PC, or where most distributions keep it.
pub(super) fn mesa_egl() -> &'static str {
    MESA_EGL.into_iter().find(|path| Path::new(path).exists()).unwrap_or(MESA_EGL[0])
}

impl VmPlan {
    /// The AMD card, if this boot has it.
    pub fn amd_boot(&self) -> Option<&AmdBoot> {
        let (Boot::Ubuntu(UbuntuBoot::Amd(amd)) | Boot::OwnLinux { gpu: UbuntuBoot::Amd(amd), .. }) =
            &self.boot
        else {
            return None;
        };
        Some(amd)
    }

    pub fn has_amd_gpu(&self) -> bool {
        self.amd_boot().is_some()
    }

    /// The screen in the plain one's place: `-vga virtio` is the GL device on a GL display, with its
    /// settings as globals, as the plain screen has its own.
    pub(super) fn amd_screen_arguments(amd: &AmdBoot, size: Option<(u64, u64)>) -> Vec<String> {
        let context = match amd.mode {
            AmdMode::Native => "drm_native_context",
            AmdMode::Venus => "venus",
        };
        let mut arguments = words(&["-vga", "virtio"]);
        let mut settings =
            vec![format!("{context}=on"), "blob=on".to_owned(), format!("hostmem={HOST_MEMORY}")];
        if let Some((width, height)) = size {
            settings.extend([format!("xres={width}"), format!("yres={height}")]);
        }
        for setting in settings {
            arguments.extend(words(&["-global", &format!("{GL_DEVICE}.{setting}")]));
        }
        let node = qemu_value(&amd.card.render_node.to_string_lossy());
        arguments.extend(words(&["-display", &format!("dbus,p2p=yes,gl=on,rendernode={node}")]));
        arguments
    }

    /// What the guest is told, and for a Linux the user installed, its setup image.
    pub(super) fn amd_guest_arguments(amd: &AmdBoot) -> Vec<String> {
        let mut arguments = words(&["-fw_cfg", &format!("name={MODE_NAME},string={}", amd.mode.word())]);
        // An AMD card is told as it always was, with no maker, so a guest from before reads it the same.
        if amd.maker == GpuMaker::Intel {
            arguments.extend(words(&["-fw_cfg", &format!("name={MAKER_NAME},string={INTEL_MAKER}")]));
        }
        if let Some(image) = &amd.setup_image {
            let file = qemu_value(&image.to_string_lossy());
            arguments.extend(words(&[
                "-drive",
                &format!("if=none,id={SETUP_DRIVE},file={file},format=raw,readonly=on"),
                "-device",
                &format!("virtio-blk-pci,drive={SETUP_DRIVE}"),
            ]));
        }
        arguments
    }

    fn render_server(&self) -> PathBuf {
        self.qemu.with_file_name(RENDER_SERVER)
    }

    /// QEMU's Mesa and virglrenderer may load the card's own Vulkan driver and Mesa's EGL and nothing
    /// else. Venus's render server is the one beside QEMU.
    pub(super) fn amd_environment(&self) -> Vec<(String, String)> {
        let Some(amd) = self.amd_boot() else { return Vec::new() };
        let folders: Vec<&Path> = VULKAN_DRIVER_FOLDERS.iter().map(Path::new).collect();
        let cache = self.run_folder.join(SHADER_CACHE);
        vec![
            ("VK_DRIVER_FILES".to_owned(), vulkan_manifest(amd.maker, &folders).display().to_string()),
            ("__EGL_VENDOR_LIBRARY_FILENAMES".to_owned(), mesa_egl().to_owned()),
            ("RENDER_SERVER_EXEC_PATH".to_owned(), self.render_server().display().to_string()),
            ("XDG_CACHE_HOME".to_owned(), cache.display().to_string()),
        ]
    }

    /// The card's render node is the only device of a GPU's it gets, and its folder can only be listed.
    pub(super) fn grant_amd(&self, plan: &mut Plan) {
        let Some(amd) = self.amd_boot() else { return };
        plan.grant(Grant::Device, &amd.card.render_node);
        // libdrm finds the card's other nodes by listing its folder, and opens none of them.
        if let Some(folder) = amd.card.render_node.parent() {
            plan.grant(Grant::List, folder);
        }
        if let Some(image) = &amd.setup_image {
            plan.grant(Grant::Read, image);
        }
    }

    /// Venus starts its render server, and native context runs in QEMU.
    pub(super) fn starts_render_server(&self) -> bool {
        self.amd_boot().is_some_and(|amd| amd.mode == AmdMode::Venus)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::{Kind, Machine};
    use crate::slots;
    use crate::testing::{Scratch, scratch_context};

    fn card() -> AmdCard {
        AmdCard {
            pci: "0000:7c:00.0".into(),
            render_node: "/dev/dri/renderD128".into(),
            name: "AMD".into(),
            device: 0x13C0,
        }
    }

    fn amd(mode: AmdMode) -> AmdBoot {
        AmdBoot { maker: GpuMaker::Amd, card: card(), mode, setup_image: None }
    }

    fn on_intel(scratch: &Scratch, mode: AmdMode) -> VmPlan {
        let machine = Machine { kind: Kind::Linux, ..Machine::new("ubuntu", "Ubuntu", "/m/disk.qcow2", "") };
        let card = AmdCard {
            pci: "0000:03:00.0".into(),
            render_node: "/dev/dri/renderD129".into(),
            name: "Intel Arc B580".into(),
            device: 0xE20B,
        };
        let boot = AmdBoot { maker: GpuMaker::Intel, card, mode, setup_image: None };
        VmPlan::new(
            &scratch_context(scratch),
            &machine,
            Boot::Ubuntu(UbuntuBoot::Amd(boot)),
            slots::first(),
            0,
        )
    }

    fn ubuntu(scratch: &Scratch, mode: AmdMode) -> VmPlan {
        let machine = Machine { kind: Kind::Linux, ..Machine::new("ubuntu", "Ubuntu", "/m/disk.qcow2", "") };
        let boot = Boot::Ubuntu(UbuntuBoot::Amd(amd(mode)));
        VmPlan::new(&scratch_context(scratch), &machine, boot, slots::first(), 0)
    }

    fn value_after(arguments: &[String], flag: &str) -> String {
        let at = arguments.iter().position(|word| word == flag).unwrap();
        arguments[at + 1].clone()
    }

    #[test]
    fn jailed_its_monitors_come_from_the_launcher_and_it_makes_no_socket() {
        let scratch = Scratch::new();
        let jail = crate::vm_args::QemuJail {
            launcher: "/p/guesthouse-jail".into(),
            namespaces: false,
            qemu_sandbox: false,
            sound_socket: None,
            backing_files: Vec::new(),
        };
        for mode in [AmdMode::Native, AmdMode::Venus] {
            let plan = VmPlan { jail: Some(jail.clone()), ..ubuntu(&scratch, mode) };
            let command = plan.qemu_command();
            assert!(command.iter().any(|word| word == "--no-new-unix-sockets"), "{mode:?}");
            assert_eq!(
                command.iter().filter(|word| *word == "--unix-listen").count(),
                5,
                "the monitors and clipboard"
            );
            assert!(!command.iter().any(|word| word == "--unix-connect"));
            let arguments = plan.qemu_arguments();
            assert!(!arguments.iter().any(|word| word.starts_with("unix:")), "{arguments:?}");
        }
    }

    #[test]
    fn ubuntu_gets_the_gl_screen_on_the_card_and_nothing_of_nvidias() {
        let scratch = Scratch::new();
        let arguments = ubuntu(&scratch, AmdMode::Native).qemu_arguments();
        assert_eq!(value_after(&arguments, "-vga"), "virtio");
        assert_eq!(value_after(&arguments, "-display"), "dbus,p2p=yes,gl=on,rendernode=/dev/dri/renderD128");
        for global in
            ["virtio-vga-gl.drm_native_context=on", "virtio-vga-gl.blob=on", "virtio-vga-gl.hostmem=8G"]
        {
            assert!(arguments.iter().any(|word| word == global), "{global}");
        }
        assert_eq!(value_after(&arguments, "-fw_cfg"), "name=opt/guesthouse/amd-mode,string=native");
        assert!(!arguments.iter().any(|word| word.contains("nvfwd") || word == "std"), "{arguments:?}");
        let venus = ubuntu(&scratch, AmdMode::Venus).qemu_arguments();
        assert!(venus.iter().any(|word| word == "virtio-vga-gl.venus=on"));
        assert_eq!(value_after(&venus, "-fw_cfg"), "name=opt/guesthouse/amd-mode,string=venus");
    }

    #[test]
    fn qemus_mesa_can_load_nothing_but_radv_and_mesas_egl() {
        let scratch = Scratch::new();
        let plan = ubuntu(&scratch, AmdMode::Native);
        let environment = plan.amd_environment();
        let value = |name: &str| environment.iter().find(|(key, _)| key == name).unwrap().1.clone();
        assert!(value("VK_DRIVER_FILES").contains("radeon_icd"), "{}", value("VK_DRIVER_FILES"));
        assert_eq!(value("__EGL_VENDOR_LIBRARY_FILENAMES"), mesa_egl());
        assert!(value("RENDER_SERVER_EXEC_PATH").ends_with("/virgl_render_server"));
        assert!(value("XDG_CACHE_HOME").starts_with(&plan.run_folder.display().to_string()));
    }

    #[test]
    fn an_intel_card_has_the_same_screen_and_the_guest_is_told_whose_it_is() {
        let scratch = Scratch::new();
        let arguments = on_intel(&scratch, AmdMode::Native).qemu_arguments();
        assert_eq!(value_after(&arguments, "-display"), "dbus,p2p=yes,gl=on,rendernode=/dev/dri/renderD129");
        assert!(arguments.iter().any(|word| word == "virtio-vga-gl.drm_native_context=on"));
        let told: Vec<&String> =
            arguments.iter().filter(|word| word.starts_with("name=opt/guesthouse/")).collect();
        assert_eq!(
            told,
            ["name=opt/guesthouse/amd-mode,string=native", "name=opt/guesthouse/gpu-maker,string=intel"]
        );
        let amd = ubuntu(&scratch, AmdMode::Native).qemu_arguments();
        assert!(!amd.iter().any(|word| word.contains("gpu-maker")), "an AMD card is told as it always was");
        let venus = on_intel(&scratch, AmdMode::Venus);
        assert!(venus.qemu_arguments().iter().any(|word| word == "virtio-vga-gl.venus=on"));
        assert!(venus.starts_render_server());
    }

    #[test]
    fn on_an_intel_card_qemus_mesa_can_load_anv_and_not_radv() {
        let scratch = Scratch::new();
        let environment = on_intel(&scratch, AmdMode::Native).amd_environment();
        let drivers = &environment.iter().find(|(key, _)| key == "VK_DRIVER_FILES").unwrap().1;
        assert!(drivers.contains("intel_icd") && !drivers.contains("radeon"), "{drivers}");
        scratch.write("icd/radeon_icd.x86_64.json", "{}");
        scratch.write("icd/intel_icd.x86_64.json", "{}");
        let folder = scratch.path("icd");
        assert_eq!(vulkan_manifest(GpuMaker::Intel, &[&folder]), folder.join("intel_icd.x86_64.json"));
        assert_eq!(vulkan_manifest(GpuMaker::Amd, &[&folder]), folder.join("radeon_icd.x86_64.json"));
    }

    #[test]
    fn radvs_manifest_is_found_where_the_loader_looks_and_none_names_nothing() {
        let scratch = Scratch::new();
        scratch.write("icd/nvidia_icd.json", "{}");
        scratch.write("icd/radeon_icd.i686.json", "{}");
        scratch.write("icd/radeon_icd.x86_64.json", "{}");
        let folder = scratch.path("icd");
        assert_eq!(radv_manifest(&[&scratch.path("none"), &folder]), folder.join("radeon_icd.x86_64.json"));
        let nothing = radv_manifest(&[&scratch.path("none")]);
        assert!(!nothing.exists() && nothing.to_string_lossy().contains("radeon_icd"));
    }

    #[test]
    fn the_jail_grants_the_cards_render_node_and_no_other() {
        let scratch = Scratch::new();
        let mut rules = Plan::default();
        ubuntu(&scratch, AmdMode::Native).grant_amd(&mut rules);
        let devices: Vec<&PathBuf> =
            rules.paths.iter().filter(|(grant, _)| *grant == Grant::Device).map(|(_, path)| path).collect();
        assert_eq!(devices, [&PathBuf::from("/dev/dri/renderD128")]);
        let anything_else: Vec<_> = rules.paths.iter().filter(|(grant, _)| *grant != Grant::Device).collect();
        assert_eq!(anything_else, [&(Grant::List, PathBuf::from("/dev/dri"))], "only listed");
    }

    #[test]
    fn only_venus_starts_the_render_server() {
        let scratch = Scratch::new();
        assert!(!ubuntu(&scratch, AmdMode::Native).starts_render_server());
        assert!(ubuntu(&scratch, AmdMode::Venus).starts_render_server());
    }
}
