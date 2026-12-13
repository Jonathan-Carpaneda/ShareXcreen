use anyhow::{Context, Result};
use windows::core::{Interface, GUID};
use windows::Win32::Foundation::{HMODULE, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory1};
use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFDXGIDeviceManager, MFCreateDXGIDeviceManager, MFCreateMediaType,
    MFStartup, MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFMediaType_Video, MF_API_VERSION,
    MF_MT_ALL_SAMPLES_INDEPENDENT, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MFSTARTUP_NOSOCKET,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

/// Ensures COM (MTA) and Media Foundation are initialized on the calling thread.
/// Returns `Ok(true)` if this call initialized COM (caller may call `CoUninitialize` if desired),
/// or `Ok(false)` if COM was already initialized on this thread.
pub fn ensure_mf_initialized() -> Result<bool> {
    let mut com_inited = false;
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        if hr.is_ok() {
            com_inited = true;
        } else if hr != RPC_E_CHANGED_MODE {
            hr.ok().context("CoInitializeEx failed")?;
        }
        MFStartup(MF_API_VERSION, MFSTARTUP_NOSOCKET).context("MFStartup failed")?;
    }
    Ok(com_inited)
}

#[inline]
pub fn pack_u32_pair(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | (low as u64)
}

#[inline]
pub fn unpack_u32_pair(val: u64) -> (u32, u32) {
    ((val >> 32) as u32, (val & 0xFFFF_FFFF) as u32)
}

pub fn create_nv12_media_type(width: u32, height: u32, fps: u32) -> Result<IMFMediaType> {
    unsafe {
        let mt = MFCreateMediaType().context("MFCreateMediaType failed")?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        mt.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
        mt.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps.max(1), 1))?;
        mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))?;
        mt.SetUINT32(&MF_MT_DEFAULT_STRIDE, width)?;
        mt.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        Ok(mt)
    }
}

pub fn create_compressed_video_media_type(
    subtype: GUID,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: Option<u32>,
) -> Result<IMFMediaType> {
    unsafe {
        let mt = MFCreateMediaType().context("MFCreateMediaType failed")?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        mt.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        mt.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
        mt.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps.max(1), 1))?;
        mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))?;
        if let Some(bps) = bitrate_bps {
            mt.SetUINT32(&MF_MT_AVG_BITRATE, bps)?;
        }
        Ok(mt)
    }
}

pub struct VideoMediaDimensions {
    pub display_width: u32,
    pub display_height: u32,
    pub coded_height: u32,
    pub stride: usize,
}

pub fn read_media_type_dimensions(mt: &IMFMediaType) -> VideoMediaDimensions {
    unsafe {
        let size = mt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
        let (coded_w, coded_h) = unpack_u32_pair(size);
        let stride_raw = mt.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(coded_w);
        let stride = (stride_raw as i32).unsigned_abs() as usize;

        // Check MF_MT_MINIMUM_DISPLAY_APERTURE (MFVideoArea = 16 bytes: OffsetX(4), OffsetY(4), Area.cx(4), Area.cy(4))
        let mut display_w = coded_w;
        let mut display_h = coded_h;
        let mut blob = [0u8; 16];
        let mut blob_len = 0u32;
        if mt
            .GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut blob, Some(&mut blob_len))
            .is_ok()
            && blob_len >= 16
        {
            let cx = i32::from_le_bytes([blob[8], blob[9], blob[10], blob[11]]);
            let cy = i32::from_le_bytes([blob[12], blob[13], blob[14], blob[15]]);
            if cx > 0 && cy > 0 {
                display_w = cx as u32;
                display_h = cy as u32;
            }
        }

        VideoMediaDimensions {
            display_width: display_w,
            display_height: display_h,
            coded_height: coded_h.max(display_h),
            stride: stride.max(coded_w as usize).max(display_w as usize),
        }
    }
}

pub struct D3dDeviceBundle {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub manager: IMFDXGIDeviceManager,
}

unsafe impl Send for D3dDeviceBundle {}
unsafe impl Sync for D3dDeviceBundle {}

pub fn create_d3d11_dxgi_manager() -> Result<D3dDeviceBundle> {
    create_d3d11_dxgi_manager_for_adapter(None)
}

pub fn create_d3d11_dxgi_manager_for_adapter(adapter_index: Option<u32>) -> Result<D3dDeviceBundle> {
    unsafe {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;

        if let Some(idx) = adapter_index {
            let factory =
                CreateDXGIFactory1::<IDXGIFactory1>().context("CreateDXGIFactory1 failed")?;
            let adapter1 = factory
                .EnumAdapters1(idx)
                .with_context(|| format!("EnumAdapters1({idx}) failed"))?;
            let adapter: IDXGIAdapter = adapter1.cast()?;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("D3D11CreateDevice on specific adapter failed")?;
        } else {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("D3D11CreateDevice failed")?;
        }

        let device = device.context("Missing ID3D11Device")?;
        let context = context.context("Missing ID3D11DeviceContext")?;

        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }

        let mut reset_token: u32 = 0;
        let mut manager: Option<IMFDXGIDeviceManager> = None;
        MFCreateDXGIDeviceManager(&mut reset_token, &mut manager)
            .context("MFCreateDXGIDeviceManager failed")?;
        let manager = manager.context("Missing IMFDXGIDeviceManager")?;
        manager
            .ResetDevice(&device, reset_token)
            .context("IMFDXGIDeviceManager::ResetDevice failed")?;

        Ok(D3dDeviceBundle {
            device,
            context,
            manager,
        })
    }
}
