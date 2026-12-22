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
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, CAPTUREBLT, DIB_RGB_COLORS, HBITMAP, HDC, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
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

/// Fast capture straight from the graphics card. Needs a monitor (or a
/// dummy plug) on the graphics output.
struct Dxgi {
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    width: u32,
    height: u32,
    /// Where this monitor sits on the Windows desktop, in pixels.
    desktop: RECT,
    adapter_name: String,
    monitors: u32,
    monitor: u32,
}

/// Every monitor in use, the one Windows calls primary (top-left corner at
/// (0, 0)) first, the rest left to right.
fn outputs(factory: &IDXGIFactory1) -> Result<Vec<(IDXGIAdapter1, IDXGIOutput, RECT)>> {
    let mut all = Vec::new();
    for a in 0.. {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(a) }) else { break };
        for o in 0.. {
            let Ok(output) = (unsafe { adapter.EnumOutputs(o) }) else { break };
            let desc = unsafe { output.GetDesc()? };
            if !desc.AttachedToDesktop.as_bool() {
                continue;
            }
            all.push((adapter.clone(), output, desc.DesktopCoordinates));
        }
    }
    all.sort_by_key(|(_, _, rect)| ((rect.left, rect.top) != (0, 0), rect.left, rect.top));
    if all.is_empty() {
        bail!("no monitor is attached to this PC");
    }
    Ok(all)
}

impl Dxgi {
    fn new(monitor: usize) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().context("DXGI is not available")?;
            let mut all = outputs(&factory)?;
            let monitors = all.len() as u32;
            // A monitor that was unplugged falls back to the primary one.
            let monitor = if monitor < all.len() { monitor } else { 0 };
            let (adapter, output, desktop) = all.swap_remove(monitor);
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

            Ok(Self { context, duplication, staging, width, height, desktop, adapter_name, monitors, monitor: monitor as u32 })
        }
    }

    /// Waits up to `timeout_ms` for the screen to change. On a new image,
    /// `use_frame` gets the BGRA pixels and the number of bytes per row.
    fn next_frame(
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

/// Plain Windows screen copy. Slower, but it works where the fast way does
/// not: most importantly on a PC with no monitor plugged in, where Windows
/// still keeps a (small) desktop.
struct Gdi {
    screen: HDC,
    memory: HDC,
    bitmap: HBITMAP,
    bits: *const u8,
    width: u32,
    height: u32,
    previous: Vec<u8>,
}

impl Gdi {
    fn new() -> Result<Self> {
        unsafe {
            let width = GetSystemMetrics(SM_CXSCREEN);
            let height = GetSystemMetrics(SM_CYSCREEN);
            if width <= 0 || height <= 0 {
                bail!("Windows reports no desktop to capture");
            }
            let screen = GetDC(None);
            if screen.is_invalid() {
                bail!("cannot open the screen for copying");
            }
            let memory = CreateCompatibleDC(Some(screen));
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    // Negative: rows run top to bottom, like every other frame here.
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) if !bits.is_null() => bitmap,
                _ => {
                    let _ = DeleteDC(memory);
                    ReleaseDC(None, screen);
                    bail!("cannot allocate the screen copy");
                }
            };
            SelectObject(memory, bitmap.into());
            Ok(Self {
                screen,
                memory,
                bitmap,
                bits: bits as *const u8,
                width: width as u32,
                height: height as u32,
                previous: Vec::new(),
            })
        }
    }

    fn next_frame(&mut self, timeout_ms: u32, use_frame: impl FnOnce(&[u8], usize)) -> Result<Captured> {
        // There is no "wait for a change" here, so look at a steady pace.
        std::thread::sleep(std::time::Duration::from_millis(timeout_ms.min(12) as u64));
        unsafe {
            let copied = BitBlt(
                self.memory, 0, 0, self.width as i32, self.height as i32,
                Some(self.screen), 0, 0, SRCCOPY | CAPTUREBLT,
            );
            if copied.is_err() {
                // Typically the desktop was switched under us.
                return Ok(Captured::Lost);
            }
            let stride = self.width as usize * 4;
            // SAFETY: the bitmap is `height` rows of `stride` bytes and lives as long as `self`.
            let pixels = std::slice::from_raw_parts(self.bits, stride * self.height as usize);
            if self.previous == pixels {
                return Ok(Captured::Unchanged);
            }
            self.previous.clear();
            self.previous.extend_from_slice(pixels);
            use_frame(pixels, stride);
            Ok(Captured::Frame)
        }
    }
}

impl Drop for Gdi {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.memory);
            let _ = DeleteObject(self.bitmap.into());
            ReleaseDC(None, self.screen);
        }
    }
}

enum Method {
    Dxgi(Dxgi),
    Gdi(Gdi),
}

/// Captures the primary screen, by the best method that works on this PC.
pub struct Capturer {
    method: Method,
    pub width: u32,
    pub height: u32,
    /// Where this screen sits on the Windows desktop, in pixels.
    pub desktop: RECT,
    /// The graphics card, or a note that the slow method is in use.
    pub adapter_name: String,
    /// How many monitors this PC has, and which one this is (0 = primary).
    pub monitors: u32,
    pub monitor: u32,
}

impl Capturer {
    /// Captures the primary monitor.
    pub fn new() -> Result<Self> {
        Self::open(0)
    }

    /// Captures monitor number `monitor` (0 = primary).
    pub fn open(monitor: usize) -> Result<Self> {
        // HOMELINK_CAPTURE=gdi forces the fallback, for testing it.
        let forced = std::env::var("HOMELINK_CAPTURE").is_ok_and(|v| v.eq_ignore_ascii_case("gdi"));
        let fast = if forced { Err(anyhow!("turned off by HOMELINK_CAPTURE")) } else { Dxgi::new(monitor) };
        match fast {
            Ok(dxgi) => Ok(Self {
                width: dxgi.width,
                height: dxgi.height,
                desktop: dxgi.desktop,
                adapter_name: dxgi.adapter_name.clone(),
                monitors: dxgi.monitors,
                monitor: dxgi.monitor,
                method: Method::Dxgi(dxgi),
            }),
            Err(fast_error) => {
                let gdi = Gdi::new().map_err(|e| anyhow!("{fast_error:#}; and the fallback failed too: {e:#}"))?;
                tracing::debug!("fast screen capture is not available ({fast_error:#}); using the plain screen copy");
                Ok(Self {
                    width: gdi.width,
                    height: gdi.height,
                    desktop: RECT { left: 0, top: 0, right: gdi.width as i32, bottom: gdi.height as i32 },
                    adapter_name: "plain screen copy (no monitor or no fast capture)".to_string(),
                    monitors: 1,
                    monitor: 0,
                    method: Method::Gdi(gdi),
                })
            }
        }
    }

    /// True when the slow fallback is in use.
    pub fn is_fallback(&self) -> bool {
        matches!(self.method, Method::Gdi(_))
    }

    /// Waits up to `timeout_ms` for the screen to change. On a new image,
    /// `use_frame` gets the BGRA pixels and the number of bytes per row.
    pub fn next_frame(&mut self, timeout_ms: u32, use_frame: impl FnOnce(&[u8], usize)) -> Result<Captured> {
        match &mut self.method {
            Method::Dxgi(dxgi) => dxgi.next_frame(timeout_ms, use_frame),
            Method::Gdi(gdi) => gdi.next_frame(timeout_ms, use_frame),
        }
    }
}
