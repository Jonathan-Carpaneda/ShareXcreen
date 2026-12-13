use anyhow::{anyhow, Context, Result};
use windows::core::{Interface, GUID};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::Media::MediaFoundation::{
    ICodecAPI, IMFActivate, IMFDXGIBuffer, IMFMediaBuffer, IMFSample, IMFTransform,
    MFCreateMemoryBuffer, MFCreateSample, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_HEVC,
    MFVideoFormat_NV12, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFMediaType_Video,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_SUBTYPE,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;

const MF_LOW_LATENCY_GUID: GUID = GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);
const MF_SA_D3D11_AWARE: GUID = GUID::from_u128(0x206b4fc8_fcf9_4c51_afe3_9764369e33a0);

use crate::color::nv12_to_rgba;
use crate::detector::CodecKind;
use crate::mf_common::{
    create_compressed_video_media_type, create_d3d11_dxgi_manager, create_nv12_media_type,
    ensure_mf_initialized, read_media_type_dimensions, D3dDeviceBundle, VideoMediaDimensions,
};

#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub timestamp_us: u64,
}

/// Decoded tight NV12 frame with separate Y (`width * height`) and interleaved UV (`width * height / 2`) planes.
#[derive(Debug, Clone)]
pub struct DecodedNv12Frame {
    pub y_plane: Vec<u8>,
    pub uv_plane: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub timestamp_us: u64,
}

impl DecodedNv12Frame {
    pub fn to_rgba(&self) -> DecodedFrame {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut nv12 = Vec::with_capacity(self.y_plane.len() + self.uv_plane.len());
        nv12.extend_from_slice(&self.y_plane);
        nv12.extend_from_slice(&self.uv_plane);
        let mut rgba = Vec::new();
        if w >= 2 && h >= 2 {
            nv12_to_rgba(&nv12, w, h, w, &mut rgba);
        }
        DecodedFrame {
            rgba,
            width: self.width,
            height: self.height,
            timestamp_us: self.timestamp_us,
        }
    }
}

pub struct VideoDecoder {
    codec: CodecKind,
    transform: IMFTransform,
    d3d_bundle: Option<D3dDeviceBundle>,
    staging_nv12: Option<ID3D11Texture2D>,
    width: u32,
    height: u32,
    coded_height: u32,
    stride: usize,
    mft_provides_output_samples: bool,
}

unsafe impl Send for VideoDecoder {}

impl VideoDecoder {
    pub fn new(codec: CodecKind, initial_width: u32, initial_height: u32, fps: u32) -> Result<Self> {
        let _ = ensure_mf_initialized()?;

        let subtype = match codec {
            CodecKind::H264 => MFVideoFormat_H264,
            CodecKind::Hevc => MFVideoFormat_HEVC,
        };

        if let Ok(dec) = Self::try_open(codec, subtype, initial_width, initial_height, fps, true) {
            return Ok(dec);
        }
        Self::try_open(codec, subtype, initial_width, initial_height, fps, false)
    }

