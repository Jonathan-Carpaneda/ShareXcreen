use anyhow::{anyhow, Context, Result};
use std::sync::Arc;
use sxc_core::profiles::{RateControlMode, VideoCodecPreference};
use tracing::{info, warn};
use windows::core::{Interface, GUID};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::{
    ICodecAPI, IMFActivate, IMFAttributes, IMFMediaBuffer, IMFMediaEventGenerator, IMFMediaType,
    IMFSample, IMFTransform, MFCreateDXGISurfaceBuffer, MFCreateMemoryBuffer, MFCreateSample,
    MFTEnumEx, MFSampleExtension_CleanPoint, MFVideoFormat_H264, MFVideoFormat_HEVC,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute,
    MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_TRANSFORM_CLSID_Attribute,
    MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, MF_EVENT_FLAG_NO_WAIT, MF_E_NO_MORE_TYPES,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_TRANSFORM_ASYNC_UNLOCK, METransformDrainComplete,
    METransformHaveOutput, METransformNeedInput, MFT_REGISTER_TYPE_INFO, MFMediaType_Video,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;

use crate::color::{bgra_to_nv12_into, scale_bgra_fit_letterbox};
use crate::detector::{
    classify_backend, detect_hardware, rank_encoders, CodecKind, DetectedEncoder, EncoderBackend,
};
use crate::gpu_processor::GpuVideoProcessor;
use crate::mf_common::{
    create_compressed_video_media_type, create_d3d11_dxgi_manager, create_nv12_media_type,
    ensure_mf_initialized, D3dDeviceBundle,
};

// Standard Windows CodecAPI GUIDs (defined explicitly so we never rely on missing feature flags)
const CODECAPI_AVENC_COMMON_RATE_CONTROL_MODE: GUID =
    GUID::from_u128(0x1c0608e9_370c_4710_8a58_cb6181c42423);
const CODECAPI_AVENC_COMMON_MEAN_BIT_RATE: GUID =
    GUID::from_u128(0xf7222374_2144_4815_b550_a37f8e12ee52);
const CODECAPI_AVENC_COMMON_MAX_BIT_RATE: GUID =
    GUID::from_u128(0x9651eae4_39b9_4ebf_85ef_d7f444ec7465);
const CODECAPI_AVENC_COMMON_LOW_LATENCY: GUID =
    GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);
const CODECAPI_AVENC_MPV_GOP_SIZE: GUID =
    GUID::from_u128(0x95f31b26_95a4_41aa_9303_246a7fc6eef1);
const CODECAPI_AVENC_MPV_DEFAULT_B_PICTURE_COUNT: GUID =
    GUID::from_u128(0x8d390aac_dc5c_4200_b57f_814d04babab2);
const CODECAPI_AVENC_VIDEO_FORCE_KEY_FRAME: GUID =
    GUID::from_u128(0x398c1b98_8353_475a_9ef2_8f265d260345);

const RATE_CONTROL_CBR: u32 = 0;
const RATE_CONTROL_UNCONSTRAINED_VBR: u32 = 2;

#[derive(Debug, Clone)]
pub struct EncoderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub max_bitrate_kbps: u32,
    pub keyframe_interval_secs: u32,
    pub low_latency: bool,
    pub rate_control: RateControlMode,
    pub codec_pref: VideoCodecPreference,
    pub force_backend: Option<EncoderBackend>,
}

#[derive(Debug, Clone)]
pub struct EncodedPacket {
    pub data: Vec<u8>,
    pub timestamp_us: u64,
    pub is_keyframe: bool,
    pub codec: CodecKind,
}

pub struct VideoEncoder {
    config: EncoderConfig,
    active: DetectedEncoder,
    transform: IMFTransform,
    event_gen: Option<IMFMediaEventGenerator>,
    codec_api: Option<ICodecAPI>,
    _d3d_bundle: Option<Arc<D3dDeviceBundle>>,
    gpu_processor: Option<GpuVideoProcessor>,
    d3d11_input_supported: bool,
    mft_provides_output_samples: bool,
    need_input_count: usize,
    scaled_bgra: Vec<u8>,
    frame_duration_100ns: i64,
}

