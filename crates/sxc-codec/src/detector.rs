use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;
use sxc_core::profiles::VideoCodecPreference;
use windows::core::{s, w, GUID, PWSTR};
use windows::Win32::Foundation::FreeLibrary;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_HEVC, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute, MFT_REGISTER_TYPE_INFO,
    MFT_TRANSFORM_CLSID_Attribute, MF_TRANSFORM_ASYNC,
};
use windows::Win32::System::Com::{CoTaskMemFree, CoUninitialize};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use crate::mf_common::ensure_mf_initialized;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    Microsoft,
    Other(u32),
}

impl GpuVendor {
    pub fn from_vendor_id(id: u32) -> Self {
        match id {
            0x10DE => GpuVendor::Nvidia,
            0x1002 => GpuVendor::Amd,
            0x8086 => GpuVendor::Intel,
            0x1414 => GpuVendor::Microsoft,
            other => GpuVendor::Other(other),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            GpuVendor::Nvidia => "NVIDIA",
            GpuVendor::Amd => "AMD",
            GpuVendor::Intel => "Intel",
            GpuVendor::Microsoft => "Microsoft",
            GpuVendor::Other(_) => "Outro",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EncoderBackend {
    NvidiaNvenc,
    AmdAmf,
    IntelQsv,
    SoftwareMf,
}

impl EncoderBackend {
    pub fn label(self) -> &'static str {
        match self {
            EncoderBackend::NvidiaNvenc => "NVIDIA NVENC",
            EncoderBackend::AmdAmf => "AMD AMF",
            EncoderBackend::IntelQsv => "Intel QSV",
            EncoderBackend::SoftwareMf => "Software (CPU)",
        }
    }

    pub fn is_hardware(self) -> bool {
        !matches!(self, EncoderBackend::SoftwareMf)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodecKind {
    H264,
    Hevc,
}

impl CodecKind {
    pub fn label(self) -> &'static str {
        match self {
            CodecKind::H264 => "H.264",
            CodecKind::Hevc => "HEVC",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedGpu {
    pub adapter_index: u32,
    pub name: String,
    pub vendor: GpuVendor,
    pub vendor_id: u32,
    pub device_id: u32,
    pub vram_mb: u64,
    pub luid: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeSdkStatus {
    pub nvenc_dll_present: bool,
    pub nvenc_api_version: Option<String>,
    pub amf_dll_present: bool,
    pub amf_runtime_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedEncoder {
    pub backend: EncoderBackend,
    pub codec: CodecKind,
    pub friendly_name: String,
    pub is_hardware: bool,
    pub is_async: bool,
    pub clsid: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardwareReport {
    pub gpus: Vec<DetectedGpu>,
    pub native_sdks: NativeSdkStatus,
    pub encoders: Vec<DetectedEncoder>,
    pub recommended: Option<DetectedEncoder>,
}

pub fn detect_hardware() -> HardwareReport {
    let gpus = enumerate_gpus();
    let native_sdks = probe_native_sdks();
    let encoders = enumerate_mf_encoders();
    let mut report = HardwareReport {
        gpus,
        native_sdks,
        encoders,
        recommended: None,
    };
    report.recommended = select_best_encoder(&report, VideoCodecPreference::Auto, None);
    report
}

fn enumerate_gpus() -> Vec<DetectedGpu> {
    let mut result = Vec::new();
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return result;
        };
        let mut idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(idx) {
            if let Ok(desc) = adapter.GetDesc1() {
                let end = desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len());
                let name = OsString::from_wide(&desc.Description[..end])
                    .to_string_lossy()
                    .into_owned();
                let luid = ((desc.AdapterLuid.HighPart as i64) << 32)
                    | (desc.AdapterLuid.LowPart as i64);
                result.push(DetectedGpu {
                    adapter_index: idx,
                    name,
                    vendor: GpuVendor::from_vendor_id(desc.VendorId),
                    vendor_id: desc.VendorId,
                    device_id: desc.DeviceId,
                    vram_mb: (desc.DedicatedVideoMemory as u64) / (1024 * 1024),
                    luid,
                });
            }
            idx += 1;
        }
    }
    result
}

fn probe_native_sdks() -> NativeSdkStatus {
    let nvenc_dll_present = Path::new(r"C:\Windows\System32\nvEncodeAPI64.dll").exists();
    let nvenc_api_version = if nvenc_dll_present {
        probe_nvenc_version()
    } else {
        None
    };

    let amf_dll_present = Path::new(r"C:\Windows\System32\amfrt64.dll").exists();
    let amf_runtime_version = if amf_dll_present {
        probe_amf_version()
    } else {
        None
    };

    NativeSdkStatus {
        nvenc_dll_present,
        nvenc_api_version,
        amf_dll_present,
        amf_runtime_version,
    }
}

fn probe_nvenc_version() -> Option<String> {
    type NvEncodeApiGetMaxSupportedVersionFn = unsafe extern "system" fn(*mut u32) -> i32;
    unsafe {
        let module = LoadLibraryW(w!("nvEncodeAPI64.dll")).ok()?;
        let proc = GetProcAddress(module, s!("NvEncodeAPIGetMaxSupportedVersion"));
        let version_str = proc.and_then(|f| {
            let func: NvEncodeApiGetMaxSupportedVersionFn = std::mem::transmute(f);
            let mut ver: u32 = 0;
            if func(&mut ver) == 0 {
                let major = ver >> 4;
                let minor = ver & 0xF;
                Some(format!("{major}.{minor}"))
            } else {
                None
            }
        });
        let _ = FreeLibrary(module);
        version_str
    }
}

fn probe_amf_version() -> Option<String> {
    type AmfQueryVersionFn = unsafe extern "C" fn(*mut u64) -> i32;
    unsafe {
        let module = LoadLibraryW(w!("amfrt64.dll")).ok()?;
        let proc = GetProcAddress(module, s!("AMFQueryVersion"));
        let version_str = proc.and_then(|f| {
            let func: AmfQueryVersionFn = std::mem::transmute(f);
            let mut ver: u64 = 0;
            if func(&mut ver) == 0 {
                let major = (ver >> 48) & 0xFFFF;
                let minor = (ver >> 32) & 0xFFFF;
                let release = (ver >> 16) & 0xFFFF;
                let build = ver & 0xFFFF;
                Some(format!("{major}.{minor}.{release}.{build}"))
            } else {
                None
            }
        });
        let _ = FreeLibrary(module);
        version_str
    }
}

fn enumerate_mf_encoders() -> Vec<DetectedEncoder> {
    let mut encoders = Vec::new();
    let com_guard = ensure_mf_initialized();
    if com_guard.is_err() {
        return encoders;
    }

    for (codec, subtype) in [
        (CodecKind::H264, MFVideoFormat_H264),
        (CodecKind::Hevc, MFVideoFormat_HEVC),
    ] {
        enumerate_for_codec(codec, subtype, &mut encoders);
    }

    if let Ok(should_uninit) = com_guard {
        if should_uninit {
            unsafe { CoUninitialize() };
        }
    }

    encoders
}

fn enumerate_for_codec(codec: CodecKind, subtype: GUID, out: &mut Vec<DetectedEncoder>) {
    let output_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: windows::Win32::Media::MediaFoundation::MFMediaType_Video,
        guidSubtype: subtype,
    };
    let flags = MFT_ENUM_FLAG_HARDWARE
        | MFT_ENUM_FLAG_ASYNCMFT
        | MFT_ENUM_FLAG_SYNCMFT
        | MFT_ENUM_FLAG_SORTANDFILTER;

    unsafe {
        let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count: u32 = 0;
        let hr = MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            None,
            Some(&output_info),
            &mut activates_ptr,
            &mut count,
        );
        if hr.is_err() || activates_ptr.is_null() {
            return;
        }

        let slice = std::slice::from_raw_parts(activates_ptr, count as usize);
        for item in slice {
            let Some(activate) = item.as_ref() else {
                continue;
            };
            let friendly_name = read_activate_string(activate, &MFT_FRIENDLY_NAME_Attribute)
                .unwrap_or_else(|| "Unknown MFT Encoder".to_string());
            let is_async = activate.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0;
            let clsid = activate
                .GetGUID(&MFT_TRANSFORM_CLSID_Attribute)
                .map(|g| format!("{g:?}"))
                .unwrap_or_default();

            let backend = classify_backend(&friendly_name);
            let is_hardware = backend.is_hardware();

            out.push(DetectedEncoder {
                backend,
                codec,
                friendly_name,
                is_hardware,
                is_async,
                clsid,
            });
        }

        // Release each Option<IMFActivate> explicitly before freeing the array
        let mut_slice = std::slice::from_raw_parts_mut(activates_ptr, count as usize);
        for slot in mut_slice {
            drop(slot.take());
        }
        CoTaskMemFree(Some(activates_ptr.cast()));
    }
}

fn read_activate_string(activate: &IMFActivate, key: &GUID) -> Option<String> {
    unsafe {
        let mut ptr = PWSTR::null();
        let mut len: u32 = 0;
        if activate.GetAllocatedString(key, &mut ptr, &mut len).is_ok() && !ptr.is_null() {
            let slice = std::slice::from_raw_parts(ptr.0, len as usize);
            let s = OsString::from_wide(slice).to_string_lossy().into_owned();
            CoTaskMemFree(Some(ptr.0.cast()));
            Some(s)
        } else {
            None
        }
    }
}

pub fn classify_backend(friendly_name: &str) -> EncoderBackend {
    let lower = friendly_name.to_ascii_lowercase();
    if lower.contains("nvidia") || lower.contains("nvenc") {
        EncoderBackend::NvidiaNvenc
    } else if lower.contains("amd") || lower.contains("amf") || lower.contains("radeon") {
        EncoderBackend::AmdAmf
    } else if lower.contains("intel") || lower.contains("quick sync") || lower.contains("qsv") {
        EncoderBackend::IntelQsv
    } else {
        EncoderBackend::SoftwareMf
    }
}

/// Deterministic priority ranking for encoders given codec preference and optional backend override.
pub fn rank_encoders(
    report: &HardwareReport,
    pref: VideoCodecPreference,
    force_backend: Option<EncoderBackend>,
) -> Vec<DetectedEncoder> {
    let mut candidates: Vec<DetectedEncoder> = report
        .encoders
        .iter()
        .filter(|enc| match force_backend {
            Some(b) => enc.backend == b,
            None => true,
        })
        .filter(|enc| match pref {
            VideoCodecPreference::Auto => true,
            VideoCodecPreference::H264 => enc.codec == CodecKind::H264,
            VideoCodecPreference::Hevc => enc.codec == CodecKind::Hevc,
        })
        .cloned()
        .collect();

    candidates.sort_by_key(|enc| {
        let backend_rank = match enc.backend {
            EncoderBackend::NvidiaNvenc => 0,
            EncoderBackend::AmdAmf => 1,
            EncoderBackend::IntelQsv => 2,
            EncoderBackend::SoftwareMf => 3,
        };
        let codec_rank = match (pref, enc.codec) {
            (VideoCodecPreference::Auto, CodecKind::H264) => 0,
            (VideoCodecPreference::Auto, CodecKind::Hevc) => 1,
            (VideoCodecPreference::H264, CodecKind::H264) => 0,
            (VideoCodecPreference::Hevc, CodecKind::Hevc) => 0,
            _ => 2,
        };
        (if enc.is_hardware { 0 } else { 1 }, backend_rank, codec_rank)
    });

    candidates
}

pub fn select_best_encoder(
    report: &HardwareReport,
    pref: VideoCodecPreference,
    force_backend: Option<EncoderBackend>,
) -> Option<DetectedEncoder> {
    rank_encoders(report, pref, force_backend)
        .into_iter()
        .next()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_enc(backend: EncoderBackend, codec: CodecKind, name: &str) -> DetectedEncoder {
        DetectedEncoder {
            backend,
            codec,
            friendly_name: name.to_string(),
            is_hardware: backend.is_hardware(),
            is_async: backend.is_hardware(),
            clsid: String::new(),
        }
    }

    fn fake_report(encoders: Vec<DetectedEncoder>) -> HardwareReport {
        HardwareReport {
            gpus: vec![],
            native_sdks: NativeSdkStatus {
                nvenc_dll_present: false,
                nvenc_api_version: None,
                amf_dll_present: false,
                amf_runtime_version: None,
            },
            encoders,
            recommended: None,
        }
    }

    #[test]
    fn select_best_encoder_picks_each_vendor_deterministically() {
        let sw_h264 = fake_enc(EncoderBackend::SoftwareMf, CodecKind::H264, "H264 Encoder MFT");
        let nv_h264 = fake_enc(EncoderBackend::NvidiaNvenc, CodecKind::H264, "NVIDIA H.264 Encoder MFT");
        let nv_hevc = fake_enc(EncoderBackend::NvidiaNvenc, CodecKind::Hevc, "NVIDIA HEVC Encoder MFT");
        let amd_h264 = fake_enc(EncoderBackend::AmdAmf, CodecKind::H264, "AMD H264 Hardware MFT Encoder");
        let intel_h264 = fake_enc(EncoderBackend::IntelQsv, CodecKind::H264, "Intel Quick Sync Video H.264 Encoder MFT");

        // 1. NVIDIA-only + Software
        let r_nv = fake_report(vec![sw_h264.clone(), nv_hevc.clone(), nv_h264.clone()]);
        assert_eq!(
            select_best_encoder(&r_nv, VideoCodecPreference::Auto, None).unwrap().backend,
            EncoderBackend::NvidiaNvenc
        );
        assert_eq!(
            select_best_encoder(&r_nv, VideoCodecPreference::Hevc, None).unwrap().codec,
            CodecKind::Hevc
        );

        // 2. AMD-only + Software
        let r_amd = fake_report(vec![sw_h264.clone(), amd_h264.clone()]);
        assert_eq!(
            select_best_encoder(&r_amd, VideoCodecPreference::Auto, None).unwrap().backend,
            EncoderBackend::AmdAmf
        );

        // 3. Intel-only + Software
        let r_intel = fake_report(vec![sw_h264.clone(), intel_h264.clone()]);
        assert_eq!(
            select_best_encoder(&r_intel, VideoCodecPreference::Auto, None).unwrap().backend,
            EncoderBackend::IntelQsv
        );

        // 4. Software-only
        let r_sw = fake_report(vec![sw_h264.clone()]);
        assert_eq!(
            select_best_encoder(&r_sw, VideoCodecPreference::Auto, None).unwrap().backend,
            EncoderBackend::SoftwareMf
        );

        // 5. Force software when NVENC present
        assert_eq!(
            select_best_encoder(&r_nv, VideoCodecPreference::H264, Some(EncoderBackend::SoftwareMf))
                .unwrap()
                .backend,
            EncoderBackend::SoftwareMf
        );
    }

    #[test]
    fn real_machine_hardware_detection_succeeds() {
        let report = detect_hardware();
        println!("=== Detected Hardware Report ===");
        println!("GPUs: {:#?}", report.gpus);
        println!("Native SDKs: {:#?}", report.native_sdks);
        println!("Encoders ({}):", report.encoders.len());
        for enc in &report.encoders {
            println!(
                "  - [{:?} / {:?}] {} (hw={}, async={})",
                enc.backend, enc.codec, enc.friendly_name, enc.is_hardware, enc.is_async
            );
        }
        println!("Recommended: {:?}", report.recommended);

        assert!(!report.gpus.is_empty(), "Expected at least one GPU");
        assert!(
            report.encoders.iter().any(|e| e.codec == CodecKind::H264),
            "Expected at least one H.264 encoder"
        );
        assert!(report.recommended.is_some());
    }
}
