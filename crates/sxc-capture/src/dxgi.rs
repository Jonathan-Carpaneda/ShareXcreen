use anyhow::{anyhow, Context, Result};
use std::sync::Arc;
use std::time::Instant;
use tracing::warn;
use windows::core::Interface;
use windows::Win32::Foundation::{E_ACCESSDENIED, HMODULE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory1, IDXGIOutput1, IDXGIOutput5, IDXGIOutput6,
    IDXGIOutputDuplication, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_UNSUPPORTED,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};

use crate::hdr::{query_sdr_white_multiplier, HdrToSdrLut};
use crate::monitors::MonitorInfo;

#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub bgra: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    pub timestamp_us: u64,
    pub is_duplicate: bool,
}

#[derive(Debug, Clone)]
pub struct GpuCapturedFrame {
    pub texture: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    pub sdr_white_multiplier: f32,
    pub timestamp_us: u64,
    pub is_duplicate: bool,
}

unsafe impl Send for GpuCapturedFrame {}

pub trait ScreenCaptureSource: Send {
    fn dimensions(&self) -> (u32, u32);
    fn next_frame(&mut self, timeout_ms: u32) -> Result<Option<CapturedFrame>>;

    fn supports_gpu_capture(&self) -> bool {
        false
    }

    fn next_gpu_frame(&mut self, _timeout_ms: u32) -> Result<Option<GpuCapturedFrame>> {
        Ok(None)
    }
}

/// Checks if the selected DXGI monitor output is currently running in HDR (ST.2084 / BT.2020).
pub fn is_monitor_hdr(monitor: &MonitorInfo) -> bool {
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return false;
        };
        let Ok(adapter) = factory.EnumAdapters1(monitor.adapter_index) else {
            return false;
        };
        let Ok(output) = adapter.EnumOutputs(monitor.output_index) else {
            return false;
        };
        let Ok(output6) = output.cast::<IDXGIOutput6>() else {
            return false;
        };
        let Ok(desc1) = output6.GetDesc1() else {
            return false;
        };
        desc1.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
    }
}

pub struct DxgiCapturer {
    monitor: MonitorInfo,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output1: IDXGIOutput1,
    output5: Option<IDXGIOutput5>,
    duplication: IDXGIOutputDuplication,
    staging: Option<ID3D11Texture2D>,
    staging_format: DXGI_FORMAT,
    gpu_copy: Option<ID3D11Texture2D>,
    gpu_copy_desc: (u32, u32, DXGI_FORMAT),
    sdr_white_mult: f32,
    hdr_lut: HdrToSdrLut,
    last_frame: Arc<Vec<u8>>,
    last_width: u32,
    last_height: u32,
    started_at: Instant,
}

unsafe impl Send for DxgiCapturer {}

impl DxgiCapturer {
    pub fn open(monitor: MonitorInfo) -> Result<Self> {
        unsafe {
            let factory = CreateDXGIFactory1::<IDXGIFactory1>()
                .context("CreateDXGIFactory1 failed")?;
            let adapter1 = factory
                .EnumAdapters1(monitor.adapter_index)
                .context("EnumAdapters1 failed for selected monitor")?;
            let adapter: IDXGIAdapter = adapter1.cast()?;

            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("D3D11CreateDevice on monitor adapter failed")?;

            let device = device.context("Missing D3D11Device")?;
            let context = context.context("Missing D3D11DeviceContext")?;
            Self::open_on_device(monitor, device, context)
        }
    }