unsafe impl Send for VideoEncoder {}

impl VideoEncoder {
    pub fn new(config: EncoderConfig) -> Result<Self> {
        Self::new_with_d3d(config, None)
    }

    pub fn new_with_d3d(
        config: EncoderConfig,
        shared_d3d: Option<Arc<D3dDeviceBundle>>,
    ) -> Result<Self> {
        let _ = ensure_mf_initialized()?;

        let report = detect_hardware();
        let mut candidates = rank_encoders(&report, config.codec_pref, config.force_backend);
        if candidates.is_empty() && config.force_backend.is_none() {
            candidates = rank_encoders(&report, VideoCodecPreference::Auto, None);
        }
        if candidates.is_empty() {
            return Err(anyhow!("No compatible H.264/HEVC encoder MFT found on this system"));
        }

        let mut errors = Vec::new();
        for candidate in candidates {
            match Self::try_init_candidate(&config, &candidate, shared_d3d.clone()) {
                Ok(enc) => {
                    info!(
                        "Initialized video encoder: {} ({:?}, {:?}, hw={})",
                        candidate.friendly_name,
                        candidate.backend,
                        candidate.codec,
                        candidate.is_hardware
                    );
                    return Ok(enc);
                }
                Err(err) => {
                    warn!(
                        "Failed to initialize encoder '{}': {err:#}. Trying next fallback...",
                        candidate.friendly_name
                    );
                    errors.push(format!("{}: {err:#}", candidate.friendly_name));
                }
            }
        }

        Err(anyhow!(
            "All video encoder candidates failed:\n{}",
            errors.join("\n")
        ))
    }

    pub fn active_info(&self) -> &DetectedEncoder {
        &self.active
    }

    pub fn config(&self) -> &EncoderConfig {
        &self.config
    }

