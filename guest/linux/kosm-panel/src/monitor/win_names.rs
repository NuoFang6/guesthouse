//! The names a Windows guest's programs go by, and what they say: which graphics modules a program
//! has loaded, which of its programs are the desktop's own, what machine a program was built for,
//! and what the Windows is. Plain functions of names and numbers, so that they are tested on any
//! system; `win` asks Windows for the names.

use super::model::{Api, Machine, Renderer};
use std::collections::BTreeSet;

/// What a process's loaded modules say about how it draws.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loaded {
    pub apis: Vec<Api>,
    pub renderer: Renderer,
}

impl Default for Loaded {
    fn default() -> Self {
        Self { apis: Vec::new(), renderer: Renderer::Unknown }
    }
}

impl Loaded {
    /// From the modules' file names, as Windows lists them ("d3d11.dll"), in any case.
    pub fn of<'a>(modules: impl IntoIterator<Item = &'a str>) -> Loaded {
        let mut apis = BTreeSet::new();
        let (mut kosmodrom, mut software) = (false, false);
        for module in modules {
            let name = base(module).to_ascii_lowercase();
            let Some(stem) = name.strip_suffix(".dll") else { continue };
            // Kosmodrom's own drivers: the display driver's user half, and the API layers on it.
            if ["ruxnumd", "ruxnumd32"].contains(&stem)
                || ["winemetal", "ruxnvk", "ruxngl", "ruxnd3d11", "ruxnd3d12", "ruxndxgi"]
                    .iter()
                    .any(|start| stem.starts_with(start))
            {
                kosmodrom = true;
            }
            let api = match stem {
                "d3d9" => Api::Direct3D9,
                // Microsoft's software rasterizer, loaded beside d3d11.dll.
                "d3d10warp" => {
                    software = true;
                    continue;
                }
                "d3d11" => Api::Direct3D11,
                _ if stem.starts_with("d3d10") => Api::Direct3D11,
                "d3d12" | "d3d12core" => Api::Direct3D12,
                "vulkan-1" => Api::Vulkan,
                _ if stem.starts_with("ruxnvk") => Api::Vulkan,
                "opengl32" => Api::OpenGl,
                _ if stem.starts_with("ruxngl") => Api::OpenGl,
                _ => continue,
            };
            apis.insert(api);
        }
        let renderer = if kosmodrom {
            Renderer::Kosmodrom
        } else if software {
            Renderer::Software
        } else {
            Renderer::Unknown
        };
        Loaded { apis: apis.into_iter().collect(), renderer }
    }

    pub fn draws(&self) -> bool {
        !self.apis.is_empty()
    }
}

