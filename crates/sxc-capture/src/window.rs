use anyhow::{anyhow, Context, Result};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{debug, warn};
use windows::core::{factory, Interface};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowLongW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, GWL_EXSTYLE,
    PW_RENDERFULLCONTENT, WS_EX_TOOLWINDOW,
};
use windows_core::BOOL;

use crate::dxgi::{is_monitor_hdr, CapturedFrame, GpuCapturedFrame, ScreenCaptureSource};
use crate::hdr::{query_sdr_white_multiplier, HdrToSdrLut};
use crate::monitors::enumerate_monitors;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub process_name: String,
    pub title: String,
    pub width: u32,
    pub height: u32,
}

pub fn enumerate_windows() -> Result<Vec<WindowInfo>> {
    let proc_map = enumerate_process_map();
    let self_pid = std::process::id();

    let mut raw_list: Vec<(isize, u32, String, u32, u32)> = Vec::new();
    unsafe {
        let ptr = &mut raw_list as *mut Vec<(isize, u32, String, u32, u32)>;
        let _ = EnumWindows(Some(enum_windows_cb), LPARAM(ptr as isize));
    }

    let mut windows = Vec::new();
    for (hwnd, pid, title, width, height) in raw_list {
        if pid == 0 || pid == self_pid {
            continue;
        }
        let process_name = proc_map
            .get(&pid)
            .cloned()
            .unwrap_or_else(|| format!("PID {pid}"));
        let lower_proc = process_name.to_ascii_lowercase();
        if lower_proc == "textinputhost.exe" || title == "Program Manager" {
            continue;
        }
        windows.push(WindowInfo {
            hwnd,
            pid,
            process_name,
            title,
            width,
            height,
        });
    }

    windows.sort_by(|a, b| {
        a.process_name
            .to_ascii_lowercase()
            .cmp(&b.process_name.to_ascii_lowercase())
            .then_with(|| a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase()))
    });

    Ok(windows)
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
        return BOOL(1);
    }

    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return BOOL(1);
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = GetWindowTextW(hwnd, &mut buf);
    if copied <= 0 {
        return BOOL(1);
    }
    let title = String::from_utf16_lossy(&buf[..copied as usize])
        .trim()
        .to_string();
    if title.is_empty() {
        return BOOL(1);
    }

    let mut rect = RECT::default();
    if GetWindowRect(hwnd, &mut rect).is_err() {
        return BOOL(1);
    }
    let w = (rect.right - rect.left).max(0) as u32;
    let h = (rect.bottom - rect.top).max(0) as u32;
    if w < 120 || h < 80 {
        return BOOL(1);
    }

    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != 0 {
        let list = &mut *(lparam.0 as *mut Vec<(isize, u32, String, u32, u32)>);
        list.push((hwnd.0 as isize, pid, title, w, h));
    }
    BOOL(1)
}

fn enumerate_process_map() -> HashMap<u32, String> {
    let mut map = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return map;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                map.insert(entry.th32ProcessID, name);
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    map
}

pub struct WindowCapturer {
    hwnd: HWND,
    width: u32,
    height: u32,
    last_frame: Arc<Vec<u8>>,
    started_at: Instant,
    hdc_mem: HDC,
    hbmp: HBITMAP,
    old_obj: HGDIOBJ,
    bits_ptr: *mut core::ffi::c_void,
    dib_w: u32,
    dib_h: u32,
    wgc: Option<WgcWindowCapture>,
}

struct WgcWindowCapture {
    d3d_device: ID3D11Device,
    d3d_context: ID3D11DeviceContext,
    winrt_device: IDirect3DDevice,
    _item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    pixel_format: DirectXPixelFormat,
    pool_size: SizeInt32,
    staging: Option<ID3D11Texture2D>,
    staging_desc: (u32, u32, DXGI_FORMAT),
    gpu_copy: Option<ID3D11Texture2D>,
    gpu_copy_desc: (u32, u32, DXGI_FORMAT),
    sdr_white_mult: f32,
    hdr_lut: HdrToSdrLut,
}

impl WgcWindowCapture {
    fn open(hwnd: HWND) -> Result<Self> {
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };

        let mut d3d_device: Option<ID3D11Device> = None;
        let mut d3d_context: Option<ID3D11DeviceContext> = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d_device),
                None,
                Some(&mut d3d_context),
            )
        }
        .context("D3D11CreateDevice failed for WGC")?;

        let d3d_device = d3d_device.context("Missing WGC ID3D11Device")?;
        let d3d_context = d3d_context.context("Missing WGC ID3D11DeviceContext")?;
        Self::open_on_device(hwnd, d3d_device, d3d_context)
    }

    fn open_on_device(
        hwnd: HWND,
        d3d_device: ID3D11Device,
        d3d_context: ID3D11DeviceContext,
    ) -> Result<Self> {
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };

        let dxgi_device: IDXGIDevice = d3d_device.cast()?;
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }
            .context("CreateDirect3D11DeviceFromDXGIDevice failed")?;
        let winrt_device: IDirect3DDevice = inspectable.cast()?;

        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .context("IGraphicsCaptureItemInterop factory failed")?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd) }
            .context("GraphicsCaptureItem::CreateForWindow failed")?;

        let raw_size = item.Size().unwrap_or(SizeInt32 {
            Width: 1280,
            Height: 720,
        });
        let pool_size = SizeInt32 {
            Width: raw_size.Width.max(64),
            Height: raw_size.Height.max(64),
        };

        let (is_hdr, sdr_mult) = detect_window_hdr_settings(hwnd);
        let hdr_lut = HdrToSdrLut::new(sdr_mult);

        let preferred_fmt = if is_hdr {
            DirectXPixelFormat::R16G16B16A16Float
        } else {
            DirectXPixelFormat::B8G8R8A8UIntNormalized
        };

        let (pool, pixel_format) = match Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            preferred_fmt,
            2,
            pool_size,
        ) {
            Ok(p) => (p, preferred_fmt),
            Err(_) if preferred_fmt != DirectXPixelFormat::B8G8R8A8UIntNormalized => {
                let p = Direct3D11CaptureFramePool::CreateFreeThreaded(
                    &winrt_device,
                    DirectXPixelFormat::B8G8R8A8UIntNormalized,
                    2,
                    pool_size,
                )
                .context("CreateFreeThreaded BGRA fallback failed")?;
                (p, DirectXPixelFormat::B8G8R8A8UIntNormalized)
            }
            Err(e) => return Err(e).context("CreateFreeThreaded failed"),
        };

        let session = pool
            .CreateCaptureSession(&item)
            .context("CreateCaptureSession failed")?;
        let _ = session.SetIsCursorCaptureEnabled(true);
        let _ = session.SetIsBorderRequired(false);
        session.StartCapture().context("StartCapture failed")?;

        debug!(
            "WGC window capture started: {}x{} (HDR={is_hdr}, fmt={:?})",
            pool_size.Width, pool_size.Height, pixel_format
        );

        Ok(Self {
            d3d_device,
            d3d_context,
            winrt_device,
            _item: item,
            pool,
            session,
            pixel_format,
            pool_size,
            staging: None,
            staging_desc: (0, 0, DXGI_FORMAT(0)),
            gpu_copy: None,
            gpu_copy_desc: (0, 0, DXGI_FORMAT(0)),
            sdr_white_mult: sdr_mult,
            hdr_lut,
        })
    }

    fn ensure_gpu_copy(&mut self, w: u32, h: u32, fmt: DXGI_FORMAT) -> Result<ID3D11Texture2D> {
        if let Some(tex) = &self.gpu_copy {
            if self.gpu_copy_desc == (w, h, fmt) {
                return Ok(tex.clone());
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: fmt,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        unsafe { self.d3d_device.CreateTexture2D(&desc, None, Some(&mut tex)) }
            .context("CreateTexture2D(WGC GPU_COPY) failed")?;
        let tex = tex.context("Missing WGC GPU copy texture")?;
        self.gpu_copy = Some(tex.clone());
        self.gpu_copy_desc = (w, h, fmt);
        Ok(tex)
    }

    fn dimensions(&self) -> (u32, u32) {
        let w = ((self.pool_size.Width.max(64) as u32) & !1).max(64);
        let h = ((self.pool_size.Height.max(64) as u32) & !1).max(64);
        (w, h)
    }

    fn ensure_staging(&mut self, w: u32, h: u32, fmt: DXGI_FORMAT) -> Result<ID3D11Texture2D> {
        if let Some(tex) = &self.staging {
            if self.staging_desc == (w, h, fmt) {
                return Ok(tex.clone());
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: fmt,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        unsafe { self.d3d_device.CreateTexture2D(&desc, None, Some(&mut tex)) }
            .context("CreateTexture2D staging failed for WGC")?;
        let tex = tex.context("Missing WGC staging texture")?;
        self.staging = Some(tex.clone());
        self.staging_desc = (w, h, fmt);
        Ok(tex)
    }

    fn drain_latest_frame(&self) -> Option<Direct3D11CaptureFrame> {
        let mut latest: Option<Direct3D11CaptureFrame> = None;
        while let Ok(next) = self.pool.TryGetNextFrame() {
            if let Some(prev) = latest.replace(next) {
                let _ = prev.Close();
            }
        }
        latest
    }

    fn capture_frame(
        &mut self,
        timeout_ms: u32,
        last_frame: &mut Arc<Vec<u8>>,
        out_w: &mut u32,
        out_h: &mut u32,
        started_at: Instant,
    ) -> Result<Option<CapturedFrame>> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
        let mut frame = self.drain_latest_frame();
        while frame.is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
            frame = self.drain_latest_frame();
        }

        let Some(frame) = frame else {
            if last_frame.is_empty() {
                return Ok(None);
            }
            return Ok(Some(CapturedFrame {
                bgra: Arc::clone(last_frame),
                width: *out_w,
                height: *out_h,
                timestamp_us: started_at.elapsed().as_micros() as u64,
                is_duplicate: true,
            }));
        };

        let content_size = frame.ContentSize().unwrap_or(self.pool_size);
        if content_size.Width > 0
            && content_size.Height > 0
            && (content_size.Width != self.pool_size.Width
                || content_size.Height != self.pool_size.Height)
        {
            let _ = self.pool.Recreate(
                &self.winrt_device,
                self.pixel_format,
                2,
                content_size,
            );
            self.pool_size = content_size;
            self.staging = None;
            self.gpu_copy = None;
        }

        let surface = frame.Surface().context("WGC frame.Surface() failed")?;
        let access: IDirect3DDxgiInterfaceAccess = surface
            .cast()
            .context("WGC surface missing IDirect3DDxgiInterfaceAccess")?;
        let src_tex: ID3D11Texture2D = unsafe { access.GetInterface() }
            .context("WGC IDirect3DDxgiInterfaceAccess::GetInterface failed")?;

        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src_tex.GetDesc(&mut src_desc) };

        if src_desc.Width < 2 || src_desc.Height < 2 {
            let _ = frame.Close();
            return Ok(None);
        }

        let staging = self.ensure_staging(src_desc.Width, src_desc.Height, src_desc.Format)?;
        unsafe {
            self.d3d_context.CopyResource(&staging, &src_tex);
        }

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.d3d_context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        }
        .context("WGC staging Map failed")?;

        let raw_w = (content_size.Width.max(2) as u32).min(src_desc.Width);
        let raw_h = (content_size.Height.max(2) as u32).min(src_desc.Height);
        let w = (raw_w & !1).max(2);
        let h = (raw_h & !1).max(2);
        let row_bytes = (w as usize) * 4;
        let pitch = mapped.RowPitch as usize;
        let bits = mapped.pData.cast::<u8>();

        let dst_buf = Arc::make_mut(last_frame);
        dst_buf.resize(row_bytes * (h as usize), 0);

        if src_desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
            let src_stride_bytes = (w as usize) * 8;
            for r in 0..(h as usize) {
                let src_row = unsafe {
                    std::slice::from_raw_parts(bits.add(r * pitch), src_stride_bytes)
                };
                let dst_row = &mut dst_buf[r * row_bytes..(r + 1) * row_bytes];
                self.hdr_lut
                    .convert_rgba16f_row_to_bgra8(src_row, dst_row, w as usize);
            }
        } else {
            for r in 0..(h as usize) {
                let src_row = unsafe { std::slice::from_raw_parts(bits.add(r * pitch), row_bytes) };
                let dst_row = &mut dst_buf[r * row_bytes..(r + 1) * row_bytes];
                dst_row.copy_from_slice(src_row);
            }
        }

        unsafe {
            self.d3d_context.Unmap(&staging, 0);
        }
        let _ = frame.Close();

        *out_w = w;
        *out_h = h;

        Ok(Some(CapturedFrame {
            bgra: Arc::clone(last_frame),
            width: w,
            height: h,
            timestamp_us: started_at.elapsed().as_micros() as u64,
            is_duplicate: false,
        }))
    }

    fn capture_gpu_frame(
        &mut self,
        timeout_ms: u32,
        out_w: &mut u32,
        out_h: &mut u32,
        started_at: Instant,
    ) -> Result<Option<GpuCapturedFrame>> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
        let mut frame = self.drain_latest_frame();
        while frame.is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
            frame = self.drain_latest_frame();
        }

        let Some(frame) = frame else {
            let Some(tex) = &self.gpu_copy else {
                return Ok(None);
            };
            return Ok(Some(GpuCapturedFrame {
                texture: tex.clone(),
                width: *out_w,
                height: *out_h,
                sdr_white_multiplier: self.sdr_white_mult,
                timestamp_us: started_at.elapsed().as_micros() as u64,
                is_duplicate: true,
            }));
        };

        let content_size = frame.ContentSize().unwrap_or(self.pool_size);
        if content_size.Width > 0
            && content_size.Height > 0
            && (content_size.Width != self.pool_size.Width
                || content_size.Height != self.pool_size.Height)
        {
            let _ = self.pool.Recreate(
                &self.winrt_device,
                self.pixel_format,
                2,
                content_size,
            );
            self.pool_size = content_size;
            self.staging = None;
            self.gpu_copy = None;
        }

        let surface = frame.Surface().context("WGC frame.Surface() failed")?;
        let access: IDirect3DDxgiInterfaceAccess = surface
            .cast()
            .context("WGC surface missing IDirect3DDxgiInterfaceAccess")?;
        let src_tex: ID3D11Texture2D = unsafe { access.GetInterface() }
            .context("WGC IDirect3DDxgiInterfaceAccess::GetInterface failed")?;

        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src_tex.GetDesc(&mut src_desc) };

        if src_desc.Width < 2 || src_desc.Height < 2 {
            let _ = frame.Close();
            return Ok(None);
        }

        let raw_w = (content_size.Width.max(2) as u32).min(src_desc.Width);
        let raw_h = (content_size.Height.max(2) as u32).min(src_desc.Height);
        let w = (raw_w & !1).max(2);
        let h = (raw_h & !1).max(2);

        let gpu_copy = self.ensure_gpu_copy(w, h, src_desc.Format)?;
        let src_box = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: w,
            bottom: h,
            back: 1,
        };
        unsafe {
            self.d3d_context.CopySubresourceRegion(
                &gpu_copy,
                0,
                0,
                0,
                0,
                &src_tex,
                0,
                Some(&src_box),
            );
        }
        let _ = frame.Close();

        *out_w = w;
        *out_h = h;

        Ok(Some(GpuCapturedFrame {
            texture: gpu_copy,
            width: w,
            height: h,
            sdr_white_multiplier: self.sdr_white_mult,
            timestamp_us: started_at.elapsed().as_micros() as u64,
            is_duplicate: false,
        }))
    }
}