    /// Dynamically adjust encoder bitrate mid-stream without restarting the MFT.
    pub fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) -> bool {
        let clamped = bitrate_kbps.max(200);
        self.config.bitrate_kbps = clamped;
        if self.config.rate_control == RateControlMode::Cbr || self.config.max_bitrate_kbps < clamped
        {
            self.config.max_bitrate_kbps = clamped;
        }
        let Some(api) = &self.codec_api else {
            return false;
        };
        let bps = clamped.saturating_mul(1000);
        let max_bps = self.config.max_bitrate_kbps.saturating_mul(1000);
        unsafe {
            let ok_mean = api
                .SetValue(&CODECAPI_AVENC_COMMON_MEAN_BIT_RATE, &VARIANT::from(bps))
                .is_ok();
            let _ = api.SetValue(&CODECAPI_AVENC_COMMON_MAX_BIT_RATE, &VARIANT::from(max_bps));
            ok_mean
        }
    }

    fn try_init_candidate(
        config: &EncoderConfig,
        candidate: &DetectedEncoder,
        shared_d3d: Option<Arc<D3dDeviceBundle>>,
    ) -> Result<Self> {
        let transform = activate_encoder_mft(candidate)?;

        // Unlock async MFT before touching media types
        if candidate.is_async {
            unsafe {
                if let Ok(attrs) = transform.GetAttributes() {
                    attrs
                        .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                        .context("Failed to unlock async MFT")?;
                }
            }
        }

        // Attach D3D11 DXGI manager for hardware MFTs
        let mut d3d_manager_ok = false;
        let d3d_bundle = if candidate.is_hardware {
            let bundle_opt = match shared_d3d {
                Some(b) => Some(b),
                None => match create_d3d11_dxgi_manager() {
                    Ok(b) => Some(Arc::new(b)),
                    Err(err) => {
                        warn!("D3D11 manager creation failed ({err:#}); continuing without DXGI manager");
                        None
                    }
                },
            };
            if let Some(bundle) = bundle_opt {
                unsafe {
                    let ptr = Interface::as_raw(&bundle.manager) as usize;
                    if transform
                        .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, ptr)
                        .is_ok()
                    {
                        d3d_manager_ok = true;
                    }
                }
                Some(bundle)
            } else {
                None
            }
        } else {
            None
        };

        let gpu_processor = if d3d_manager_ok {
            d3d_bundle.as_ref().and_then(|b| {
                GpuVideoProcessor::new(
                    b.device.clone(),
                    b.context.clone(),
                    config.width,
                    config.height,
                    config.fps,
                )
                .ok()
            })
        } else {
            None
        };
        let d3d11_input_supported = gpu_processor.is_some();

        let codec_api = transform.cast::<ICodecAPI>().ok();
        if let Some(api) = &codec_api {
            configure_codec_api(api, config);
        }

        let subtype = match candidate.codec {
            CodecKind::H264 => MFVideoFormat_H264,
            CodecKind::Hevc => MFVideoFormat_HEVC,
        };
        let bitrate_bps = config.bitrate_kbps.saturating_mul(1000);

        let output_mt = create_compressed_video_media_type(
            subtype,
            config.width,
            config.height,
            config.fps,
            Some(bitrate_bps),
        )?;
        unsafe {
            transform
                .SetOutputType(0, &output_mt, 0)
                .context("Encoder SetOutputType failed")?;
        }

        // Set NV12 input type (try matching MFT preferred NV12 type or direct NV12)
        let input_mt = find_or_build_nv12_input(&transform, config.width, config.height, config.fps)?;
        unsafe {
            transform
                .SetInputType(0, &input_mt, 0)
                .context("Encoder SetInputType failed")?;
        }

        // Re-apply low-latency & bitrate after media types (some MFTs reset defaults on SetOutputType)
        if let Some(api) = &codec_api {
            configure_codec_api(api, config);
        }

        let out_info = unsafe {
            transform
                .GetOutputStreamInfo(0)
                .context("GetOutputStreamInfo failed")?
        };
        let provides_flags =
            (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        let mft_provides_output_samples = (out_info.dwFlags & provides_flags) != 0;

        let event_gen = if candidate.is_async {
            Some(
                transform
                    .cast::<IMFMediaEventGenerator>()
                    .context("Async MFT missing IMFMediaEventGenerator")?,
            )
        } else {
            None
        };

        unsafe {
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .context("MFT_MESSAGE_NOTIFY_BEGIN_STREAMING failed")?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .context("MFT_MESSAGE_NOTIFY_START_OF_STREAM failed")?;
        }

        let frame_duration_100ns = (10_000_000i64 / config.fps.max(1) as i64).max(1);

        Ok(Self {
            config: config.clone(),
            active: candidate.clone(),
            transform,
            event_gen,
            codec_api,
            _d3d_bundle: d3d_bundle,
            gpu_processor,
            d3d11_input_supported,
            mft_provides_output_samples,
            need_input_count: 0,
            scaled_bgra: Vec::new(),
            frame_duration_100ns,
        })
    }

    pub fn supports_d3d11_input(&self) -> bool {
        self.d3d11_input_supported && self.gpu_processor.is_some()
    }

    pub fn last_sdr_texture(&self) -> Option<ID3D11Texture2D> {
        self.gpu_processor
            .as_ref()
            .and_then(GpuVideoProcessor::last_sdr_texture)
    }

    /// Zero-readback GPU encode: tone-maps HDR (if needed), scales with aspect-preserving letterbox,
    /// converts BGRA->NV12 on GPU via `ID3D11VideoProcessor`, and submits an `IMFSample` backed directly
    /// by the VRAM `ID3D11Texture2D` via `MFCreateDXGISurfaceBuffer`.
    pub fn encode_d3d11_texture(
        &mut self,
        src_tex: &ID3D11Texture2D,
        src_w: u32,
        src_h: u32,
        sdr_white_mult: f32,
        timestamp_us: u64,
        force_keyframe: bool,
    ) -> Result<Vec<EncodedPacket>> {
        let nv12_tex = {
            let vp = self
                .gpu_processor
                .as_mut()
                .context("GPU VideoProcessor not available on this encoder")?;
            vp.convert_to_nv12(src_tex, src_w, src_h, sdr_white_mult)?
        };

        if force_keyframe {
            if let Some(api) = &self.codec_api {
                unsafe {
                    let val = VARIANT::from(1u32);
                    let _ = api.SetValue(&CODECAPI_AVENC_VIDEO_FORCE_KEY_FRAME, &val);
                }
            }
        }

        let sample = create_nv12_sample_from_dxgi_surface(
            &nv12_tex,
            (timestamp_us as i64) * 10,
            self.frame_duration_100ns,
        )?;

        let mut packets = Vec::new();
        if self.event_gen.is_some() {
            self.feed_async(&sample, &mut packets)?;
        } else {
            self.feed_sync(&sample, &mut packets)?;
        }

        Ok(packets)
    }

    pub fn encode_bgra(
        &mut self,
        bgra: &[u8],
        src_w: u32,
        src_h: u32,
        timestamp_us: u64,
        force_keyframe: bool,
    ) -> Result<Vec<EncodedPacket>> {
        let dst_w = self.config.width as usize;
        let dst_h = self.config.height as usize;

        let src_bgra = if src_w == self.config.width && src_h == self.config.height {
            bgra
        } else {
            scale_bgra_fit_letterbox(
                bgra,
                src_w as usize,
                src_h as usize,
                dst_w,
                dst_h,
                &mut self.scaled_bgra,
            );
            &self.scaled_bgra
        };

        if force_keyframe {
            if let Some(api) = &self.codec_api {
                unsafe {
                    let val = VARIANT::from(1u32);
                    let _ = api.SetValue(&CODECAPI_AVENC_VIDEO_FORCE_KEY_FRAME, &val);
                }
            }
        }

        let sample = create_nv12_sample_from_bgra(
            src_bgra,
            dst_w,
            dst_h,
            (timestamp_us as i64) * 10,
            self.frame_duration_100ns,
        )?;

        let mut packets = Vec::new();
        if self.event_gen.is_some() {
            self.feed_async(&sample, &mut packets)?;
        } else {
            self.feed_sync(&sample, &mut packets)?;
        }

        Ok(packets)
    }

    pub fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        let mut packets = Vec::new();
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        }

        if let Some(eg) = self.event_gen.clone() {
            for _ in 0..256 {
                let ev = unsafe { eg.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) };
                let Ok(ev) = ev else {
                    break;
                };
                let ev_type = unsafe { ev.GetType().unwrap_or(0) };
                if ev_type == METransformHaveOutput.0 as u32 {
                    self.drain_output_packets(&mut packets, true)?;
                } else if ev_type == METransformDrainComplete.0 as u32 {
                    break;
                }
            }
        } else {
            self.drain_output_packets(&mut packets, false)?;
        }

        Ok(packets)
    }

    fn feed_sync(&mut self, sample: &IMFSample, packets: &mut Vec<EncodedPacket>) -> Result<()> {
        unsafe {
            match self.transform.ProcessInput(0, sample, 0) {
                Ok(()) => {}
                Err(e) if e.code() == windows::Win32::Media::MediaFoundation::MF_E_NOTACCEPTING => {
                    self.drain_output_packets(packets, false)?;
                    self.transform
                        .ProcessInput(0, sample, 0)
                        .context("Sync ProcessInput failed after drain")?;
                }
                Err(e) => return Err(e).context("Sync ProcessInput failed"),
            }
        }
        self.drain_output_packets(packets, false)?;
        Ok(())
    }

    fn feed_async(&mut self, sample: &IMFSample, packets: &mut Vec<EncodedPacket>) -> Result<()> {
        let eg = self.event_gen.as_ref().unwrap().clone();

        // 1. Drain any immediately available events without blocking
        self.poll_async_events(&eg, true, packets)?;

        // 2. Wait until MFT signals it can accept an input sample
        let mut guard = 0;
        while self.need_input_count == 0 && guard < 128 {
            guard += 1;
            self.poll_async_events(&eg, false, packets)?;
        }
        if self.need_input_count == 0 {
            return Err(anyhow!("Async MFT did not request input within event limit"));
        }

        unsafe {
            self.transform
                .ProcessInput(0, sample, 0)
                .context("Async ProcessInput failed")?;
        }
        self.need_input_count -= 1;

        // 3. Collect any immediate output or check once if output is ready
        self.poll_async_events(&eg, true, packets)?;
        if packets.is_empty() && self.need_input_count == 0 {
            self.poll_async_events(&eg, false, packets)?;
        }

        Ok(())
    }

    fn poll_async_events(
        &mut self,
        eg: &IMFMediaEventGenerator,
        non_blocking: bool,
        packets: &mut Vec<EncodedPacket>,
    ) -> Result<()> {
        let flags = if non_blocking {
            MF_EVENT_FLAG_NO_WAIT
        } else {
            MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)
        };
        loop {
            let ev = unsafe { eg.GetEvent(flags) };
            let ev = match ev {
                Ok(e) => e,
                Err(_) => break,
            };
            let ev_type = unsafe { ev.GetType().unwrap_or(0) };
            if ev_type == METransformNeedInput.0 as u32 {
                self.need_input_count += 1;
                if !non_blocking {
                    break;
                }
            } else if ev_type == METransformHaveOutput.0 as u32 {
                self.drain_output_packets(packets, true)?;
                if !non_blocking {
                    break;
                }
            } else if ev_type == METransformDrainComplete.0 as u32 {
                break;
            }
            if !non_blocking {
                break;
            }
        }
        Ok(())
    }

    fn drain_output_packets(
        &mut self,
        packets: &mut Vec<EncodedPacket>,
        single_output_only: bool,
    ) -> Result<()> {
        loop {
            let mut out_sample: Option<IMFSample> = None;
            if !self.mft_provides_output_samples {
                let sample = unsafe { MFCreateSample()? };
                let out_info = unsafe { self.transform.GetOutputStreamInfo(0)? };
                let buf_size = out_info.cbSize.max(512 * 1024);
                let mem_buf = unsafe { MFCreateMemoryBuffer(buf_size)? };
                unsafe { sample.AddBuffer(&mem_buf)? };
                out_sample = Some(sample);
            }

            let mut out_buf = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(out_sample),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            };
            let mut status: u32 = 0;

            let hr = unsafe {
                self.transform
                    .ProcessOutput(0, std::slice::from_mut(&mut out_buf), &mut status)
            };

            let produced_sample = std::mem::ManuallyDrop::into_inner(out_buf.pSample);
            let _produced_events = std::mem::ManuallyDrop::into_inner(out_buf.pEvents);

            match hr {
                Ok(()) => {
                    if let Some(sample) = produced_sample {
                        if let Some(pkt) = extract_encoded_packet(&sample, self.active.codec)? {
                            packets.push(pkt);
                        }
                    }
                    if single_output_only {
                        break;
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                    break;
                }
                Err(e) => {
                    return Err(e).context("Encoder ProcessOutput failed");
                }
            }
        }
        Ok(())
    }
}

