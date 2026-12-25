//! Graphics devices: D3D11 on the low-power (integrated) GPU, Direct2D,
//! DirectWrite, and the Windows compositor with its D2D interop device.

use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::UI::Composition::{CompositionDrawingSurface, CompositionGraphicsDevice, Compositor};
use windows::Win32::Graphics::Direct2D::{D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1CreateFactory, ID2D1Device, ID2D1Factory1};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device};
use windows::Win32::Graphics::DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_GPU_PREFERENCE_MINIMUM_POWER, IDXGIAdapter1, IDXGIDevice, IDXGIDevice3, IDXGIFactory6};
use windows::Win32::System::Memory::{HeapOptimizeResources, HeapSetInformation};
use windows::Win32::System::SystemServices::{HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION, HEAP_OPTIMIZE_RESOURCES_INFORMATION};
use windows::Win32::System::WinRT::Composition::ICompositorInterop;
use windows::core::{Interface, Result};

#[derive(Clone)]
pub struct RenderDevice {
    pub d3d: ID3D11Device,
    pub d2d_factory: ID2D1Factory1,
    pub d2d: ID2D1Device,
    pub dwrite: IDWriteFactory,
    pub compositor: Compositor,
    pub graphics: CompositionGraphicsDevice,
}

/// Whether a new graphics device can be made now (a driver that restarts
/// takes a moment).
pub fn works() -> bool {
    create_d3d().is_ok()
}

fn create_d3d() -> Result<ID3D11Device> {
    unsafe {
        // Integrated GPU first, so the NVIDIA GPU can stay asleep.
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_MINIMUM_POWER)?;

        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_0];
        let mut d3d = None;
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut d3d),
            None,
            None,
        )?;
        d3d.ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))
    }
}

impl RenderDevice {
    /// Needs a DispatcherQueue on the current thread (created in `main`).
    pub fn new() -> Result<Self> {
        let d3d = create_d3d()?;
        unsafe {
            let d2d_factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dxgi_device: IDXGIDevice = d3d.cast()?;
            let d2d = d2d_factory.CreateDevice(&dxgi_device)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            let compositor = Compositor::new()?;
            let interop: ICompositorInterop = compositor.cast()?;
            let graphics = interop.CreateGraphicsDevice(&d2d)?;

            Ok(Self { d3d, d2d_factory, d2d, dwrite, compositor, graphics })
        }
    }

    /// Nothing will be drawn for a while: hands back the memory that Direct2D,
    /// the graphics driver and the heaps keep for the next time. Drawing
    /// simply takes it again.
    pub fn rest(&self) {
        unsafe {
            self.d2d.ClearResources(0);
            // What was let go of only goes once the driver has been told.
            if let Ok(c) = self.d3d.GetImmediateContext() {
                c.Flush();
            }
            if let Ok(d) = self.d3d.cast::<IDXGIDevice3>() {
                d.Trim();
            }
            let all = HEAP_OPTIMIZE_RESOURCES_INFORMATION { Version: HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION, Flags: 0 };
            if let Err(e) = HeapSetInformation(None, HeapOptimizeResources, Some((&raw const all).cast()), size_of_val(&all)) {
                crate::log::debug(&format!("heaps keep their spare memory: {e}"));
            }
        }
    }

    /// A premultiplied BGRA surface for D2D drawing, in physical pixels.
    pub fn create_surface(&self, w: f32, h: f32) -> Result<CompositionDrawingSurface> {
        self.graphics.CreateDrawingSurface(
            windows::Foundation::Size { Width: w.max(1.0), Height: h.max(1.0) },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )
    }
}

#[cfg(test)]
pub mod tests {
    /// What this process holds: private bytes (MB), and how much of that its
    /// heaps have in use and reserved from Windows (MB).
    pub fn memory() -> String {
        #[repr(C)]
        #[derive(Default)]
        struct Counters([u32; 2], [usize; 9]);
        #[repr(C)]
        #[derive(Default)]
        struct Summary(u32, usize, usize, usize, usize);
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn K32GetProcessMemoryInfo(p: isize, c: *mut Counters, n: u32) -> i32;
            fn GetProcessHeaps(n: u32, h: *mut isize) -> u32;
            fn HeapSummary(h: isize, f: u32, s: *mut Summary) -> i32;
        }
        let (mut c, mut heaps) = (Counters::default(), [0isize; 64]);
        c.0[0] = size_of::<Counters>() as u32;
        let (mut used, mut held) = (0, 0);
        unsafe {
            K32GetProcessMemoryInfo(-1, &mut c, size_of::<Counters>() as u32);
            let n = GetProcessHeaps(64, heaps.as_mut_ptr()).min(64);
            for h in &heaps[..n as usize] {
                let mut s = Summary(size_of::<Summary>() as u32, 0, 0, 0, 0);
                HeapSummary(*h, 0, &mut s);
                used += s.1;
                held += s.2;
            }
        }
        let mb = |b: usize| b as f64 / 1048576.0;
        format!("private {:.1} MB, heaps use {:.1} of {:.1}", mb(c.1[8]), mb(used), mb(held))
    }
}