    pub fn open_on_device(
        monitor: MonitorInfo,
        device: ID3D11Device,
        context: ID3D11DeviceContext,
    ) -> Result<Self> {
        unsafe {
            let factory = CreateDXGIFactory1::<IDXGIFactory1>()
                .context("CreateDXGIFactory1 failed")?;
            let adapter1 = factory
                .EnumAdapters1(monitor.adapter_index)
                .context("EnumAdapters1 failed for selected monitor")?;
            let output = adapter1
                .EnumOutputs(monitor.output_index)
                .context("EnumOutputs failed for selected monitor")?;
            let output1: IDXGIOutput1 = output
                .cast()
                .context("Monitor output does not support IDXGIOutput1")?;
            let output5: Option<IDXGIOutput5> = output.cast().ok();

            let duplication = create_duplication(&device, &output1, output5.as_ref())?;
            let sdr_white_mult = query_sdr_white_multiplier(&monitor.name);
            let hdr_lut = HdrToSdrLut::new(sdr_white_mult);

            let last_width = monitor.width;
            let last_height = monitor.height;

            Ok(Self {
                monitor,
                device,
                context,
                output1,
                output5,
                duplication,
                staging: None,
                staging_format: DXGI_FORMAT_B8G8R8A8_UNORM,
                gpu_copy: None,
                gpu_copy_desc: (0, 0, DXGI_FORMAT_B8G8R8A8_UNORM),
                sdr_white_mult,
                hdr_lut,
                last_frame: Arc::new(Vec::new()),
                last_width,
                last_height,
                started_at: Instant::now(),
            })
        }
    }

    fn ensure_gpu_copy(
        &mut self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Result<ID3D11Texture2D> {
        if let Some(tex) = &self.gpu_copy {
            if self.gpu_copy_desc == (width, height, format) {
                return Ok(tex.clone());
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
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
        unsafe {
            self.device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .context("CreateTexture2D(GPU_COPY) failed")?;
        }
        let tex = tex.context("Missing GPU copy texture")?;
        self.gpu_copy = Some(tex.clone());
        self.gpu_copy_desc = (width, height, format);
        Ok(tex)
    }

    fn recreate_duplication(&mut self) -> Result<()> {
        self.duplication =
            unsafe { create_duplication(&self.device, &self.output1, self.output5.as_ref())? };
        Ok(())
    }

    fn ensure_staging(&mut self, width: u32, height: u32, format: DXGI_FORMAT) -> Result<ID3D11Texture2D> {
        if let Some(tex) = &self.staging {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { tex.GetDesc(&mut desc) };
            if desc.Width == width && desc.Height == height && self.staging_format == format {
                return Ok(tex.clone());
            }
        }

        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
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
        unsafe {
            self.device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .context("CreateTexture2D(STAGING) failed")?;
        }
        let tex = tex.context("Missing staging texture")?;
        self.staging = Some(tex.clone());
        self.staging_format = format;
        Ok(tex)
    }
}

unsafe fn create_duplication(
    device: &ID3D11Device,
    output1: &IDXGIOutput1,
    output5: Option<&IDXGIOutput5>,
) -> Result<IDXGIOutputDuplication> {
    if let Some(out5) = output5 {
        let supported = [
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_R10G10B10A2_UNORM,
            DXGI_FORMAT_B8G8R8A8_UNORM,
        ];
        if let Ok(dup) = out5.DuplicateOutput1(device, 0, &supported) {
            return Ok(dup);
        }
    }
    output1
        .DuplicateOutput(device)
        .context("IDXGIOutput1::DuplicateOutput failed")
}

impl ScreenCaptureSource for DxgiCapturer {
    fn dimensions(&self) -> (u32, u32) {
        (self.monitor.width, self.monitor.height)
    }

    fn next_frame(&mut self, timeout_ms: u32) -> Result<Option<CapturedFrame>> {
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;

        let hr = unsafe {
            self.duplication
                .AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource)
        };

        match hr {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                if self.last_frame.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(CapturedFrame {
                    bgra: Arc::clone(&self.last_frame),
                    width: self.last_width,
                    height: self.last_height,
                    timestamp_us: self.started_at.elapsed().as_micros() as u64,
                    is_duplicate: true,
                }));
            }
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                warn!("DXGI access lost, recreating desktop duplication...");
                self.recreate_duplication()?;
                return Ok(None);
            }
            Err(e) => {
                return Err(anyhow!("AcquireNextFrame failed: {e}"));
            }
        }