fn activate_encoder_mft(candidate: &DetectedEncoder) -> Result<IMFTransform> {
    let subtype = match candidate.codec {
        CodecKind::H264 => MFVideoFormat_H264,
        CodecKind::Hevc => MFVideoFormat_HEVC,
    };
    let output_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };
    let flags = MFT_ENUM_FLAG_HARDWARE
        | MFT_ENUM_FLAG_ASYNCMFT
        | MFT_ENUM_FLAG_SYNCMFT
        | MFT_ENUM_FLAG_SORTANDFILTER;

    unsafe {
        let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count: u32 = 0;
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            None,
            Some(&output_info),
            &mut activates_ptr,
            &mut count,
        )
        .context("MFTEnumEx failed")?;

        if activates_ptr.is_null() || count == 0 {
            return Err(anyhow!("MFTEnumEx returned 0 encoders"));
        }

        let mut found: Option<IMFTransform> = None;
        let slice = std::slice::from_raw_parts_mut(activates_ptr, count as usize);
        for slot in slice.iter() {
            let Some(activate) = slot.as_ref() else {
                continue;
            };
            let name = read_attr_string(activate, &MFT_FRIENDLY_NAME_Attribute).unwrap_or_default();
            let clsid = activate
                .GetGUID(&MFT_TRANSFORM_CLSID_Attribute)
                .map(|g| format!("{g:?}"))
                .unwrap_or_default();

            let matches_clsid = !candidate.clsid.is_empty() && clsid == candidate.clsid;
            let matches_name = name == candidate.friendly_name
                && classify_backend(&name) == candidate.backend;

            if (matches_clsid || matches_name) && found.is_none() {
                if let Ok(t) = activate.ActivateObject::<IMFTransform>() {
                    found = Some(t);
                }
            }
        }

        for slot in slice.iter_mut() {
            drop(slot.take());
        }
        CoTaskMemFree(Some(activates_ptr.cast()));

        found.context("Matching encoder IMFActivate failed to activate")
    }
}