impl Drop for WgcWindowCapture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

unsafe impl Send for WindowCapturer {}

impl WindowCapturer {
    pub fn open(hwnd_raw: isize) -> Result<Self> {
        Self::open_internal(hwnd_raw, None)
    }

    pub fn open_on_device(
        hwnd_raw: isize,
        device: ID3D11Device,
        context: ID3D11DeviceContext,
    ) -> Result<Self> {
        Self::open_internal(hwnd_raw, Some((device, context)))
    }

    fn open_internal(
        hwnd_raw: isize,
        shared_d3d: Option<(ID3D11Device, ID3D11DeviceContext)>,
    ) -> Result<Self> {
        let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
        if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
            return Err(anyhow!("A janela selecionada não existe mais."));
        }
        let wgc_res = match shared_d3d {
            Some((dev, ctx)) => WgcWindowCapture::open_on_device(hwnd, dev, ctx),
            None => WgcWindowCapture::open(hwnd),
        };
        let wgc = match wgc_res {
            Ok(w) => Some(w),
            Err(err) => {
                warn!("WGC window capture unavailable, falling back to PrintWindow: {err:#}");
                None
            }
        };
        let (w, h) = wgc
            .as_ref()
            .map(WgcWindowCapture::dimensions)
            .or_else(|| query_window_even_dims(hwnd))
            .unwrap_or((640, 360));
        Ok(Self {
            hwnd,
            width: w,
            height: h,
            last_frame: Arc::new(Vec::new()),
            started_at: Instant::now(),
            hdc_mem: HDC::default(),
            hbmp: HBITMAP::default(),
            old_obj: HGDIOBJ::default(),
            bits_ptr: std::ptr::null_mut(),
            dib_w: 0,
            dib_h: 0,
            wgc,
        })
    }

    fn free_gdi_cache(&mut self) {
        unsafe {
            if !self.hdc_mem.is_invalid() && !self.old_obj.is_invalid() {
                let _ = SelectObject(self.hdc_mem, self.old_obj);
                self.old_obj = HGDIOBJ::default();
            }
            if !self.hbmp.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.hbmp.0));
                self.hbmp = HBITMAP::default();
            }
            if !self.hdc_mem.is_invalid() {
                let _ = DeleteDC(self.hdc_mem);
                self.hdc_mem = HDC::default();
            }
        }
        self.bits_ptr = std::ptr::null_mut();
        self.dib_w = 0;
        self.dib_h = 0;
    }

    fn ensure_gdi_dib(&mut self, w: u32, h: u32) -> Result<()> {
        if self.dib_w == w
            && self.dib_h == h
            && !self.hdc_mem.is_invalid()
            && !self.hbmp.is_invalid()
            && !self.bits_ptr.is_null()
        {
            return Ok(());
        }

        self.free_gdi_cache();

        unsafe {
            let hdc_mem = CreateCompatibleDC(None);
            if hdc_mem.is_invalid() {
                return Err(anyhow!("CreateCompatibleDC failed"));
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
            let hbmp =
                match CreateDIBSection(Some(hdc_mem), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = DeleteDC(hdc_mem);
                        return Err(e).context("CreateDIBSection failed");
                    }
                };

            let old_obj = SelectObject(hdc_mem, HGDIOBJ(hbmp.0));
            self.hdc_mem = hdc_mem;
            self.hbmp = hbmp;
            self.old_obj = old_obj;
            self.bits_ptr = bits_ptr;
            self.dib_w = w;
            self.dib_h = h;
        }
        Ok(())
    }
}