    fn try_open(
        codec: CodecKind,
        subtype: GUID,
        initial_width: u32,
        initial_height: u32,
        fps: u32,
        try_d3d11: bool,
    ) -> Result<Self> {
        let transform = activate_decoder_mft(subtype)?;

        let mut d3d_bundle: Option<D3dDeviceBundle> = None;
        if try_d3d11 {
            let is_d3d11_aware = unsafe {
                transform
                    .GetAttributes()
                    .ok()
                    .and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).ok())
                    .unwrap_or(0)
                    != 0
            };
            if !is_d3d11_aware {
                return Err(anyhow!("Decoder MFT is not MF_SA_D3D11_AWARE"));
            }
            let bundle = create_d3d11_dxgi_manager()?;
            unsafe {
                let ptr = Interface::as_raw(&bundle.manager) as usize;
                transform
                    .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, ptr)
                    .context("Decoder MFT_MESSAGE_SET_D3D_MANAGER failed")?;
            }
            d3d_bundle = Some(bundle);
        }

        // Enable zero-reorder low-latency decoding when supported by the MFT
        unsafe {
            if let Ok(attrs) = transform.GetAttributes() {
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY_GUID, 1);
            }
            if let Ok(api) = transform.cast::<ICodecAPI>() {
                let _ = api.SetValue(&MF_LOW_LATENCY_GUID, &VARIANT::from(true));
            }
        }

        // For decoders: SetInputType FIRST, then SetOutputType!
        let in_mt = create_compressed_video_media_type(
            subtype,
            initial_width.max(64),
            initial_height.max(64),
            fps.max(1),
            None,
        )?;
        unsafe {
            transform
                .SetInputType(0, &in_mt, 0)
                .context("Decoder SetInputType failed")?;
        }

        let dims = select_nv12_output_type(&transform, initial_width, initial_height, fps)?;
        let out_info = unsafe { transform.GetOutputStreamInfo(0)? };
        let provides_flags =
            (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        let mft_provides_output_samples = (out_info.dwFlags & provides_flags) != 0;

        unsafe {
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .context("Decoder BEGIN_STREAMING failed")?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .context("Decoder START_OF_STREAM failed")?;
        }

        Ok(Self {
            codec,
            transform,
            d3d_bundle,
            staging_nv12: None,
            width: dims.display_width,
            height: dims.display_height,
            coded_height: dims.coded_height,
            stride: dims.stride,
            mft_provides_output_samples,
        })
    }

    pub fn codec(&self) -> CodecKind {
        self.codec
    }

    pub fn decode(&mut self, packet: &[u8], timestamp_us: u64) -> Result<Vec<DecodedFrame>> {
        let nv12_frames = self.decode_nv12(packet, timestamp_us)?;
        Ok(nv12_frames.into_iter().map(|f| f.to_rgba()).collect())
    }

    pub fn decode_nv12(&mut self, packet: &[u8], timestamp_us: u64) -> Result<Vec<DecodedNv12Frame>> {
        if packet.is_empty() {
            return Ok(Vec::new());
        }

        let sample = create_compressed_sample(packet, (timestamp_us as i64) * 10)?;
        unsafe {
            match self.transform.ProcessInput(0, &sample, 0) {
                Ok(()) => {}
                Err(e) if e.code() == windows::Win32::Media::MediaFoundation::MF_E_NOTACCEPTING => {
                    let mut frames = self.drain_outputs()?;
                    self.transform
                        .ProcessInput(0, &sample, 0)
                        .context("Decoder ProcessInput failed after drain")?;
                    frames.extend(self.drain_outputs()?);
                    return Ok(frames);
                }
                Err(e) => return Err(e).context("Decoder ProcessInput failed"),
            }
        }

        self.drain_outputs()
    }

    pub fn flush(&mut self) -> Result<Vec<DecodedFrame>> {
        let nv12_frames = self.flush_nv12()?;
        Ok(nv12_frames.into_iter().map(|f| f.to_rgba()).collect())
    }

    pub fn flush_nv12(&mut self) -> Result<Vec<DecodedNv12Frame>> {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        }
        self.drain_outputs()
    }

    fn drain_outputs(&mut self) -> Result<Vec<DecodedNv12Frame>> {
        let mut frames = Vec::new();
        loop {
            let mut out_sample: Option<IMFSample> = None;
            if !self.mft_provides_output_samples {
                let sample = unsafe { MFCreateSample()? };
                let out_info = unsafe { self.transform.GetOutputStreamInfo(0)? };
                let min_nv12 =
                    self.stride.max(self.width as usize) * (self.coded_height as usize) * 3 / 2;
                let buf_size = (out_info.cbSize as usize).max(min_nv12).max(256 * 1024);
                let mem_buf = unsafe { MFCreateMemoryBuffer(buf_size as u32)? };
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

            let produced = std::mem::ManuallyDrop::into_inner(out_buf.pSample);
            let _events = std::mem::ManuallyDrop::into_inner(out_buf.pEvents);

            match hr {
                Ok(()) => {
                    if let Some(sample) = produced {
                        if let Some(frame) = self.extract_decoded_nv12_frame(&sample)? {
                            frames.push(frame);
                        }
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let dims =
                        select_nv12_output_type(&self.transform, self.width, self.height, 30)?;
                    self.width = dims.display_width;
                    self.height = dims.display_height;
                    self.coded_height = dims.coded_height;
                    self.stride = dims.stride;
                    let out_info = unsafe { self.transform.GetOutputStreamInfo(0)? };
                    let provides_flags = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                        | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
                    self.mft_provides_output_samples = (out_info.dwFlags & provides_flags) != 0;
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                    break;
                }
                Err(e) => {
                    return Err(e).context("Decoder ProcessOutput failed");
                }
            }
        }
        Ok(frames)
    }

    fn ensure_staging_nv12(&mut self, width: u32, height: u32, format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT) -> Result<ID3D11Texture2D> {
        if let Some(tex) = &self.staging_nv12 {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { tex.GetDesc(&mut desc) };
            if desc.Width == width && desc.Height == height && desc.Format == format {
                return Ok(tex.clone());
            }
        }

        let bundle = self
            .d3d_bundle
            .as_ref()
            .context("Missing D3D11 bundle for staging decode readback")?;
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
            bundle
                .device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .context("CreateTexture2D(NV12 staging) failed")?;
        }
        let tex = tex.context("Missing NV12 staging texture")?;
        self.staging_nv12 = Some(tex.clone());
        Ok(tex)
    }

    fn extract_decoded_nv12_frame(&mut self, sample: &IMFSample) -> Result<Option<DecodedNv12Frame>> {
        let w = (self.width as usize) & !1;
        let h = (self.height as usize) & !1;

        if self.d3d_bundle.is_some() {
            if let Ok(buf) = unsafe { sample.GetBufferByIndex(0) } {
                if let Ok(dxgi_buf) = buf.cast::<IMFDXGIBuffer>() {
                    let mut tex_raw: *mut core::ffi::c_void = std::ptr::null_mut();
                    let got_tex = unsafe {
                        dxgi_buf
                            .GetResource(&ID3D11Texture2D::IID, &mut tex_raw)
                            .is_ok()
                            && !tex_raw.is_null()
                    };
                    if got_tex {
                        let gpu_tex = unsafe { ID3D11Texture2D::from_raw(tex_raw) };
                        if let Ok(subresource) = unsafe { dxgi_buf.GetSubresourceIndex() } {
                            let mut desc = D3D11_TEXTURE2D_DESC::default();
                            unsafe { gpu_tex.GetDesc(&mut desc) };
                            let staging =
                                self.ensure_staging_nv12(desc.Width, desc.Height, desc.Format)?;
                            let bundle = self.d3d_bundle.as_ref().unwrap();
                            unsafe {
                                bundle.context.CopySubresourceRegion(
                                    &staging,
                                    0,
                                    0,
                                    0,
                                    0,
                                    &gpu_tex,
                                    subresource,
                                    None,
                                );
                            }
                            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                            unsafe {
                                bundle
                                    .context
                                    .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                                    .context("Map decoded NV12 staging texture failed")?;
                            }

                            let planes = if w >= 2 && h >= 2 && !mapped.pData.is_null() {
                                let stride = mapped.RowPitch as usize;
                                let coded_h = desc.Height as usize;
                                let nv12_len = stride * coded_h * 3 / 2;
                                let nv12 = unsafe {
                                    std::slice::from_raw_parts(mapped.pData.cast::<u8>(), nv12_len)
                                };
                                copy_nv12_cropped_planes(nv12, w, h, coded_h, stride)
                            } else {
                                None
                            };
                            unsafe { bundle.context.Unmap(&staging, 0) };

                            if let Some((y_plane, uv_plane)) = planes {
                                let ts_100ns =
                                    unsafe { sample.GetSampleTime().unwrap_or(0) }.max(0) as u64;
                                return Ok(Some(DecodedNv12Frame {
                                    y_plane,
                                    uv_plane,
                                    width: w as u32,
                                    height: h as u32,
                                    timestamp_us: ts_100ns / 10,
                                }));
                            }
                            return Ok(None);
                        }
                    }
                }
            }
        }

        unsafe {
            let buf = sample
                .ConvertToContiguousBuffer()
                .context("Decoder ConvertToContiguousBuffer failed")?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut len: u32 = 0;
            buf.Lock(&mut ptr, None, Some(&mut len))?;
            if len == 0 || ptr.is_null() {
                buf.Unlock()?;
                return Ok(None);
            }

            let nv12 = std::slice::from_raw_parts(ptr, len as usize);
            let planes = if w >= 2 && h >= 2 {
                copy_nv12_cropped_planes(nv12, w, h, self.coded_height as usize, self.stride)
            } else {
                None
            };
            buf.Unlock()?;

            let Some((y_plane, uv_plane)) = planes else {
                return Ok(None);
            };

            let ts_100ns = sample.GetSampleTime().unwrap_or(0).max(0) as u64;
            Ok(Some(DecodedNv12Frame {
                y_plane,
                uv_plane,
                width: w as u32,
                height: h as u32,
                timestamp_us: ts_100ns / 10,
            }))
        }
    }
}

