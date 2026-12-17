//! Windows-native capture: Windows Graphics Capture + D3D11 staging, with a
//! GDI `BitBlt` fallback for environments where WGC is unavailable.

use crate::capture::{
    CaptureBackend, CaptureError, CapturedFrame, StreamControl, StreamOptions, StreamStats,
    StreamSummary, StreamUpdate,
};
use crate::pipeline::{encode_bgra_to_jpeg, luma_thumbnail, ChangeGate, LatencyWindow};
use mda_platform::{CaptureConfig, MonitorInfo};
use std::mem::size_of;
use std::sync::atomic::Ordering;
use std::sync::Once;
use std::time::{Duration, Instant, SystemTime};
use windows::core::{Interface, BOOL};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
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
        let device_name = Some(name).filter(|name| !name.is_empty());
        let existing_ids: Vec<String> = list.iter().map(|m| m.info.id.clone()).collect();
        let id = stable_monitor_id(device_name.as_deref(), index, &existing_ids);
        let info = MonitorInfo {
            id,
            name: device_name,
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

/// Stable monitor identity: prefer the Win32 device name (e.g.
/// `\\.\DISPLAY1`) so hot-plugging/reordering displays does not change ids;
/// fall back to `display-{index}` when the device name is unavailable and
/// disambiguate duplicates with an index suffix.
fn stable_monitor_id(device_name: Option<&str>, index: usize, existing: &[String]) -> String {
    let base = device_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("display-{index}"));
    if !existing.iter().any(|id| id == &base) {
        return base;
    }
    let mut suffix = index;
    loop {
        let candidate = format!("{base}-{suffix}");
        if !existing.iter().any(|id| id == &candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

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

/// Persistent WGC session: keeps the D3D11 device, capture item, frame pool,
/// session and staging texture alive between frames.
struct WgcStream {
    d3d: D3dContext,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    staging_resource: Option<ID3D11Resource>,
    staging_desc: Option<D3D11_TEXTURE2D_DESC>,
}

impl WgcStream {
    fn start(target: &RawMonitor) -> Result<Self, CaptureError> {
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
        Ok(Self {
            d3d,
            pool,
            session,
            staging_resource: None,
            staging_desc: None,
        })
    }

    fn try_get_frame(&self) -> Option<Direct3D11CaptureFrame> {
        self.pool.TryGetNextFrame().ok()
    }

    fn extract(
        &mut self,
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

        let needs_staging = self.staging_desc.is_none_or(|current| {
            current.Width != staging_desc.Width
                || current.Height != staging_desc.Height
                || current.Format != staging_desc.Format
        });
        if needs_staging {
            let mut staging: Option<ID3D11Texture2D> = None;
            unsafe {
                self.d3d
                    .device
                    .CreateTexture2D(&staging_desc, None, Some(&mut staging))
            }
            .map_err(|err| CaptureError::Wgc(windows_error("CreateTexture2D staging", err)))?;
            let staging =
                staging.ok_or_else(|| CaptureError::Wgc("staging texture is null".into()))?;
            let staging_resource: ID3D11Resource = staging
                .cast()
                .map_err(|err| CaptureError::Wgc(windows_error("staging resource cast", err)))?;
            // `staging_resource` keeps the COM texture alive; only the resource
            // interface is needed for CopyResource/Map/Unmap.
            self.staging_resource = Some(staging_resource);
            self.staging_desc = Some(staging_desc);
        }

        let source_resource: ID3D11Resource = texture
            .cast()
            .map_err(|err| CaptureError::Wgc(windows_error("texture resource cast", err)))?;
        let staging_resource = self
            .staging_resource
            .as_ref()
            .ok_or_else(|| CaptureError::Wgc("staging resource missing".into()))?;
        unsafe {
            self.d3d
                .context
                .CopyResource(staging_resource, &source_resource)
        };

        let mut mapped = windows::Win32::Graphics::Direct3D11::D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.d3d
                .context
                .Map(staging_resource, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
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
        unsafe { self.d3d.context.Unmap(staging_resource, 0) };

        if packed.is_empty() {
            return Err(CaptureError::Wgc("mapped frame was empty".into()));
        }
        Ok((packed, desc.Width, desc.Height))
    }
}

impl Drop for WgcStream {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

fn capture_wgc(target: &RawMonitor) -> Result<(Vec<u8>, u32, u32), CaptureError> {
    let mut stream = WgcStream::start(target)?;
    let deadline = Instant::now() + Duration::from_millis(1500);
    let frame = loop {
        if let Some(frame) = stream.try_get_frame() {
            break frame;
        }
        if Instant::now() >= deadline {
            return Err(CaptureError::Wgc(
                "timed out waiting for first frame".into(),
            ));
        }
        std::thread::sleep(Duration::from_millis(4));
    };
    let extracted = stream.extract(&frame);
    let _ = frame.Close();
    extracted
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

fn advance_tick(previous: Instant, interval: Duration) -> Instant {
    let next = previous + interval;
    let now = Instant::now();
    if next <= now {
        now + interval
    } else {
        next
    }
}

/// Persistent, change-gated capture loop. Runs on the calling thread and
/// invokes `on_frame` for changed frames or heartbeat frames only.
pub fn run_capture_stream<F>(
    options: StreamOptions,
    mut on_frame: F,
) -> Result<StreamSummary, CaptureError>
where
    F: FnMut(StreamUpdate) -> StreamControl,
{
    init_process_dpi_awareness();
    let loop_started = Instant::now();
    let fps = options.fps.clamp(1, 15);
    let interval = Duration::from_millis((1000 / u64::from(fps)).max(1));
    let max_edge = options.max_edge.clamp(320, 2560);
    let jpeg_quality = options.jpeg_quality.clamp(30, 95);
    let heartbeat = options.heartbeat.max(Duration::from_millis(200));

    let monitors = raw_monitors()?;
    let target = select_monitor(&monitors, options.monitor_id.as_deref())?.clone();
    let mut stats = StreamStats::default();
    let mut recent_capture = LatencyWindow::new(64);
    let mut recent_encode = LatencyWindow::new(64);
    let mut recent_tick = LatencyWindow::new(64);
    let mut recent_emit_interval = LatencyWindow::new(64);
    let mut gate = ChangeGate::new(options.change_threshold, heartbeat);
    let mut seq = 0u64;
    let mut backend = CaptureBackend::Wgc;
    let mut last_frame: Option<(Vec<u8>, u32, u32)> = None;

    let mut wgc = match WgcStream::start(&target) {
        Ok(stream) => Some(stream),
        Err(_) => {
            backend = CaptureBackend::Gdi;
            None
        }
    };

    // Acquire the first WGC frame while still allowing a clean GDI fallback.
    if let Some(stream) = wgc.as_mut() {
        let deadline = Instant::now() + Duration::from_millis(1500);
        let mut first: Option<Direct3D11CaptureFrame> = None;
        while !options.stop.load(Ordering::Relaxed) {
            if let Some(frame) = stream.try_get_frame() {
                first = Some(frame);
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        match first {
            Some(frame) => {
                let extracted = stream.extract(&frame);
                let _ = frame.Close();
                match extracted {
                    Ok((pixels, width, height)) => last_frame = Some((pixels, width, height)),
                    Err(_) => {
                        wgc = None;
                        backend = CaptureBackend::Gdi;
                    }
                }
            }
            None => {
                if options.stop.load(Ordering::Relaxed) {
                    return Ok(StreamSummary {
                        frames_seen: 0,
                        frames_emitted: 0,
                        frames_skipped: 0,
                        stop_requested: true,
                        duration_ms: loop_started.elapsed().as_millis() as u64,
                        backend: Some(backend),
                        stats,
                    });
                }
                wgc = None;
                backend = CaptureBackend::Gdi;
            }
        }
    }

    let mut next_tick = Instant::now();
    let mut tick_count = 0u64;
    let mut total_tick_ms = 0f64;
    let mut last_emit_at: Option<Instant> = None;
    let mut stop_requested = false;

    while !options.stop.load(Ordering::Relaxed) {
        let mut tick_capture_ms = 0u64;

        if let Some(stream) = wgc.as_ref() {
            // Wait for the next tick while draining the pool and keeping the
            // newest frame (latest-frame-wins); older pending frames are closed.
            let mut pending: Option<Direct3D11CaptureFrame> = None;
            loop {
                while let Some(frame) = stream.try_get_frame() {
                    if let Some(old) = pending.replace(frame) {
                        let _ = old.Close();
                    }
                }
                let now = Instant::now();
                if now >= next_tick {
                    break;
                }
                if options.stop.load(Ordering::Relaxed) {
                    stop_requested = true;
                    break;
                }
                let wait = next_tick
                    .saturating_duration_since(now)
                    .min(Duration::from_millis(4))
                    .max(Duration::from_millis(1));
                std::thread::sleep(wait);
            }
            if stop_requested {
                if let Some(frame) = pending {
                    let _ = frame.Close();
                }
                break;
            }
            if let Some(frame) = pending {
                let extract_started = Instant::now();
                let extracted = wgc
                    .as_mut()
                    .map(|stream| stream.extract(&frame))
                    .unwrap_or_else(|| {
                        Err(CaptureError::Wgc(
                            "WGC stream disappeared while extracting frame".into(),
                        ))
                    });
                let _ = frame.Close();
                match extracted {
                    Ok((pixels, width, height)) => {
                        last_frame = Some((pixels, width, height));
                        tick_capture_ms = extract_started.elapsed().as_millis() as u64;
                        recent_capture.record(tick_capture_ms);
                    }
                    Err(err) => return Err(err),
                }
            }
        } else {
            // GDI fallback has no persistent session: sample at the tick rate.
            while Instant::now() < next_tick {
                if options.stop.load(Ordering::Relaxed) {
                    stop_requested = true;
                    break;
                }
                let wait = next_tick
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(4))
                    .max(Duration::from_millis(1));
                std::thread::sleep(wait);
            }
            if stop_requested {
                break;
            }
            let capture_started = Instant::now();
            let (pixels, width, height) = capture_gdi(&target)?;
            tick_capture_ms = capture_started.elapsed().as_millis() as u64;
            recent_capture.record(tick_capture_ms);
            last_frame = Some((pixels, width, height));
        }

        let Some((pixels, width, height)) = last_frame.as_ref() else {
            next_tick = advance_tick(next_tick, interval);
            continue;
        };

        let tick_started = Instant::now();
        let thumbnail = luma_thumbnail(pixels, *width, *height);
        let decision = gate.evaluate(thumbnail, tick_started);
        stats.frames_seen += 1;
        stats.last_diff = decision.diff;

        if decision.emit {
            let encode_started = Instant::now();
            let encoded = encode_bgra_to_jpeg(pixels, *width, *height, max_edge, jpeg_quality)?;
            let encode_ms = encode_started.elapsed().as_millis() as u64;
            recent_encode.record(encode_ms);
            let emitted_at = Instant::now();
            let emit_interval_ms = match last_emit_at {
                Some(last) => {
                    let interval_ms = emitted_at.duration_since(last).as_millis() as u64;
                    recent_emit_interval.record(interval_ms);
                    interval_ms as f64
                }
                None => 0.0,
            };
            last_emit_at = Some(emitted_at);
            if stats.frames_emitted > 0 {
                let count = stats.frames_emitted as f64;
                stats.avg_emit_interval_ms =
                    (stats.avg_emit_interval_ms * (count - 1.0) + emit_interval_ms) / count;
            } else {
                stats.avg_emit_interval_ms = emit_interval_ms;
            }
            stats.frames_emitted += 1;
            stats.last_encode_ms = encode_ms;
            stats.last_capture_ms = tick_capture_ms;
            stats.recent_capture_ms = recent_capture.summary();
            stats.recent_encode_ms = recent_encode.summary();
            stats.recent_tick_ms = recent_tick.summary();
            stats.recent_emit_interval_ms = recent_emit_interval.summary();
            seq += 1;
            let update = StreamUpdate {
                seq,
                captured_at: SystemTime::now(),
                jpeg: encoded.bytes,
                width: encoded.width,
                height: encoded.height,
                source_width: *width,
                source_height: *height,
                monitor_id: target.info.id.clone(),
                backend,
                reason: decision.reason,
                diff: decision.diff,
                capture_ms: tick_capture_ms,
                encode_ms,
                stats: stats.clone(),
            };
            if matches!(on_frame(update), StreamControl::Stop) {
                stop_requested = true;
                break;
            }
        } else {
            stats.frames_skipped += 1;
        }

        tick_count += 1;
        let tick_ms = tick_started.elapsed();
        total_tick_ms += tick_ms.as_secs_f64() * 1000.0;
        recent_tick.record(tick_ms.as_millis() as u64);
        stats.avg_tick_ms = total_tick_ms / tick_count as f64;
        // Materialize the summary only in the emitted-update block above and
        // in the final summary after the loop, avoiding allocation/sorting on
        // every skipped tick. Emitted updates and the final summary still
        // compute from the full recorded window.
        next_tick = advance_tick(next_tick, interval);
    }

    stats.recent_capture_ms = recent_capture.summary();
    stats.recent_encode_ms = recent_encode.summary();
    stats.recent_tick_ms = recent_tick.summary();
    stats.recent_emit_interval_ms = recent_emit_interval.summary();

    Ok(StreamSummary {
        frames_seen: stats.frames_seen,
        frames_emitted: stats.frames_emitted,
        frames_skipped: stats.frames_skipped,
        stop_requested: stop_requested || options.stop.load(Ordering::Relaxed),
        duration_ms: loop_started.elapsed().as_millis() as u64,
        backend: Some(backend),
        stats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_monitor_id_prefers_device_name_and_disambiguates() {
        assert_eq!(
            stable_monitor_id(Some(r"\\.\DISPLAY1"), 0, &[]),
            r"\\.\DISPLAY1"
        );
        assert_eq!(stable_monitor_id(None, 2, &[]), "display-2");
        assert_eq!(stable_monitor_id(Some("  "), 1, &[]), "display-1");
        let existing = vec![r"\\.\DISPLAY1".to_string()];
        assert_eq!(
            stable_monitor_id(Some(r"\\.\DISPLAY1"), 1, &existing),
            r"\\.\DISPLAY1-1"
        );
        let existing = vec![r"\\.\DISPLAY1".to_string(), r"\\.\DISPLAY1-1".to_string()];
        assert_eq!(
            stable_monitor_id(Some(r"\\.\DISPLAY1"), 1, &existing),
            r"\\.\DISPLAY1-2"
        );
        let existing = vec!["display-0".to_string()];
        assert_eq!(stable_monitor_id(None, 0, &existing), "display-0-0");
    }
}
