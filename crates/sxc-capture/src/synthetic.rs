use anyhow::Result;
use std::sync::Arc;

use crate::dxgi::{CapturedFrame, ScreenCaptureSource};

/// Deterministic synthetic BGRA frame generator for headless & automated end-to-end tests.
pub struct TestPatternCapturer {
    width: u32,
    height: u32,
    fps: u32,
    frame_idx: u64,
}

impl TestPatternCapturer {
    pub fn new(width: u32, height: u32, fps: u32) -> Self {
        Self {
            width: (width & !1).max(64),
            height: (height & !1).max(64),
            fps: fps.max(1),
            frame_idx: 0,
        }
    }
}

impl ScreenCaptureSource for TestPatternCapturer {
    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn next_frame(&mut self, _timeout_ms: u32) -> Result<Option<CapturedFrame>> {
        let w = self.width;
        let h = self.height;
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let bar_x = ((self.frame_idx * 17) % w as u64) as u32;

        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let (r, g, b) = if (x as i32 - bar_x as i32).abs() < 8 {
                    (250u8, 250u8, 250u8)
                } else {
                    match (x < w / 2, y < h / 2) {
                        (true, true) => (220, 40, 40),
                        (false, true) => (40, 210, 50),
                        (true, false) => (40, 80, 220),
                        (false, false) => (230, 190, 40),
                    }
                };
                bgra[idx] = b;
                bgra[idx + 1] = g;
                bgra[idx + 2] = r;
                bgra[idx + 3] = 255;
            }
        }

        let ts_us = self.frame_idx * (1_000_000 / self.fps as u64);
        self.frame_idx += 1;

        Ok(Some(CapturedFrame {
            bgra: Arc::new(bgra),
            width: w,
            height: h,
            timestamp_us: ts_us,
            is_duplicate: false,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sxc_codec::{EncoderConfig, VideoDecoder, VideoEncoder};
    use sxc_core::profiles::{RateControlMode, VideoCodecPreference};

    #[test]
    fn test_pattern_feeds_encoder_and_decoder_cleanly() {
        let w = 640u32;
        let h = 360u32;
        let fps = 30u32;
        let mut cap = TestPatternCapturer::new(w, h, fps);
        let mut enc = VideoEncoder::new(EncoderConfig {
            width: w,
            height: h,
            fps,
            bitrate_kbps: 2_500,
            max_bitrate_kbps: 4_000,
            keyframe_interval_secs: 1,
            low_latency: true,
            rate_control: RateControlMode::Cbr,
            codec_pref: VideoCodecPreference::H264,
            force_backend: None,
        })
        .unwrap();
        let mut dec = VideoDecoder::new(enc.active_info().codec, w, h, fps).unwrap();

        let mut packets = Vec::new();
        for i in 0..8 {
            let frame = cap.next_frame(0).unwrap().unwrap();
            assert_eq!(frame.bgra.len(), (w * h * 4) as usize);
            packets.extend(
                enc.encode_bgra(&frame.bgra, frame.width, frame.height, frame.timestamp_us, i == 0)
                    .unwrap(),
            );
        }
        packets.extend(enc.flush().unwrap());
        assert!(!packets.is_empty());

        let mut decoded = Vec::new();
        for pkt in &packets {
            decoded.extend(dec.decode(&pkt.data, pkt.timestamp_us).unwrap());
        }
        decoded.extend(dec.flush().unwrap());
        assert!(decoded.len() >= 5);
        assert_eq!(decoded[0].width, w);
        assert_eq!(decoded[0].height, h);
    }
}
