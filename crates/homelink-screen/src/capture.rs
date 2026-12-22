//! Screen capture with the DXGI Desktop Duplication API.
//!
//! Windows hands over the composed desktop image straight from the graphics
//! card, and only when something on screen changed. The mouse pointer is not
//! part of that image; the viewer draws its own.

use anyhow::{anyhow, bail, Context, Result};
use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput, IDXGIOutput1,
    IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO,
};

pub enum Captured {
    /// A new image was copied; the closure passed to `next_frame` has run.
    Frame,
    /// Nothing on screen changed within the timeout.
    Unchanged,
    /// The desktop was switched or resized (lock screen, UAC prompt, new
    /// resolution). The capturer must be created again.
    Lost,
}

pub struct Capturer {
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    /// Where this monitor sits on the Windows desktop, in pixels.
    pub desktop: RECT,
    pub adapter_name: String,
}

/// The monitor Windows calls primary: the one whose top-left corner is (0, 0).
fn primary_output(factory: &IDXGIFactory1) -> Result<(IDXGIAdapter1, IDXGIOutput, RECT)> {
    let mut first = None;
    for a in 0.. {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(a) }) else { break };
        for o in 0.. {
            let Ok(output) = (unsafe { adapter.EnumOutputs(o) }) else { break };
            let desc = unsafe { output.GetDesc()? };
            if !desc.AttachedToDesktop.as_bool() {
                continue;
            }
            let rect = desc.DesktopCoordinates;
            if rect.left == 0 && rect.top == 0 {
                return Ok((adapter, output, rect));
            }
            first.get_or_insert((adapter.clone(), output, rect));
        }
    }
    first.ok_or_else(|| anyhow!("no monitor is attached to this PC"))
}

impl Capturer {
    pub fn new() -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().context("DXGI is not available")?;
            let (adapter, output, desktop) = primary_output(&factory)?;
            let adapter_desc = adapter.GetDesc1()?;
            let name_len = adapter_desc.Description.iter().position(|c| *c == 0).unwrap_or(0);
            let adapter_name = String::from_utf16_lossy(&adapter_desc.Description[..name_len]);

            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("cannot create a Direct3D 11 device")?;
            let device = device.ok_or_else(|| anyhow!("no Direct3D device"))?;
            let context = context.ok_or_else(|| anyhow!("no Direct3D context"))?;

            let output1: IDXGIOutput1 = output.cast()?;
            let duplication = output1
                .DuplicateOutput(&device)
                .context("Windows refused screen capture (another capture or a secure screen may be active)")?;

            // The real pixel size. The desktop rectangle is not used for this:
            // Windows reports it scaled down to a process that is not DPI aware.
            let mode = duplication.GetDesc().ModeDesc;
            let (width, height) = (mode.Width, mode.Height);
            // A CPU-readable copy of the frame.
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging: Option<ID3D11Texture2D> = None;
            device.CreateTexture2D(&desc, None, Some(&mut staging))?;
            let staging = staging.ok_or_else(|| anyhow!("no staging texture"))?;

            Ok(Self { context, duplication, staging, width, height, desktop, adapter_name })
        }
    }

    /// Waits up to `timeout_ms` for the screen to change. On a new image,
    /// `use_frame` gets the BGRA pixels and the number of bytes per row.
    pub fn next_frame(
        &mut self,
        timeout_ms: u32,
        use_frame: impl FnOnce(&[u8], usize),
    ) -> Result<Captured> {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            match self.duplication.AcquireNextFrame(timeout_ms, &mut info, &mut resource) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Captured::Unchanged),
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => return Ok(Captured::Lost),
                Err(e) => bail!("screen capture failed: {e}"),
            }
            // LastPresentTime is zero when only the mouse pointer moved.
            let texture = match resource {
                Some(resource) if info.LastPresentTime != 0 => resource.cast::<ID3D11Texture2D>()?,
                _ => {
                    self.duplication.ReleaseFrame().ok();
                    return Ok(Captured::Unchanged);
                }
            };
            self.context.CopyResource(&self.staging, &texture);
            self.duplication.ReleaseFrame().ok();

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let stride = mapped.RowPitch as usize;
            // SAFETY: while mapped, the staging texture is `height` rows of `stride` bytes.
            let pixels = std::slice::from_raw_parts(
                mapped.pData as *const u8,
                stride * self.height as usize,
            );
            use_frame(pixels, stride);
            self.context.Unmap(&self.staging, 0);
            Ok(Captured::Frame)
        }
    }
}