/// Copies a possibly strided/cropped NV12 buffer into tight `y_plane` (`width * height`)
/// and `uv_plane` (`width * (height / 2)`), ready for zero-overhead GPU GL texture upload.
pub fn copy_nv12_cropped_planes(
    nv12: &[u8],
    display_width: usize,
    display_height: usize,
    coded_height: usize,
    stride: usize,
) -> Option<(Vec<u8>, Vec<u8>)> {
    let w = display_width & !1;
    let h = display_height & !1;
    if w < 2 || h < 2 {
        return None;
    }
    let stride = stride.max(w);
    let coded_h = coded_height.max(h);
    let y_total = stride * coded_h;
    let uv_rows = h / 2;
    let needed = y_total + (uv_rows.saturating_sub(1) * stride) + w;
    if nv12.len() < needed {
        return None;
    }

    let y_len = w * h;
    let uv_len = w * uv_rows;
    let (y_plane, uv_plane) = if stride == w {
        (
            nv12[..y_len].to_vec(),
            nv12[y_total..y_total + uv_len].to_vec(),
        )
    } else {
        let mut y_out = Vec::with_capacity(y_len);
        for row in 0..h {
            let start = row * stride;
            y_out.extend_from_slice(&nv12[start..start + w]);
        }
        let mut uv_out = Vec::with_capacity(uv_len);
        for row in 0..uv_rows {
            let start = y_total + row * stride;
            uv_out.extend_from_slice(&nv12[start..start + w]);
        }
        (y_out, uv_out)
    };
    Some((y_plane, uv_plane))
}