/// A path's file name, whichever slash it uses.
pub fn base(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// The desktop's own programs, which draw all the time and are nobody's game.
pub fn is_desktop(exe: &str) -> bool {
    const EXACT: [&str; 9] = [
        "explorer.exe",
        "dwm.exe",
        "searchhost.exe",
        "startmenuexperiencehost.exe",
        "shellexperiencehost.exe",
        "textinputhost.exe",
        "systemsettings.exe",
        "applicationframehost.exe",
        "lockapp.exe",
    ];
    let name = exe.to_ascii_lowercase();
    EXACT.contains(&name.as_str())
        || (name.ends_with(".exe") && ["widgets", "guesthouse-"].iter().any(|start| name.starts_with(start)))
}

pub const MACHINE_I386: u16 = 0x014c;
pub const MACHINE_AMD64: u16 = 0x8664;

/// What a program was built for, from its image's machine and the system's own (both
/// `IMAGE_FILE_MACHINE_*`; 0 is unknown, which Windows says of a program that is not emulated).
pub fn machine_of(process: u16, native: u16) -> Machine {
    match process {
        0 => Machine::Native,
        _ if process == native => Machine::Native,
        MACHINE_AMD64 => Machine::X86_64,
        MACHINE_I386 => Machine::X86,
        _ => Machine::Native,
    }
}

/// The name of the section in which a process's driver keeps its record for one API.
pub fn feed_section(pid: u32, api: u32) -> String {
    format!("Local\\KosmodromFeed-{pid}-{api}")
}

/// The Windows, from the registry's `CurrentVersion`: "Windows 11 Pro 24H2 (build 26100.2894)".
/// Windows 11 still calls itself "Windows 10" there; its builds begin at 22000.
pub fn windows_name(
    product: Option<&str>,
    display: Option<&str>,
    build: Option<&str>,
    ubr: Option<u32>,
) -> String {
    let number: Option<u32> = build.and_then(|build| build.trim().parse().ok());
    let mut name = product.map_or_else(|| "Windows".to_owned(), |product| product.trim().to_owned());
    if number.is_some_and(|number| number >= 22000) && name.starts_with("Windows 10") {
        name.replace_range(..10, "Windows 11");
    }
    if let Some(display) = display.map(str::trim).filter(|display| !display.is_empty()) {
        name = format!("{name} {display}");
    }
    match (build.map(str::trim).filter(|build| !build.is_empty()), ubr) {
        (Some(build), Some(ubr)) => format!("{name} (build {build}.{ubr})"),
        (Some(build), None) => format!("{name} (build {build})"),
        (None, _) => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loaded_modules_say_how_a_program_draws() {
        let kosm = Loaded::of(["Game.exe", "ntdll.dll", "D3D11.dll", "dxgi.dll", "ruxnumd.dll"]);
        assert_eq!((kosm.apis.as_slice(), kosm.renderer), (&[Api::Direct3D11][..], Renderer::Kosmodrom));
        let x64 = Loaded::of(["d3d12.dll", "D3D12Core.dll", "ruxnd3d12_x64.dll", "winemetal.dll"]);
        assert_eq!((x64.apis.as_slice(), x64.renderer), (&[Api::Direct3D12][..], Renderer::Kosmodrom));
        let vulkan = Loaded::of(["vulkan-1.dll", "ruxnvk64.dll", "opengl32.dll"]);
        assert_eq!(vulkan.apis, vec![Api::Vulkan, Api::OpenGl]);
        assert_eq!(vulkan.renderer, Renderer::Kosmodrom);
        let warp = Loaded::of(["d3d10warp.dll", "d3d11.dll", "d3d9.dll"]);
        assert_eq!(
            (warp.apis.as_slice(), warp.renderer),
            (&[Api::Direct3D9, Api::Direct3D11][..], Renderer::Software)
        );
        let old = Loaded::of(["d3d10_1.dll", "D3D10Core.DLL"]);
        assert_eq!((old.apis.as_slice(), old.renderer), (&[Api::Direct3D11][..], Renderer::Unknown));
        let plain = Loaded::of(["notepad.exe", "kernel32.dll", "dxgi.dll", "d3d10warp.dll"]);
        assert!(!plain.draws());
        assert_eq!(Loaded::of([r"C:\Windows\System32\opengl32.dll"]).apis, vec![Api::OpenGl]);
    }

    #[test]
    fn the_desktop_is_known_by_name() {
        assert!(is_desktop("explorer.exe") && is_desktop("DWM.EXE") && is_desktop("Widgets.exe"));
        assert!(is_desktop("WidgetService.exe") && is_desktop("guesthouse-kosm-panel.exe"));
        assert!(!is_desktop("cs2.exe") && !is_desktop("explorer.exe.bak") && !is_desktop("widgets"));
    }

    #[test]
    fn machines_and_names() {
        const ARM64: u16 = 0xaa64;
        assert_eq!(machine_of(MACHINE_AMD64, ARM64), Machine::X86_64);
        assert_eq!(machine_of(MACHINE_I386, ARM64), Machine::X86);
        assert_eq!(machine_of(ARM64, ARM64), Machine::Native);
        assert_eq!(machine_of(0, ARM64), Machine::Native);
        assert_eq!(machine_of(MACHINE_AMD64, MACHINE_AMD64), Machine::Native);
        assert_eq!(feed_section(4242, 2), r"Local\KosmodromFeed-4242-2");
        assert_eq!(base(r"C:\Games\Demo\Demo.exe"), "Demo.exe");
        assert_eq!(
            windows_name(Some("Windows 10 Pro"), Some("24H2"), Some("26100"), Some(2894)),
            "Windows 11 Pro 24H2 (build 26100.2894)"
        );
        assert_eq!(
            windows_name(Some("Windows 10 Home"), None, Some("19045"), None),
            "Windows 10 Home (build 19045)"
        );
        assert_eq!(windows_name(None, None, None, None), "Windows");
    }
}