        let copy_result = (|| -> Result<CapturedFrame> {
            let res = resource.context("AcquireNextFrame returned no resource")?;
            let gpu_tex: ID3D11Texture2D = res.cast().context("Resource is not ID3D11Texture2D")?;

            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { gpu_tex.GetDesc(&mut desc) };
            let w = desc.Width;
            let h = desc.Height;

            let staging = self.ensure_staging(w, h, desc.Format)?;
            unsafe {
                self.context.CopyResource(&staging, &gpu_tex);
            }

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                self.context
                    .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .context("D3D11 Map staging texture failed")?;
            }

            let pitch = mapped.RowPitch as usize;
            let dst_buf = Arc::make_mut(&mut self.last_frame);
            dst_buf.resize((w * h * 4) as usize, 0);
            let dst_row_bytes = (w as usize) * 4;

            unsafe {
                let src_base = mapped.pData as *const u8;
                if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                    let src_row_bytes = (w as usize) * 8;
                    for row in 0..(h as usize) {
                        let src = std::slice::from_raw_parts(src_base.add(row * pitch), src_row_bytes);
                        let dst = &mut dst_buf[row * dst_row_bytes..(row + 1) * dst_row_bytes];
                        self.hdr_lut
                            .convert_rgba16f_row_to_bgra8(src, dst, w as usize);
                    }
                } else if desc.Format == DXGI_FORMAT_R10G10B10A2_UNORM {
                    let src_row_bytes = (w as usize) * 4;
                    for row in 0..(h as usize) {
                        let src = std::slice::from_raw_parts(src_base.add(row * pitch), src_row_bytes);
                        let dst = &mut dst_buf[row * dst_row_bytes..(row + 1) * dst_row_bytes];
                        self.hdr_lut
                            .convert_r10g10b10a2_row_to_bgra8(src, dst, w as usize);
                    }
                } else {
                    for row in 0..(h as usize) {
                        let src = std::slice::from_raw_parts(src_base.add(row * pitch), dst_row_bytes);
                        let dst = &mut dst_buf[row * dst_row_bytes..(row + 1) * dst_row_bytes];
                        dst.copy_from_slice(src);
                    }
                }
                self.context.Unmap(&staging, 0);
            }

            self.last_width = w;
            self.last_height = h;

            Ok(CapturedFrame {
                bgra: Arc::clone(&self.last_frame),
                width: w,
                height: h,
                timestamp_us: self.started_at.elapsed().as_micros() as u64,
                is_duplicate: false,
            })
        })();

        unsafe {
            let _ = self.duplication.ReleaseFrame();
        }

        copy_result.map(Some)
    }

    fn supports_gpu_capture(&self) -> bool {
        true
    }

    fn next_gpu_frame(&mut self, timeout_ms: u32) -> Result<Option<GpuCapturedFrame>> {
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;

        let hr = unsafe {
            self.duplication
                .AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource)
        };

        match hr {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                let Some(tex) = &self.gpu_copy else {
                    return Ok(None);
                };
                return Ok(Some(GpuCapturedFrame {
                    texture: tex.clone(),
                    width: self.last_width,
                    height: self.last_height,
                    sdr_white_multiplier: self.sdr_white_mult,
                    timestamp_us: self.started_at.elapsed().as_micros() as u64,
                    is_duplicate: true,
                }));
            }
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                warn!("DXGI access lost, recreating desktop duplication...");
                self.recreate_duplication()?;
                return Ok(None);
            }
            Err(e) => {
                return Err(anyhow!("AcquireNextFrame failed: {e}"));
            }
        }

        let copy_result = (|| -> Result<GpuCapturedFrame> {
            let res = resource.context("AcquireNextFrame returned no resource")?;
            let gpu_tex: ID3D11Texture2D = res.cast().context("Resource is not ID3D11Texture2D")?;

            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { gpu_tex.GetDesc(&mut desc) };
            let w = desc.Width;
            let h = desc.Height;

            let gpu_copy = self.ensure_gpu_copy(w, h, desc.Format)?;
            unsafe {
                self.context.CopyResource(&gpu_copy, &gpu_tex);
            }

            self.last_width = w;
            self.last_height = h;

            Ok(GpuCapturedFrame {
                texture: gpu_copy,
                width: w,
                height: h,
                sdr_white_multiplier: self.sdr_white_mult,
                timestamp_us: self.started_at.elapsed().as_micros() as u64,
                is_duplicate: false,
            })
        })();

        unsafe {
            let _ = self.duplication.ReleaseFrame();
        }

        copy_result.map(Some)
    }
}