fn activate_decoder_mft(subtype: windows::core::GUID) -> Result<IMFTransform> {
    let input_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };
    let flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;

    unsafe {
        let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count: u32 = 0;
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            flags,
            Some(&input_info),
            None,
            &mut activates_ptr,
            &mut count,
        )
        .context("Decoder MFTEnumEx failed")?;

        if activates_ptr.is_null() || count == 0 {
            return Err(anyhow!("No compatible video decoder MFT found"));
        }

        let mut found: Option<IMFTransform> = None;
        let slice = std::slice::from_raw_parts_mut(activates_ptr, count as usize);
        for slot in slice.iter() {
            if let Some(activate) = slot.as_ref() {
                if let Ok(t) = activate.ActivateObject::<IMFTransform>() {
                    found = Some(t);
                    break;
                }
            }
        }
        for slot in slice.iter_mut() {
            drop(slot.take());
        }
        CoTaskMemFree(Some(activates_ptr.cast()));

        found.context("Failed to activate video decoder MFT")
    }
}

fn select_nv12_output_type(
    transform: &IMFTransform,
    fallback_w: u32,
    fallback_h: u32,
    fps: u32,
) -> Result<VideoMediaDimensions> {
    unsafe {
        let mut idx = 0u32;
        while let Ok(avail) = transform.GetOutputAvailableType(0, idx) {
            if let Ok(sub) = avail.GetGUID(&MF_MT_SUBTYPE) {
                if sub == MFVideoFormat_NV12 {
                    transform
                        .SetOutputType(0, &avail, 0)
                        .context("Decoder SetOutputType(NV12) failed")?;
                    let current = transform.GetOutputCurrentType(0).unwrap_or(avail);
                    let mut dims = read_media_type_dimensions(&current);
                    if dims.display_width == 0 {
                        dims.display_width = fallback_w;
                    }
                    if dims.display_height == 0 {
                        dims.display_height = fallback_h;
                    }
                    if dims.coded_height == 0 {
                        dims.coded_height = dims.display_height;
                    }
                    return Ok(dims);
                }
            }
            idx += 1;
        }
    }

    let mt = create_nv12_media_type(fallback_w.max(64), fallback_h.max(64), fps.max(1))?;
    unsafe {
        transform
            .SetOutputType(0, &mt, 0)
            .context("Decoder fallback SetOutputType(NV12) failed")?;
    }
    Ok(VideoMediaDimensions {
        display_width: fallback_w,
        display_height: fallback_h,
        coded_height: fallback_h,
        stride: fallback_w as usize,
    })
}

