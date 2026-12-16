//! Windows-native capture: Windows Graphics Capture + D3D11 staging, with a
//! GDI `BitBlt` fallback for environments where WGC is unavailable.

use crate::capture::{CaptureBackend, CaptureError, CapturedFrame};
use crate::pipeline::encode_bgra_to_jpeg;
use mda_platform::{CaptureConfig, MonitorInfo};
use std::mem::size_of;
use std::sync::Once;
use std::time::{Duration, Instant, SystemTime};
use windows::core::{Interface, BOOL};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HMODULE, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Resource, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
    EnumDisplayMonitors, GetDC, GetDIBits, GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HDC, HGDIOBJ, HMONITOR, MONITORINFO,
    MONITORINFOEXW, SRCCOPY,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

static INIT: Once = Once::new();

/// Best-effort process setup: per-monitor v2 DPI awareness (so monitor rects
/// and normalized coordinates are physical pixels) and WinRT activation.
pub fn init_process_dpi_awareness() {
    INIT.call_once(|| unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    });
}

#[derive(Clone)]
struct RawMonitor {
    info: MonitorInfo,
    hmonitor: HMONITOR,
    rect: RECT,
}

fn windows_error(prefix: &str, err: windows::core::Error) -> String {
    format!("{prefix}: {err}")
}

fn raw_monitors() -> Result<Vec<RawMonitor>, CaptureError> {
    let mut raw: Vec<RawMonitor> = Vec::new();
    let raw_ptr = &mut raw as *mut Vec<RawMonitor>;
    let ok = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor_proc),
            LPARAM(raw_ptr as isize),
        )
    };
    if !ok.as_bool() || raw.is_empty() {
        return Err(CaptureError::NoMonitors);
    }
    Ok(raw)
}

unsafe extern "system" fn enum_monitor_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    if lparam.0 == 0 {
        return BOOL(1);
    }
    let list = &mut *(lparam.0 as *mut Vec<RawMonitor>);
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(hmonitor, &mut info.monitorInfo as *mut MONITORINFO).as_bool() {
        let device_len = info
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDevice.len());
        let name = String::from_utf16_lossy(&info.szDevice[..device_len]);
        let rect = info.monitorInfo.rcMonitor;
        let index = list.len();
        let info = MonitorInfo {
            id: format!("display-{index}"),
            name: Some(name).filter(|name| !name.is_empty()),
            x: rect.left,
            y: rect.top,
            width: (rect.right - rect.left).max(0) as u32,
            height: (rect.bottom - rect.top).max(0) as u32,
            scale_factor: 1.0,
            primary: (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0,
        };
        list.push(RawMonitor {
            info,
            hmonitor,
            rect,
        });
    }
    BOOL(1)
}

// Windows defines MONITORINFOF_PRIMARY as 1; declaring it locally avoids
// depending on the constant's typed-wrapper shape across windows-rs versions.
const MONITORINFOF_PRIMARY: u32 = 1;

pub fn list_monitors() -> Result<Vec<MonitorInfo>, CaptureError> {
    init_process_dpi_awareness();
    Ok(raw_monitors()?.into_iter().map(|m| m.info).collect())
}

fn select_monitor<'a>(
    monitors: &'a [RawMonitor],
    monitor_id: Option<&str>,
) -> Result<&'a RawMonitor, CaptureError> {
    match monitor_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some("primary") | None => monitors
            .iter()
            .find(|m| m.info.primary)
            .or_else(|| monitors.first())
            .ok_or(CaptureError::NoMonitors),
        Some(id) => monitors
            .iter()
            .find(|m| m.info.id == id)
            .ok_or_else(|| CaptureError::MonitorNotFound(id.to_string())),
    }
}

struct D3dContext {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt_device: IDirect3DDevice,
}

impl D3dContext {
    fn create() -> Result<Self, CaptureError> {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .map_err(|err| CaptureError::Wgc(windows_error("D3D11CreateDevice", err)))?;
        let device = device.ok_or_else(|| CaptureError::Wgc("D3D11 device is null".into()))?;
        let context =
            context.ok_or_else(|| CaptureError::Wgc("D3D11 immediate context is null".into()))?;
        let dxgi_device: IDXGIDevice = device
            .cast()
            .map_err(|err| CaptureError::Wgc(windows_error("IDXGIDevice cast", err)))?;
        let inspectable =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }.map_err(|err| {
                CaptureError::Wgc(windows_error("CreateDirect3D11DeviceFromDXGIDevice", err))
            })?;
        let winrt_device: IDirect3DDevice = inspectable
            .cast()
            .map_err(|err| CaptureError::Wgc(windows_error("IDirect3DDevice cast", err)))?;
        Ok(Self {
            device,
            context,
            winrt_device,
        })
    }
}

