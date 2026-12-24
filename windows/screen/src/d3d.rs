//! The guest's buffers as D3D11 textures on the host's card. A handle a guest's share puts in this
//! process opens with `OpenSharedResource1` (D3D11 opened them in the lab's test, as D3D12 did).

use windows::Win32::Foundation::HANDLE;
#[cfg(test)]
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_UNKNOWN};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11Device1,
    ID3D11DeviceContext, ID3D11Texture2D,
};
#[cfg(test)]
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1,
};
use windows::core::Interface;

/// Names the graphics card that the tests of this crate may use, see [`Device::for_tests`].
#[cfg(test)]
const WANTED: &str = "GUESTHOUSE_GPU_CARD";

#[cfg(test)]
fn wanted_by_tests() -> Option<String> {
    std::env::var(WANTED).ok().filter(|wanted| !wanted.is_empty())
}

/// Not by `eprintln`, which nobody sees of a test that passes.
#[cfg(test)]
fn say_in_tests(what: &str) {
    let _ = std::io::Write::write_all(&mut std::io::stderr(), format!("{what}\n").as_bytes());
}

pub struct Device {
    pub device: ID3D11Device1,
    pub context: ID3D11DeviceContext,
    pub adapter: String,
}

impl Device {
    /// A device on the hardware card matching `preferred` (case-insensitive exact or substring),
    /// falling back to [`Self::on_largest_card`] when `preferred` is `None` or not found.
    pub fn on_preferred_card(preferred: Option<&str>) -> windows::core::Result<Self> {
        if let Some(wanted) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
            let needle = wanted.to_lowercase();
            // SAFETY: COM calls on interfaces this owns.
            unsafe {
                if let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() {
                    let mut fallback: Option<(IDXGIAdapter1, String)> = None;
                    let mut index = 0;
                    while let Ok(adapter) = factory.EnumAdapters1(index) {
                        index += 1;
                        let Ok(description) = adapter.GetDesc1() else { continue };
                        if (description.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                            continue;
                        }
                        let name = String::from_utf16_lossy(&description.Description)
                            .trim_end_matches('\0')
                            .to_owned();
                        let lower = name.to_lowercase();
                        if lower == needle {
                            if let Ok(dev) = Self::on(&adapter, name) {
                                return Ok(dev);
                            }
                        } else if fallback.is_none() && lower.contains(&needle) {
                            fallback = Some((adapter, name));
                        }
                    }
                    if let Some((adapter, name)) = fallback
                        && let Ok(dev) = Self::on(&adapter, name)
                    {
                        return Ok(dev);
                    }
                }
            }
        }
        Self::on_largest_card()
    }

    /// A device on the card with the most memory of its own, the one a VM gets by default.
    pub fn on_largest_card() -> windows::core::Result<Self> {
        // SAFETY: COM calls on interfaces this owns.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let mut best: Option<(IDXGIAdapter1, usize, String)> = None;
            let mut index = 0;
            while let Ok(adapter) = factory.EnumAdapters1(index) {
                let description = adapter.GetDesc1()?;
                let memory = description.DedicatedVideoMemory;
                let name =
                    String::from_utf16_lossy(&description.Description).trim_end_matches('\0').to_owned();
                if best.as_ref().is_none_or(|(_, most, _)| memory > *most) {
                    best = Some((adapter, memory, name));
                }
                index += 1;
            }
            let (adapter, _, name) =
                best.ok_or_else(|| windows::core::Error::from_hresult(windows::core::HRESULT(-1)))?;
            Self::on(&adapter, name)
        }
    }

    /// A device on the first card other than `except` that opens the guest's buffer `handle`: a
    /// guest given a card by name has its buffers there, which needn't be the largest (seen: a
    /// drive machine on an RTX 5090 beside an R9700, its buffers "The parameter is incorrect" on
    /// the R9700).
    pub fn on_card_opening(handle: u64, except: &str) -> Option<Self> {
        // SAFETY: COM calls on interfaces this owns.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let mut index = 0;
            while let Ok(adapter) = factory.EnumAdapters1(index) {
                index += 1;
                let Ok(description) = adapter.GetDesc1() else { continue };
                let name =
                    String::from_utf16_lossy(&description.Description).trim_end_matches('\0').to_owned();
                if name == except {
                    continue;
                }
                if let Ok(device) = Self::on(&adapter, name)
                    && device.open(handle).is_ok()
                {
                    return Some(device);
                }
            }
            None
        }
    }

    /// Every hardware GPU adapter other than `except`, in DXGI enumeration order, for finding which
    /// card hosts a Windows guest when `D3DKMTDuplicateHandle` rejects the initial adapter.
    pub fn other_cards(except: &str) -> Vec<Self> {
        let mut out = Vec::new();
        // SAFETY: COM calls on interfaces this owns.
        unsafe {
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return out };
            let mut index = 0;
            while let Ok(adapter) = factory.EnumAdapters1(index) {
                index += 1;
                let Ok(description) = adapter.GetDesc1() else { continue };
                if (description.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                    continue;
                }
                let name =
                    String::from_utf16_lossy(&description.Description).trim_end_matches('\0').to_owned();
                if name == except {
                    continue;
                }
                if let Ok(device) = Self::on(&adapter, name) {
                    out.push(device);
                }
            }
        }
        out
    }

    /// On Windows' own renderer, which needs no graphics card and leaves those of this PC alone: one may draw
    /// the screen of whoever runs the tests. `GUESTHOUSE_GPU_CARD=amd` has them use a real one, by any part of
    /// its name.
    #[cfg(test)]
    pub(crate) fn for_tests() -> Self {
        let device = match wanted_by_tests() {
            None => {
                say_in_tests(&format!("not tried on a real graphics card: {WANTED} names none"));
                Self::make(None, D3D_DRIVER_TYPE_WARP, "no card".to_owned())
            }
            // Another than that isn't opened, see `on`.
            Some(wanted) => Self::on_preferred_card(Some(&wanted)),
        };
        let device = device.unwrap_or_else(|error| panic!("no device for a test: {error}"));
        // SAFETY: COM calls on interfaces this owns.
        let description = unsafe {
            let made: IDXGIDevice = device.device.cast().unwrap();
            made.GetAdapter().unwrap().GetDesc().unwrap()
        };
        let name = String::from_utf16_lossy(&description.Description);
        say_in_tests(&format!("a test draws on {}", name.trim_end_matches('\0')));
        device
    }

    fn on(adapter: &IDXGIAdapter1, name: String) -> windows::core::Result<Self> {
        #[cfg(test)]
        if !wanted_by_tests().is_some_and(|wanted| name.to_lowercase().contains(&wanted.to_lowercase())) {
            say_in_tests(&format!("{name} isn't used: {WANTED} doesn't name it"));
            return Err(windows::Win32::Foundation::E_ACCESSDENIED.into());
        }
        Self::make(Some(adapter), D3D_DRIVER_TYPE_UNKNOWN, name)
    }

    fn make(
        adapter: Option<&IDXGIAdapter1>,
        kind: D3D_DRIVER_TYPE,
        name: String,
    ) -> windows::core::Result<Self> {
        let adapter: Option<IDXGIAdapter> = adapter.map(Interface::cast).transpose()?;
        // SAFETY: COM calls on interfaces this owns.
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                adapter.as_ref(),
                kind,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device: ID3D11Device1 = device.expect("made").cast()?;
            Ok(Self { device, context: context.expect("made"), adapter: name })
        }
    }

    /// A guest's buffer from the handle it arrived as. The handle stays the caller's to close.
    pub fn open(&self, handle: u64) -> windows::core::Result<ID3D11Texture2D> {
        // SAFETY: opens a shared resource by a handle in this process.
        unsafe { self.device.OpenSharedResource1(HANDLE(handle as _)) }
    }

    /// A texture's pixels, each row its width times four bytes, through a staging copy: for
    /// checking a path, never for showing frames.
    pub fn pixels(&self, texture: &ID3D11Texture2D) -> windows::core::Result<(Vec<u8>, u32, u32)> {
        // SAFETY: a staging copy of the texture, mapped for reading and unmapped.
        unsafe {
            let mut description = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut description);
            let staging_description = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                ..description
            };
            let mut staging: Option<ID3D11Texture2D> = None;
            self.device.CreateTexture2D(&staging_description, None, Some(&mut staging))?;
            let staging = staging.expect("made");
            self.context.CopyResource(&staging, texture);
            let mut mapped = Default::default();
            self.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let row_bytes = description.Width as usize * 4;
            let mut pixels = Vec::with_capacity(row_bytes * description.Height as usize);
            for row in 0..description.Height as usize {
                let start = mapped.pData.cast::<u8>().add(row * mapped.RowPitch as usize);
                pixels.extend_from_slice(std::slice::from_raw_parts(start, row_bytes));
            }
            self.context.Unmap(&staging, 0);
            Ok((pixels, description.Width, description.Height))
        }
    }

    /// A hash of a texture's pixels, as the guest-side test tool makes it (FNV-1a over each row's
    /// width times four bytes). Copies through memory: for checking a path, never for showing frames.
    pub fn hash(&self, texture: &ID3D11Texture2D) -> windows::core::Result<(u64, u32, u32)> {
        let (pixels, width, height) = self.pixels(texture)?;
        let mut hash: u64 = 1_469_598_103_934_665_603;
        for byte in pixels {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(1_099_511_628_211);
        }
        Ok((hash, width, height))
    }
}

#[test]
fn no_test_opens_a_real_card_that_is_not_named() {
    if wanted_by_tests().is_some() {
        return;
    }
    assert!(Device::on_preferred_card(None).is_err());
    assert!(Device::on_preferred_card(Some("amd")).is_err());
    assert!(Device::other_cards("").is_empty());
    assert!(Device::on_card_opening(0, "").is_none());
}