fn read_attr_string(attrs: &IMFAttributes, key: &GUID) -> Option<String> {
    unsafe {
        let mut ptr = windows::core::PWSTR::null();
        let mut len: u32 = 0;
        if attrs.GetAllocatedString(key, &mut ptr, &mut len).is_ok() && !ptr.is_null() {
            let slice = std::slice::from_raw_parts(ptr.0, len as usize);
            let s = String::from_utf16_lossy(slice);
            CoTaskMemFree(Some(ptr.0.cast()));
            Some(s)
        } else {
            None
        }
    }
}

fn find_or_build_nv12_input(
    transform: &IMFTransform,
    width: u32,
    height: u32,
    fps: u32,
) -> Result<IMFMediaType> {
    let custom = create_nv12_media_type(width, height, fps)?;
    unsafe {
        let mut idx = 0u32;
        while let Ok(avail) = transform.GetInputAvailableType(0, idx) {
            if let Ok(sub) = avail.GetGUID(&windows::Win32::Media::MediaFoundation::MF_MT_SUBTYPE) {
                if sub == windows::Win32::Media::MediaFoundation::MFVideoFormat_NV12 {
                    let _ = avail.SetUINT64(
                        &windows::Win32::Media::MediaFoundation::MF_MT_FRAME_SIZE,
                        crate::mf_common::pack_u32_pair(width, height),
                    );
                    let _ = avail.SetUINT64(
                        &windows::Win32::Media::MediaFoundation::MF_MT_FRAME_RATE,
                        crate::mf_common::pack_u32_pair(fps.max(1), 1),
                    );
                    let _ = avail.SetUINT32(
                        &windows::Win32::Media::MediaFoundation::MF_MT_DEFAULT_STRIDE,
                        width,
                    );
                    return Ok(avail);
                }
            }
            idx += 1;
        }
        let _ = MF_E_NO_MORE_TYPES;
    }
    Ok(custom)
}