pub fn capture(
    monitor_id: Option<&str>,
    config: &CaptureConfig,
) -> Result<CapturedFrame, CaptureError> {
    init_process_dpi_awareness();
    let started = Instant::now();
    let monitors = raw_monitors()?;
    let target = select_monitor(&monitors, monitor_id)?;

    let (pixels, source_width, source_height, backend) = match capture_wgc(target) {
        Ok((pixels, width, height)) => (pixels, width, height, CaptureBackend::Wgc),
        Err(_wgc_error) => {
            // Seamless fallback: WGC can be unavailable in some remote/older
            // desktops, while GDI still produces usable frames.
            let (pixels, width, height) = capture_gdi(target)?;
            (pixels, width, height, CaptureBackend::Gdi)
        }
    };

    let encoded = encode_bgra_to_jpeg(
        &pixels,
        source_width,
        source_height,
        config.max_edge,
        config.jpeg_quality,
    )?;
    let duration_ms = started.elapsed().as_millis() as u64;
    Ok(CapturedFrame {
        monitor_id: target.info.id.clone(),
        width: encoded.width,
        height: encoded.height,
        source_width,
        source_height,
        backend,
        duration_ms,
        jpeg: encoded.bytes,
        captured_at: SystemTime::now(),
    })
}

fn capture_wgc(target: &RawMonitor) -> Result<(Vec<u8>, u32, u32), CaptureError> {
    let d3d = D3dContext::create()?;
    let interop: IGraphicsCaptureItemInterop =
        windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|err| CaptureError::Wgc(windows_error("capture interop factory", err)))?;
    let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(target.hmonitor) }
        .map_err(|err| CaptureError::Wgc(windows_error("CreateForMonitor", err)))?;
    let item_size = item
        .Size()
        .map_err(|err| CaptureError::Wgc(windows_error("capture item size", err)))?;
    if item_size.Width <= 0 || item_size.Height <= 0 {
        return Err(CaptureError::Wgc("capture item has empty size".into()));
    }
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &d3d.winrt_device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        item_size,
    )
    .map_err(|err| CaptureError::Wgc(windows_error("CreateFreeThreaded frame pool", err)))?;
    let session = pool
        .CreateCaptureSession(&item)
        .map_err(|err| CaptureError::Wgc(windows_error("CreateCaptureSession", err)))?;
    let _ = session.SetIsCursorCaptureEnabled(true);
    session
        .StartCapture()
        .map_err(|err| CaptureError::Wgc(windows_error("StartCapture", err)))?;

    let deadline = Instant::now() + Duration::from_millis(1500);
    let frame_result = loop {
        match pool.TryGetNextFrame() {
            Ok(frame) => break Ok(frame),
            Err(err) => {
                if Instant::now() >= deadline {
                    break Err(CaptureError::Wgc(windows_error(
                        "timed out waiting for first frame",
                        err,
                    )));
                }
                std::thread::sleep(Duration::from_millis(4));
            }
        }
    };

    let result = match frame_result {
        Ok(frame) => {
            let extracted = extract_frame(&d3d, &frame);
            let _ = frame.Close();
            extracted
        }
        Err(err) => Err(err),
    };

    let _ = session.Close();
    let _ = pool.Close();
    result
}