pub fn is_headless_duplication_error(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}");
    msg.contains(&format!("{:?}", DXGI_ERROR_UNSUPPORTED))
        || msg.contains(&format!("{:?}", E_ACCESSDENIED))
        || msg.contains("0x887A0004")
        || msg.contains("0x80070005")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitors::enumerate_monitors;
    use std::sync::Mutex;

    // Windows Desktop Duplication allows only one active IDXGIOutputDuplication per output
    // per process at a time, so serialize concurrent DXGI smoke tests cleanly.
    static DXGI_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn dxgi_capturer_smoke_test() {
        let _guard = DXGI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mons = enumerate_monitors().expect("enumerate_monitors should succeed");
        let Some(primary) = mons.iter().find(|m| m.is_primary).or_else(|| mons.first()).cloned() else {
            println!("Skipping DXGI smoke test: no attached desktop monitors detected.");
            return;
        };

        let mut cap = match DxgiCapturer::open(primary.clone()) {
            Ok(c) => c,
            Err(err) if is_headless_duplication_error(&err) => {
                println!("Skipping DXGI smoke test (non-interactive session): {err:#}");
                return;
            }
            Err(err) => panic!("DxgiCapturer::open failed unexpectedly: {err:#}"),
        };

        let mut got_frame = None;
        for _ in 0..5 {
            if let Some(frame) = cap.next_frame(50).expect("next_frame should not fail") {
                got_frame = Some(frame);
                break;
            }
        }
        if let Some(frame) = got_frame {
            assert_eq!(frame.width, primary.width);
            assert_eq!(frame.height, primary.height);
            assert_eq!(frame.bgra.len(), (primary.width * primary.height * 4) as usize);
        }
    }

    #[test]
    fn dxgi_gpu_capture_on_shared_device_smoke_test() {
        let _guard = DXGI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mons = enumerate_monitors().expect("enumerate_monitors should succeed");
        let Some(primary) = mons.iter().find(|m| m.is_primary).or_else(|| mons.first()).cloned() else {
            println!("Skipping DXGI GPU smoke test: no attached desktop monitors detected.");
            return;
        };
        let Ok(bundle) = sxc_codec::create_d3d11_dxgi_manager_for_adapter(Some(primary.adapter_index)) else {
            println!("Skipping DXGI GPU smoke test: D3D11 adapter manager unavailable.");
            return;
        };
        let mut cap = match DxgiCapturer::open_on_device(
            primary.clone(),
            bundle.device.clone(),
            bundle.context.clone(),
        ) {
            Ok(c) => c,
            Err(err) if is_headless_duplication_error(&err) => {
                println!("Skipping DXGI GPU smoke test (non-interactive session): {err:#}");
                return;
            }
            Err(err) => panic!("DxgiCapturer::open_on_device failed: {err:#}"),
        };
        assert!(cap.supports_gpu_capture());
        for _ in 0..5 {
            if let Some(gf) = cap.next_gpu_frame(50).expect("next_gpu_frame should not fail") {
                assert_eq!(gf.width, primary.width);
                assert_eq!(gf.height, primary.height);
                break;
            }
        }
    }
}
