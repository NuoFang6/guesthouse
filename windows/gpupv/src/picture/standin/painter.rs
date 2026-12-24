//! A program that draws with Direct3D 11, as DWM and others in the guest do, on Windows' own program in the
//! place of a card.

use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::Arc;

use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE,
    IDXGIAdapter1, IDXGIFactory4, IDXGIResource1,
};
use windows::core::Interface;

use crate::Luid;

pub const BGRA: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;

pub struct Painter {
    device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub luid: Luid,
}

/// Something to draw on, that others can open by its handle.
pub struct Canvas {
    pub texture: ID3D11Texture2D,
    pub handle: Arc<OwnedHandle>,
    pub size: (u32, u32),
}

impl Painter {
    /// Never on a card of this PC's.
    pub fn new() -> Self {
        let (mut device, mut context) = (None, None);
        // SAFETY: places for both, and no memory of ours besides.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory1().unwrap();
            let adapter: IDXGIAdapter1 = factory.EnumWarpAdapter().unwrap();
            let desc = adapter.GetDesc1().unwrap();
            assert!(desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0);
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .unwrap();
            let luid = Luid { low: desc.AdapterLuid.LowPart, high: desc.AdapterLuid.HighPart };
            Self { device: device.unwrap(), context: context.unwrap(), luid }
        }
    }

    pub fn desc(
        size: (u32, u32),
        format: DXGI_FORMAT,
        shared: D3D11_RESOURCE_MISC_FLAG,
    ) -> D3D11_TEXTURE2D_DESC {
        D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: (shared | D3D11_RESOURCE_MISC_SHARED_NTHANDLE).0 as u32,
        }
    }

    pub fn canvas_of(&self, desc: &D3D11_TEXTURE2D_DESC) -> Canvas {
        let mut texture = None;
        // SAFETY: a place for the texture, and no memory of ours besides. The handle is a new one that nothing
        // else owns.
        unsafe {
            self.device.CreateTexture2D(desc, None, Some(&mut texture)).unwrap();
            let texture: ID3D11Texture2D = texture.unwrap();
            let rights = (DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE).0;
            let handle =
                texture.cast::<IDXGIResource1>().unwrap().CreateSharedHandle(None, rights, None).unwrap();
            let handle = Arc::new(OwnedHandle::from_raw_handle(handle.0));
            Canvas { texture, handle, size: (desc.Width, desc.Height) }
        }
    }

    pub fn canvas(&self, size: (u32, u32)) -> Canvas {
        self.canvas_of(&Self::desc(size, BGRA, D3D11_RESOURCE_MISC_SHARED))
    }

    /// Something that has another colour in every place, and is there when this returns.
    pub fn draw(&self, on: &Canvas, seed: u32) -> Vec<u32> {
        let (width, height) = on.size;
        let color = |x: u32, y: u32| (x | y << 12).wrapping_add(seed).wrapping_mul(0x9e37_79b9);
        let pixels: Vec<u32> = (0..height).flat_map(|y| (0..width).map(move |x| color(x, y))).collect();
        // SAFETY: as many rows of as many pixels as the texture has.
        unsafe {
            self.context.UpdateSubresource(&on.texture, 0, None, pixels.as_ptr().cast(), width * 4, 0);
        }
        // It waits for the card.
        assert!(self.look(on) == pixels);
        pixels
    }

    pub fn look(&self, on: &Canvas) -> Vec<u32> {
        let (mut copy, mut of_canvas) = (None, D3D11_TEXTURE2D_DESC::default());
        // SAFETY: a place for the description.
        unsafe { on.texture.GetDesc(&mut of_canvas) };
        let desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            ..of_canvas
        };
        let mut there = D3D11_MAPPED_SUBRESOURCE::default();
        let mut pixels = Vec::new();
        // SAFETY: a copy in memory with these many rows, each `RowPitch` bytes long, until it is unmapped.
        unsafe {
            self.device.CreateTexture2D(&desc, None, Some(&mut copy)).unwrap();
            let copy = copy.unwrap();
            self.context.CopyResource(&copy, &on.texture);
            self.context.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut there)).unwrap();
            for row in 0..on.size.1 as usize {
                let first = there.pData.cast::<u8>().add(row * there.RowPitch as usize).cast::<u32>();
                pixels.extend_from_slice(std::slice::from_raw_parts(first, on.size.0 as usize));
            }
            self.context.Unmap(&copy, 0);
        }
        pixels
    }
}