impl Drop for WindowCapturer {
    fn drop(&mut self) {
        self.free_gdi_cache();
    }
}

fn detect_window_hdr_settings(hwnd: HWND) -> (bool, f32) {
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return (false, 3.0);
    }
    let cx = (rect.left + rect.right) / 2;
    let cy = (rect.top + rect.bottom) / 2;
    let Ok(mons) = enumerate_monitors() else {
        return (false, 3.0);
    };
    let Some(mon) = mons
        .iter()
        .find(|m| {
            cx >= m.left
                && cx < m.left + m.width as i32
                && cy >= m.top
                && cy < m.top + m.height as i32
        })
        .or_else(|| mons.iter().find(|m| m.is_primary))
    else {
        return (false, 3.0);
    };

    if is_monitor_hdr(mon) {
        (true, query_sdr_white_multiplier(&mon.name))
    } else {
        (false, 3.0)
    }
}

fn query_window_even_dims(hwnd: HWND) -> Option<(u32, u32)> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect).ok()? };
    let w = ((rect.right - rect.left).max(64) as u32) & !1;
    let h = ((rect.bottom - rect.top).max(64) as u32) & !1;
    Some((w.max(64), h.max(64)))
}

impl ScreenCaptureSource for WindowCapturer {
    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn next_frame(&mut self, timeout_ms: u32) -> Result<Option<CapturedFrame>> {
        unsafe {
            if !IsWindow(Some(self.hwnd)).as_bool() {
                return Err(anyhow!("A janela compartilhada foi fechada."));
            }
            if IsIconic(self.hwnd).as_bool() {
                if self.last_frame.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(CapturedFrame {
                    bgra: Arc::clone(&self.last_frame),
                    width: self.width,
                    height: self.height,
                    timestamp_us: self.started_at.elapsed().as_micros() as u64,
                    is_duplicate: true,
                }));
            }
        }

