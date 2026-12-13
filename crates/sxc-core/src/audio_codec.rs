//! Pure-Rust IMA-ADPCM audio codec with per-packet independent headers
//! so any packet can be decoded cleanly even after packet loss.

const INDEX_TABLE: [i8; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

#[derive(Debug, Clone, Copy, Default)]
struct AdpcmChannelState {
    predictor: i32,
    step_index: usize,
}

impl AdpcmChannelState {
    fn encode_sample(&mut self, sample: i16) -> u8 {
        let step = STEP_TABLE[self.step_index];
        let mut diff = sample as i32 - self.predictor;
        let mut nibble = 0u8;
        if diff < 0 {
            nibble = 8;
            diff = -diff;
        }

        let mut delta = step >> 3;
        if diff >= step {
            nibble |= 4;
            diff -= step;
            delta += step;
        }
        if diff >= (step >> 1) {
            nibble |= 2;
            diff -= step >> 1;
            delta += step >> 1;
        }
        if diff >= (step >> 2) {
            nibble |= 1;
            delta += step >> 2;
        }

        if (nibble & 8) != 0 {
            self.predictor -= delta;
        } else {
            self.predictor += delta;
        }
        self.predictor = self.predictor.clamp(-32768, 32767);

        let next_idx = self.step_index as isize + INDEX_TABLE[nibble as usize] as isize;
        self.step_index = next_idx.clamp(0, 88) as usize;
        nibble & 0x0F
    }

    fn decode_nibble(&mut self, nibble: u8) -> i16 {
        let step = STEP_TABLE[self.step_index];
        let mut delta = step >> 3;
        if (nibble & 4) != 0 {
            delta += step;
        }
        if (nibble & 2) != 0 {
            delta += step >> 1;
        }
        if (nibble & 1) != 0 {
            delta += step >> 2;
        }

        if (nibble & 8) != 0 {
            self.predictor -= delta;
        } else {
            self.predictor += delta;
        }
        self.predictor = self.predictor.clamp(-32768, 32767);

        let next_idx = self.step_index as isize + INDEX_TABLE[(nibble & 0x0F) as usize] as isize;
        self.step_index = next_idx.clamp(0, 88) as usize;
        self.predictor as i16
    }
}

/// Encodes interleaved PCM16 samples (`channels` = 1 or 2) into an independently decodable IMA-ADPCM packet.
/// Packet format:
/// - For each channel: `[predictor: i16 LE, step_index: u8, reserved: u8]` (4 bytes per channel)
///   using the first sample per channel as the initial predictor.
/// - Remaining samples packed as 4-bit nibbles (low nibble first, channel-interleaved per sample pair).
pub fn encode_ima_adpcm(pcm: &[i16], channels: u16) -> Vec<u8> {
    let ch = channels.clamp(1, 2) as usize;
    let total_frames = pcm.len() / ch;
    if total_frames == 0 {
        return Vec::new();
    }

    let mut states = vec![AdpcmChannelState::default(); ch];
    let mut out = Vec::with_capacity(ch * 4 + (pcm.len() / 2) + 2);

    // Emit per-channel header with frame 0 as initial predictor and estimated initial step_index
    for (c, state) in states.iter_mut().enumerate() {
        let initial = pcm[c];
        let initial_step_idx = if total_frames > 1 {
            let diff = (pcm[ch + c] as i32 - initial as i32).abs();
            STEP_TABLE
                .iter()
                .position(|&s| s >= diff.max(7))
                .unwrap_or(88)
        } else {
            0
        };
        state.predictor = initial as i32;
        state.step_index = initial_step_idx;
        out.extend_from_slice(&initial.to_le_bytes());
        out.push(initial_step_idx as u8);
        out.push(0); // reserved
    }

    // Encode remaining samples (from frame 1 onward) sequentially into nibbles
    let mut pending_low: Option<u8> = None;
    for frame in 1..total_frames {
        for (c, state) in states.iter_mut().enumerate() {
            let sample = pcm[frame * ch + c];
            let nibble = state.encode_sample(sample);
            match pending_low {
                None => pending_low = Some(nibble),
                Some(low) => {
                    out.push((nibble << 4) | (low & 0x0F));
                    pending_low = None;
                }
            }
        }
    }
    if let Some(low) = pending_low {
        out.push(low & 0x0F);
    }

    out
}

/// Decodes an IMA-ADPCM packet back into interleaved PCM16 samples.
/// `frame_samples` is the number of frames per channel originally encoded.
pub fn decode_ima_adpcm(data: &[u8], channels: u16, frame_samples: usize) -> Vec<i16> {
    let ch = channels.clamp(1, 2) as usize;
    if frame_samples == 0 || data.len() < ch * 4 {
        return Vec::new();
    }

    let mut states = vec![AdpcmChannelState::default(); ch];
    let mut out = Vec::with_capacity(frame_samples * ch);

    for (c, state) in states.iter_mut().enumerate() {
        let base = c * 4;
        let initial = i16::from_le_bytes([data[base], data[base + 1]]);
        let step_idx = (data[base + 2] as usize).min(88);
        state.predictor = initial as i32;
        state.step_index = step_idx;
        out.push(initial);
    }

    let payload = &data[ch * 4..];
    let total_remaining = (frame_samples - 1) * ch;

    for (nibble_idx, idx) in (0..total_remaining).enumerate() {
        let c = idx % ch;
        let byte_idx = nibble_idx / 2;
        if byte_idx >= payload.len() {
            break;
        }
        let byte = payload[byte_idx];
        let nibble = if nibble_idx.is_multiple_of(2) {
            byte & 0x0F
        } else {
            (byte >> 4) & 0x0F
        };
        out.push(states[c].decode_nibble(nibble));
    }

    out
}

#[inline]
pub fn f32_to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

#[inline]
pub fn i16_to_f32(sample: i16) -> f32 {
    sample as f32 / 32768.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compute_snr_db(orig: &[i16], decoded: &[i16]) -> f64 {
        assert_eq!(orig.len(), decoded.len());
        let mut signal_pow = 0.0f64;
        let mut noise_pow = 0.0f64;
        for (&o, &d) in orig.iter().zip(decoded.iter()) {
            let of = o as f64;
            let err = of - (d as f64);
            signal_pow += of * of;
            noise_pow += err * err;
        }
        if noise_pow <= 1e-9 {
            return 120.0;
        }
        10.0 * (signal_pow / noise_pow).log10()
    }

    #[test]
    fn ima_adpcm_mono_sine_roundtrip_high_snr_and_ratio() {
        let frames = 960; // 20ms @ 48kHz
        let mut pcm = Vec::with_capacity(frames);
        for i in 0..frames {
            let t = i as f64 / 48_000.0;
            let s = (2.0 * std::f64::consts::PI * 440.0 * t).sin() * 18_000.0;
            pcm.push(s.round() as i16);
        }

        let encoded = encode_ima_adpcm(&pcm, 1);
        let decoded = decode_ima_adpcm(&encoded, 1, frames);

        assert_eq!(decoded.len(), pcm.len());
        let raw_bytes = pcm.len() * 2;
        let ratio = raw_bytes as f64 / encoded.len() as f64;
        assert!(ratio > 3.8, "Expected ~4:1 compression, got {ratio:.2}x");

        let snr = compute_snr_db(&pcm, &decoded);
        assert!(snr > 30.0, "Expected SNR > 30 dB, got {snr:.2} dB");
    }

    #[test]
    fn ima_adpcm_stereo_sine_roundtrip_and_packet_independence() {
        let frames = 960;
        let mut pkt1 = Vec::with_capacity(frames * 2);
        let mut pkt2 = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t1 = i as f64 / 48_000.0;
            let l1 = ((2.0 * std::f64::consts::PI * 330.0 * t1).sin() * 16_000.0) as i16;
            let r1 = ((2.0 * std::f64::consts::PI * 660.0 * t1).sin() * 14_000.0) as i16;
            pkt1.push(l1);
            pkt1.push(r1);

            let t2 = (i + frames * 5) as f64 / 48_000.0;
            let l2 = ((2.0 * std::f64::consts::PI * 440.0 * t2).sin() * 20_000.0) as i16;
            let r2 = ((2.0 * std::f64::consts::PI * 880.0 * t2).sin() * 12_000.0) as i16;
            pkt2.push(l2);
            pkt2.push(r2);
        }

        let enc1 = encode_ima_adpcm(&pkt1, 2);
        let enc2 = encode_ima_adpcm(&pkt2, 2);

        // Decode packet 2 independently (simulating loss of packet 1)
        let dec1 = decode_ima_adpcm(&enc1, 2, frames);
        let dec2 = decode_ima_adpcm(&enc2, 2, frames);

        assert_eq!(dec1.len(), pkt1.len());
        assert_eq!(dec2.len(), pkt2.len());
        assert!(compute_snr_db(&pkt1, &dec1) > 30.0);
        assert!(compute_snr_db(&pkt2, &dec2) > 30.0);
    }

    #[test]
    fn f32_i16_conversion_clamps_properly() {
        assert_eq!(f32_to_i16(1.5), 32767);
        assert_eq!(f32_to_i16(-1.5), -32767);
        assert_eq!(f32_to_i16(0.0), 0);
        assert!((i16_to_f32(16384) - 0.5).abs() < 1e-4);
    }
}