fn create_compressed_sample(data: &[u8], sample_time_100ns: i64) -> Result<IMFSample> {
    unsafe {
        let sample = MFCreateSample()?;
        let buffer: IMFMediaBuffer = MFCreateMemoryBuffer(data.len() as u32)?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        buffer.Lock(&mut ptr, None, None)?;
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(data.len() as u32)?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(sample_time_100ns)?;
        Ok(sample)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detector::EncoderBackend;
    use crate::encoder::{EncoderConfig, VideoEncoder};
    use sxc_core::profiles::{RateControlMode, VideoCodecPreference};

    fn make_quadrant_bgra_frame(w: u32, h: u32, frame_idx: u32) -> Vec<u8> {
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let shift = ((frame_idx * 12) % 60) as u8;
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let (r, g, b) = match (x < w / 2, y < h / 2) {
                    (true, true) => (220u8, 30u8 + shift / 2, 30u8),
                    (false, true) => (30u8, 210u8, 40u8 + shift / 2),
                    (true, false) => (30u8 + shift / 2, 60u8, 220u8),
                    (false, false) => (230u8 - shift / 2, 230u8 - shift / 2, 230u8),
                };
                buf[idx] = b;
                buf[idx + 1] = g;
                buf[idx + 2] = r;
                buf[idx + 3] = 255;
            }
        }
        buf
    }

    fn run_encode_decode_roundtrip(force_backend: Option<EncoderBackend>) {
        let w = 640u32;
        let h = 360u32;
        let fps = 30u32;

        let mut encoder = VideoEncoder::new(EncoderConfig {
            width: w,
            height: h,
            fps,
            bitrate_kbps: 4_000,
            max_bitrate_kbps: 6_000,
            keyframe_interval_secs: 1,
            low_latency: true,
            rate_control: RateControlMode::Cbr,
            codec_pref: VideoCodecPreference::H264,
            force_backend,
        })
        .expect("VideoEncoder::new should succeed");

        println!(
            "Roundtrip test using encoder: {} ({:?})",
            encoder.active_info().friendly_name,
            encoder.active_info().backend
        );

        let mut decoder = VideoDecoder::new(encoder.active_info().codec, w, h, fps)
            .expect("VideoDecoder::new should succeed");

        let mut encoded_packets = Vec::new();
        for i in 0..15u32 {
            if i == 7 {
                let _ = encoder.set_bitrate_kbps(1_500);
                assert_eq!(encoder.config().bitrate_kbps, 1_500);
            }
            let bgra = make_quadrant_bgra_frame(w, h, i);
            let ts = (i as u64) * 33_333;
            let pkts = encoder
                .encode_bgra(&bgra, w, h, ts, i == 0)
                .expect("encode_bgra should succeed");
            encoded_packets.extend(pkts);
        }
        encoded_packets.extend(encoder.flush().expect("encoder flush should succeed"));

        assert!(
            !encoded_packets.is_empty(),
            "Expected non-empty encoded bitstream"
        );
        assert!(
            encoded_packets.iter().any(|p| p.is_keyframe),
            "Expected at least 1 keyframe"
        );
        assert!(
            encoded_packets.iter().any(|p| {
                p.data.windows(4).any(|win| win == [0, 0, 0, 1])
                    || p.data.windows(3).any(|win| win == [0, 0, 1])
            }),
            "Expected valid Annex-B NAL start codes"
        );

        let mut decoded_frames = Vec::new();
        for pkt in &encoded_packets {
            let frames = decoder
                .decode(&pkt.data, pkt.timestamp_us)
                .expect("decode should succeed");
            decoded_frames.extend(frames);
        }
        decoded_frames.extend(decoder.flush().expect("decoder flush should succeed"));

        assert!(
            decoded_frames.len() >= 10,
            "Expected at least 10 decoded frames, got {}",
            decoded_frames.len()
        );

        let last = decoded_frames.last().unwrap();
        assert_eq!(last.width, w);
        assert_eq!(last.height, h);
        assert_eq!(last.rgba.len(), (w * h * 4) as usize);

        // Verify top-left quadrant is predominantly red and top-right is predominantly green
        let tl = ((h / 4) * w + (w / 4)) as usize * 4;
        assert!(
            last.rgba[tl] > last.rgba[tl + 1] + 50 && last.rgba[tl] > last.rgba[tl + 2] + 50,
            "Top-left quadrant should be red, got RGB=({}, {}, {})",
            last.rgba[tl],
            last.rgba[tl + 1],
            last.rgba[tl + 2]
        );
        let tr = ((h / 4) * w + (w * 3 / 4)) as usize * 4;
        assert!(
            last.rgba[tr + 1] > last.rgba[tr] + 50 && last.rgba[tr + 1] > last.rgba[tr + 2] + 50,
            "Top-right quadrant should be green, got RGB=({}, {}, {})",
            last.rgba[tr],
            last.rgba[tr + 1],
            last.rgba[tr + 2]
        );
    }

    #[test]
    fn auto_hardware_h264_encode_decode_roundtrip() {
        run_encode_decode_roundtrip(None);
    }

    #[test]
    fn software_h264_fallback_encode_decode_roundtrip() {
        run_encode_decode_roundtrip(Some(EncoderBackend::SoftwareMf));
    }

    #[test]
    fn hardware_d3d11_zero_copy_encode_decode_roundtrip() {
        use crate::mf_common::create_d3d11_dxgi_manager;
        use std::sync::Arc;
        use windows::Win32::Graphics::Direct3D11::{
            ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
            D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
        };

        let Ok(d3d) = create_d3d11_dxgi_manager() else {
            println!("Skipping D3D11 zero-copy test: no D3D11 device.");
            return;
        };
        let d3d = Arc::new(d3d);

        let src_w = 1280u32;
        let src_h = 720u32;
        let high_w = 640u32;
        let high_h = 360u32;
        let low_w = 320u32;
        let low_h = 180u32;

        let mut high_enc = match VideoEncoder::new_with_d3d(
            EncoderConfig {
                width: high_w,
                height: high_h,
                fps: 30,
                bitrate_kbps: 2_500,
                max_bitrate_kbps: 4_000,
                keyframe_interval_secs: 1,
                low_latency: true,
                rate_control: RateControlMode::Cbr,
                codec_pref: VideoCodecPreference::H264,
                force_backend: None,
            },
            Some(Arc::clone(&d3d)),
        ) {
            Ok(e) if e.supports_d3d11_input() => e,
            _ => {
                println!("Skipping D3D11 zero-copy test: no hardware D3D11 MFT encoder available.");
                return;
            }
        };

        let mut low_enc = VideoEncoder::new_with_d3d(
            EncoderConfig {
                width: low_w,
                height: low_h,
                fps: 30,
                bitrate_kbps: 1_000,
                max_bitrate_kbps: 1_200,
                keyframe_interval_secs: 1,
                low_latency: true,
                rate_control: RateControlMode::Cbr,
                codec_pref: VideoCodecPreference::H264,
                force_backend: Some(high_enc.active_info().backend),
            },
            Some(Arc::clone(&d3d)),
        )
        .expect("Low D3D11 simulcast encoder should initialize");
        assert!(low_enc.supports_d3d11_input());

        let mut high_dec =
            VideoDecoder::new(high_enc.active_info().codec, high_w, high_h, 30).unwrap();
        let mut low_dec =
            VideoDecoder::new(low_enc.active_info().codec, low_w, low_h, 30).unwrap();

        let mut high_pkts = Vec::new();
        let mut low_pkts = Vec::new();
        for i in 0..12u32 {
            let bgra = make_quadrant_bgra_frame(src_w, src_h, i);
            let desc = D3D11_TEXTURE2D_DESC {
                Width: src_w,
                Height: src_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: bgra.as_ptr().cast(),
                SysMemPitch: src_w * 4,
                SysMemSlicePitch: 0,
            };
            let mut tex: Option<ID3D11Texture2D> = None;
            unsafe {
                d3d.device
                    .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
                    .unwrap();
            }
            let tex = tex.unwrap();
            let ts = (i as u64) * 33_333;
            high_pkts.extend(
                high_enc
                    .encode_d3d11_texture(&tex, src_w, src_h, 3.0, ts, i == 0)
                    .expect("High D3D11 zero-copy encode should succeed"),
            );
            let low_src = high_enc.last_sdr_texture().unwrap_or_else(|| tex.clone());
            low_pkts.extend(
                low_enc
                    .encode_d3d11_texture(&low_src, src_w, src_h, 3.0, ts, i == 0)
                    .expect("Low D3D11 simulcast encode should succeed"),
            );
        }
        high_pkts.extend(high_enc.flush().unwrap());
        low_pkts.extend(low_enc.flush().unwrap());

        let mut high_frames = Vec::new();
        for p in &high_pkts {
            high_frames.extend(high_dec.decode(&p.data, p.timestamp_us).unwrap());
        }
        high_frames.extend(high_dec.flush().unwrap());
        assert!(
            high_frames.len() >= 8,
            "Expected >= 8 High GPU-decoded frames, got {}",
            high_frames.len()
        );
        let last_h = high_frames.last().unwrap();
        let tl = ((high_h / 4) * high_w + (high_w / 4)) as usize * 4;
        assert!(
            last_h.rgba[tl] > last_h.rgba[tl + 1] + 40 && last_h.rgba[tl] > last_h.rgba[tl + 2] + 40,
            "GPU zero-copy High quadrant should preserve red, got RGB=({}, {}, {})",
            last_h.rgba[tl],
            last_h.rgba[tl + 1],
            last_h.rgba[tl + 2]
        );

        let mut low_frames = Vec::new();
        for p in &low_pkts {
            low_frames.extend(low_dec.decode(&p.data, p.timestamp_us).unwrap());
        }
        low_frames.extend(low_dec.flush().unwrap());
        assert!(
            low_frames.len() >= 8,
            "Expected >= 8 Low GPU-simulcast decoded frames, got {}",
            low_frames.len()
        );
        assert_eq!(low_frames.last().unwrap().width, low_w);
        assert_eq!(low_frames.last().unwrap().height, low_h);
    }

    #[test]
    fn decode_nv12_produces_valid_tight_y_and_uv_planes() {
        let w = 640u32;
        let h = 360u32;
        let fps = 30u32;

        let mut encoder = VideoEncoder::new(EncoderConfig {
            width: w,
            height: h,
            fps,
            bitrate_kbps: 2_000,
            max_bitrate_kbps: 3_000,
            keyframe_interval_secs: 1,
            low_latency: true,
            rate_control: RateControlMode::Cbr,
            codec_pref: VideoCodecPreference::H264,
            force_backend: None,
        })
        .expect("VideoEncoder::new should succeed");

        let mut decoder = VideoDecoder::new(encoder.active_info().codec, w, h, fps).unwrap();

        let mut pkts = Vec::new();
        for i in 0..8u32 {
            let bgra = make_quadrant_bgra_frame(w, h, i);
            pkts.extend(
                encoder
                    .encode_bgra(&bgra, w, h, (i as u64) * 33_333, i == 0)
                    .unwrap(),
            );
        }
        pkts.extend(encoder.flush().unwrap());

        let mut nv12_frames = Vec::new();
        for p in &pkts {
            nv12_frames.extend(decoder.decode_nv12(&p.data, p.timestamp_us).unwrap());
        }
        nv12_frames.extend(decoder.flush_nv12().unwrap());

        assert!(
            nv12_frames.len() >= 5,
            "Expected >= 5 NV12 frames, got {}",
            nv12_frames.len()
        );
        let last = nv12_frames.last().unwrap();
        assert_eq!(last.width, w);
        assert_eq!(last.height, h);
        assert_eq!(last.y_plane.len(), (w * h) as usize);
        assert_eq!(last.uv_plane.len(), (w * h / 2) as usize);
        let rgba_check = last.to_rgba();
        let tl = ((h / 4) * w + (w / 4)) as usize * 4;
        assert!(rgba_check.rgba[tl] > rgba_check.rgba[tl + 1] + 40);
    }
}