fn extract_frame(
    d3d: &D3dContext,
    frame: &Direct3D11CaptureFrame,
) -> Result<(Vec<u8>, u32, u32), CaptureError> {
    let surface = frame
        .Surface()
        .map_err(|err| CaptureError::Wgc(windows_error("frame.Surface", err)))?;
    let access: IDirect3DDxgiInterfaceAccess = surface
        .cast()
        .map_err(|err| CaptureError::Wgc(windows_error("DXGI interface access cast", err)))?;
    let texture: ID3D11Texture2D = unsafe { access.GetInterface() }
        .map_err(|err| CaptureError::Wgc(windows_error("frame texture GetInterface", err)))?;

    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut desc) };
    if desc.Width == 0 || desc.Height == 0 {
        return Err(CaptureError::Wgc("captured texture is empty".into()));
    }
    if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
        return Err(CaptureError::Wgc(format!(
            "unexpected WGC texture format {:?}",
            desc.Format
        )));
    }

    let mut staging_desc = desc;
    staging_desc.Usage = D3D11_USAGE_STAGING;
    staging_desc.BindFlags = 0;
    staging_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    staging_desc.MiscFlags = 0;

    let mut staging: Option<ID3D11Texture2D> = None;
    unsafe {
        d3d.device
            .CreateTexture2D(&staging_desc, None, Some(&mut staging))
    }
    .map_err(|err| CaptureError::Wgc(windows_error("CreateTexture2D staging", err)))?;
    let staging = staging.ok_or_else(|| CaptureError::Wgc("staging texture is null".into()))?;
    let source_resource: ID3D11Resource = texture
        .cast()
        .map_err(|err| CaptureError::Wgc(windows_error("texture resource cast", err)))?;
    let staging_resource: ID3D11Resource = staging
        .cast()
        .map_err(|err| CaptureError::Wgc(windows_error("staging resource cast", err)))?;
    unsafe {
        d3d.context
            .CopyResource(&staging_resource, &source_resource)
    };

    let mut mapped = windows::Win32::Graphics::Direct3D11::D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        d3d.context
            .Map(&staging_resource, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
    }
    .map_err(|err| CaptureError::Wgc(windows_error("Map staging texture", err)))?;

    let width = desc.Width as usize;
    let height = desc.Height as usize;
    let row_pitch = mapped.RowPitch as usize;
    let row_bytes = width * 4;
    let mut packed = Vec::new();
    if !mapped.pData.is_null() && row_pitch >= row_bytes {
        let total = row_pitch
            .checked_mul(height)
            .ok_or_else(|| CaptureError::Wgc("frame size overflow".into()))?;
        let source = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, total) };
        packed.resize(row_bytes * height, 0);
        for y in 0..height {
            let src_start = y * row_pitch;
            let dst_start = y * row_bytes;
            packed[dst_start..dst_start + row_bytes]
                .copy_from_slice(&source[src_start..src_start + row_bytes]);
        }
    }
    unsafe { d3d.context.Unmap(&staging_resource, 0) };

    if packed.is_empty() {
        return Err(CaptureError::Wgc("mapped frame was empty".into()));
    }
    Ok((packed, desc.Width, desc.Height))
}

fn capture_gdi(target: &RawMonitor) -> Result<(Vec<u8>, u32, u32), CaptureError> {
    let width = target.rect.right - target.rect.left;
    let height = target.rect.bottom - target.rect.top;
    if width <= 0 || height <= 0 {
        return Err(CaptureError::Gdi("monitor has empty bounds".into()));
    }
    let width_u = width as u32;
    let height_u = height as u32;
    let total = (width_u as usize)
        .checked_mul(height_u as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| CaptureError::Gdi("monitor dimensions overflow".into()))?;

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.0.is_null() {
            return Err(CaptureError::Gdi("GetDC(NULL) returned null".into()));
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.0.is_null() {
            ReleaseDC(None, screen_dc);
            return Err(CaptureError::Gdi("CreateCompatibleDC failed".into()));
        }
        let bitmap = CreateCompatibleBitmap(screen_dc, width, height);
        if bitmap.0.is_null() {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return Err(CaptureError::Gdi("CreateCompatibleBitmap failed".into()));
        }
        let old = SelectObject(mem_dc, HGDIOBJ(bitmap.0));
        let rop = windows::Win32::Graphics::Gdi::ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0);
        let bitblt = BitBlt(
            mem_dc,
            0,
            0,
            width,
            height,
            Some(screen_dc),
            target.rect.left,
            target.rect.top,
            rop,
        );

        let result: Result<Vec<u8>, CaptureError> = if let Err(err) = bitblt {
            Err(CaptureError::Gdi(windows_error("BitBlt", err)))
        } else {
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = width;
            bmi.bmiHeader.biHeight = -height; // top-down DIB
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB.0;
            let mut buffer = vec![0u8; total];
            let lines = GetDIBits(
                mem_dc,
                bitmap,
                0,
                height_u,
                Some(buffer.as_mut_ptr() as *mut core::ffi::c_void),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            if lines == 0 {
                Err(CaptureError::Gdi("GetDIBits returned 0 lines".into()))
            } else {
                Ok(buffer)
            }
        };

        SelectObject(mem_dc, old);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        result.map(|pixels| (pixels, width_u, height_u))
    }
}