        if let Some(wgc) = self.wgc.as_mut() {
            match wgc.capture_frame(
                timeout_ms,
                &mut self.last_frame,
                &mut self.width,
                &mut self.height,
                self.started_at,
            ) {
                Ok(frame_opt) => return Ok(frame_opt),
                Err(err) => {
                    warn!("WGC capture frame failed, switching to PrintWindow fallback: {err:#}");
                    self.wgc = None;
                }
            }
        }

        if let Some((w, h)) = query_window_even_dims(self.hwnd) {
            self.width = w;
            self.height = h;
        }
        let w = self.width;
        let h = self.height;

        self.ensure_gdi_dib(w, h)?;

        unsafe {
            let ok = PrintWindow(self.hwnd, self.hdc_mem, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT));

            let byte_len = (w as usize) * (h as usize) * 4;
            if ok.as_bool() && !self.bits_ptr.is_null() {
                let slice = std::slice::from_raw_parts(self.bits_ptr.cast::<u8>(), byte_len);
                let dst_buf = Arc::make_mut(&mut self.last_frame);
                dst_buf.resize(byte_len, 0);
                dst_buf.copy_from_slice(slice);
            }

            if self.last_frame.is_empty() {
                return Ok(None);
            }

            Ok(Some(CapturedFrame {
                bgra: Arc::clone(&self.last_frame),
                width: w,
                height: h,
                timestamp_us: self.started_at.elapsed().as_micros() as u64,
                is_duplicate: !ok.as_bool(),
            }))
        }
    }

    fn supports_gpu_capture(&self) -> bool {
        self.wgc.is_some()
    }

    fn next_gpu_frame(&mut self, timeout_ms: u32) -> Result<Option<GpuCapturedFrame>> {
        unsafe {
            if !IsWindow(Some(self.hwnd)).as_bool() {
                return Err(anyhow!("A janela compartilhada foi fechada."));
            }
            if IsIconic(self.hwnd).as_bool() {
                if let Some(tex) = self.wgc.as_ref().and_then(|w| w.gpu_copy.as_ref()) {
                    return Ok(Some(GpuCapturedFrame {
                        texture: tex.clone(),
                        width: self.width,
                        height: self.height,
                        sdr_white_multiplier: self.wgc.as_ref().map_or(3.0, |w| w.sdr_white_mult),
                        timestamp_us: self.started_at.elapsed().as_micros() as u64,
                        is_duplicate: true,
                    }));
                }
                return Ok(None);
            }
        }

        if let Some(wgc) = self.wgc.as_mut() {
            match wgc.capture_gpu_frame(
                timeout_ms,
                &mut self.width,
                &mut self.height,
                self.started_at,
            ) {
                Ok(frame_opt) => return Ok(frame_opt),
                Err(err) => {
                    warn!("WGC GPU capture failed, dropping to CPU fallback: {err:#}");
                    self.wgc = None;
                }
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerate_windows_succeeds() {
        let wins = enumerate_windows().expect("enumerate_windows should succeed");
        println!("Visible windows enumerated: {}", wins.len());
        for w in &wins {
            assert!(w.width >= 120 && w.height >= 80);
            assert!(!w.title.is_empty());
        }
    }

    #[test]
    fn window_capturer_handles_invalid_hwnd_gracefully() {
        let res = WindowCapturer::open(0);
        assert!(res.is_err());
    }
}