fn configure_codec_api(api: &ICodecAPI, config: &EncoderConfig) {
    unsafe {
        let rc_mode = match config.rate_control {
            RateControlMode::Cbr => RATE_CONTROL_CBR,
            RateControlMode::Vbr => RATE_CONTROL_UNCONSTRAINED_VBR,
        };
        let _ = api.SetValue(&CODECAPI_AVENC_COMMON_RATE_CONTROL_MODE, &VARIANT::from(rc_mode));
        let _ = api.SetValue(
            &CODECAPI_AVENC_COMMON_MEAN_BIT_RATE,
            &VARIANT::from(config.bitrate_kbps.saturating_mul(1000)),
        );
        let _ = api.SetValue(
            &CODECAPI_AVENC_COMMON_MAX_BIT_RATE,
            &VARIANT::from(config.max_bitrate_kbps.saturating_mul(1000)),
        );
        let _ = api.SetValue(
            &CODECAPI_AVENC_COMMON_LOW_LATENCY,
            &VARIANT::from(config.low_latency),
        );
        if config.low_latency {
            let _ = api.SetValue(
                &CODECAPI_AVENC_MPV_DEFAULT_B_PICTURE_COUNT,
                &VARIANT::from(0u32),
            );
        }
        let gop = config.fps.saturating_mul(config.keyframe_interval_secs).max(1);
        let _ = api.SetValue(&CODECAPI_AVENC_MPV_GOP_SIZE, &VARIANT::from(gop));
    }
}

fn create_nv12_sample_from_bgra(
    bgra: &[u8],
    width: usize,
    height: usize,
    sample_time_100ns: i64,
    duration_100ns: i64,
) -> Result<IMFSample> {
    let nv12_len = width * height * 3 / 2;
    unsafe {
        let sample = MFCreateSample().context("MFCreateSample failed")?;
        let buffer: IMFMediaBuffer =
            MFCreateMemoryBuffer(nv12_len as u32).context("MFCreateMemoryBuffer failed")?;

        let mut ptr: *mut u8 = std::ptr::null_mut();
        buffer.Lock(&mut ptr, None, None).context("Buffer Lock failed")?;
        let dst = std::slice::from_raw_parts_mut(ptr, nv12_len);
        bgra_to_nv12_into(bgra, width, height, dst);
        buffer.Unlock()?;
        buffer.SetCurrentLength(nv12_len as u32)?;

        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(sample_time_100ns)?;
        sample.SetSampleDuration(duration_100ns)?;
        Ok(sample)
    }
}

fn create_nv12_sample_from_dxgi_surface(
    nv12_tex: &ID3D11Texture2D,
    sample_time_100ns: i64,
    duration_100ns: i64,
) -> Result<IMFSample> {
    unsafe {
        let sample = MFCreateSample().context("MFCreateSample failed")?;
        let buffer: IMFMediaBuffer = MFCreateDXGISurfaceBuffer(
            &ID3D11Texture2D::IID,
            nv12_tex,
            0,
            false,
        )
        .context("MFCreateDXGISurfaceBuffer failed")?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(sample_time_100ns)?;
        sample.SetSampleDuration(duration_100ns)?;
        Ok(sample)
    }
}

fn extract_encoded_packet(sample: &IMFSample, codec: CodecKind) -> Result<Option<EncodedPacket>> {
    unsafe {
        let buf = sample
            .ConvertToContiguousBuffer()
            .context("ConvertToContiguousBuffer failed")?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len: u32 = 0;
        buf.Lock(&mut ptr, None, Some(&mut len))
            .context("Output buffer Lock failed")?;
        let data = if len > 0 && !ptr.is_null() {
            std::slice::from_raw_parts(ptr, len as usize).to_vec()
        } else {
            Vec::new()
        };
        buf.Unlock()?;

        if data.is_empty() {
            return Ok(None);
        }

        let ts_100ns = sample.GetSampleTime().unwrap_or(0).max(0) as u64;
        let clean_point = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
        let is_keyframe = clean_point || is_annexb_keyframe(&data, codec);

        Ok(Some(EncodedPacket {
            data,
            timestamp_us: ts_100ns / 10,
            is_keyframe,
            codec,
        }))
    }
}

/// Scans an Annex-B bitstream for IDR / SPS / VPS NAL units.
pub fn is_annexb_keyframe(data: &[u8], codec: CodecKind) -> bool {
    let mut i = 0usize;
    while i + 3 < data.len() {
        let sc_len = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else if i + 4 < data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            4
        } else {
            i += 1;
            continue;
        };

        let nal_pos = i + sc_len;
        if nal_pos < data.len() {
            let header = data[nal_pos];
            match codec {
                CodecKind::H264 => {
                    let nal_type = header & 0x1F;
                    if nal_type == 5 || nal_type == 7 {
                        return true;
                    }
                }
                CodecKind::Hevc => {
                    let nal_type = (header >> 1) & 0x3F;
                    if matches!(nal_type, 19 | 20 | 21 | 32) {
                        return true;
                    }
                }
            }
        }
        i = nal_pos + 1;
    }
    false
}
