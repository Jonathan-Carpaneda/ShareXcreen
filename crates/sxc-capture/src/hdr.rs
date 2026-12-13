use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};

/// Queries the Windows "SDR content brightness" multiplier for the given GDI display name
/// (e.g. `\\.\DISPLAY1`). Windows reports `SDRWhiteLevel` as `nits / 80 * 1000`.
/// Falls back to `3.0` (240 nits) if the display does not expose a custom level.
pub fn query_sdr_white_multiplier(gdi_device_name: &str) -> f32 {
    unsafe {
        let mut path_count: u32 = 0;
        let mut mode_count: u32 = 0;
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
            .0
            != 0
        {
            return 3.0;
        }
        if path_count == 0 {
            return 3.0;
        }

        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
        .0
            != 0
        {
            return 3.0;
        }

        for path in &paths[..path_count as usize] {
            let mut src_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: path.sourceInfo.adapterId,
                    id: path.sourceInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut src_name.header) != 0 {
                continue;
            }
            let end = src_name
                .viewGdiDeviceName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(src_name.viewGdiDeviceName.len());
            let dev = OsString::from_wide(&src_name.viewGdiDeviceName[..end])
                .to_string_lossy()
                .into_owned();
            if !dev.eq_ignore_ascii_case(gdi_device_name) {
                continue;
            }

            let mut sdr_white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                    size: std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: path.targetInfo.id,
                },
                SDRWhiteLevel: 0,
            };
            if DisplayConfigGetDeviceInfo(&mut sdr_white.header) == 0 && sdr_white.SDRWhiteLevel > 0 {
                return (sdr_white.SDRWhiteLevel as f32 / 1000.0).clamp(1.0, 12.0);
            }
        }
    }
    3.0
}

/// Decodes IEEE-754 half-precision (`binary16`) bit patterns into `f32`.
#[inline]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits & 0x8000) as u32) << 16;
    let exp = ((bits >> 10) & 0x1F) as u32;
    let mant = (bits & 0x03FF) as u32;

    let f32_bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            // Subnormal: normalize mantissa
            let mut m = mant;
            let mut e = 127 - 14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03FF;
            sign | ((e as u32) << 23) | (m << 13)
        }
    } else if exp == 31 {
        // Inf or NaN
        sign | 0x7F80_0000 | (mant << 13)
    } else {
        let e = exp + (127 - 15);
        sign | (e << 23) | (mant << 13)
    };

    f32::from_bits(f32_bits)
}

#[inline]
fn tonemap_linear_to_srgb_u8(linear_sdr_normalized: f32) -> u8 {
    if linear_sdr_normalized.is_nan() || linear_sdr_normalized <= 0.0 {
        return 0;
    }
    // C1-continuous soft-knee highlight compression: preserves SDR accurately up to 0.80
    // and smoothly rolls off HDR/RTX HDR highlights into [0.80..1.0].
    let mapped = if linear_sdr_normalized <= 0.80 {
        linear_sdr_normalized
    } else {
        let d = linear_sdr_normalized - 0.80;
        0.80 + 0.20 * (d / (d + 0.20))
    }
    .clamp(0.0, 1.0);

    let srgb = if mapped <= 0.003_130_8 {
        mapped * 12.92
    } else {
        1.055 * mapped.powf(1.0 / 2.4) - 0.055
    };
    (srgb.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Precomputed lookup tables converting scRGB (`RGBA16F`) or HDR10 PQ (`R10G10B10A2`)
/// directly to 8-bit SDR sRGB BGRA with zero per-pixel floating-point math.
pub struct HdrToSdrLut {
    f16_to_srgb: Box<[u8; 65536]>,
    pq10_to_srgb: [u8; 1024],
}

impl HdrToSdrLut {
    pub fn new(sdr_white_multiplier: f32) -> Self {
        let mult = sdr_white_multiplier.clamp(1.0, 12.0);
        let mut f16_to_srgb: Box<[u8; 65536]> = vec![0u8; 65536]
            .into_boxed_slice()
            .try_into()
            .expect("65536 elements");

        for (bits_idx, slot) in f16_to_srgb.iter_mut().enumerate() {
            let v = f16_to_f32(bits_idx as u16);
            *slot = if v.is_nan() || v <= 0.0 {
                0
            } else if v.is_infinite() {
                255
            } else {
                tonemap_linear_to_srgb_u8(v / mult)
            };
        }

        const M1: f64 = 0.1593017578125;
        const M2: f64 = 78.84375;
        const C1: f64 = 0.8359375;
        const C2: f64 = 18.8515625;
        const C3: f64 = 18.6875;

        let mut pq10_to_srgb = [0u8; 1024];
        let sdr_white_nits = (mult as f64) * 80.0;
        for (code, slot) in pq10_to_srgb.iter_mut().enumerate() {
            let n = (code as f64) / 1023.0;
            let np = n.powf(1.0 / M2);
            let num = (np - C1).max(0.0);
            let den = (C2 - C3 * np).max(1e-6);
            let nits = (num / den).powf(1.0 / M1) * 10000.0;
            let x = (nits / sdr_white_nits) as f32;
            *slot = tonemap_linear_to_srgb_u8(x);
        }

        Self {
            f16_to_srgb,
            pq10_to_srgb,
        }
    }

    #[inline]
    pub fn convert_rgba16f_row_to_bgra8(&self, src_row: &[u8], dst_row: &mut [u8], width: usize) {
        let lut = &*self.f16_to_srgb;
        let max_px = width.min(src_row.len() / 8).min(dst_row.len() / 4);
        for x in 0..max_px {
            let si = x * 8;
            let di = x * 4;
            let r = u16::from_le_bytes([src_row[si], src_row[si + 1]]);
            let g = u16::from_le_bytes([src_row[si + 2], src_row[si + 3]]);
            let b = u16::from_le_bytes([src_row[si + 4], src_row[si + 5]]);
            dst_row[di] = lut[b as usize];
            dst_row[di + 1] = lut[g as usize];
            dst_row[di + 2] = lut[r as usize];
            dst_row[di + 3] = 255;
        }
    }

    #[inline]
    pub fn convert_r10g10b10a2_row_to_bgra8(&self, src_row: &[u8], dst_row: &mut [u8], width: usize) {
        let pq = &self.pq10_to_srgb;
        let max_px = width.min(src_row.len() / 4).min(dst_row.len() / 4);
        for x in 0..max_px {
            let i = x * 4;
            let px = u32::from_le_bytes([src_row[i], src_row[i + 1], src_row[i + 2], src_row[i + 3]]);
            let r = (px & 0x3FF) as usize;
            let g = ((px >> 10) & 0x3FF) as usize;
            let b = ((px >> 20) & 0x3FF) as usize;
            dst_row[i] = pq[b];
            dst_row[i + 1] = pq[g];
            dst_row[i + 2] = pq[r];
            dst_row[i + 3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[inline]
    fn f32_to_f16_simple(v: f32) -> u16 {
        let bits = v.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exp = ((bits >> 23) & 0xFF) as i32;
        let mant = bits & 0x007F_FFFF;
        if exp == 0 {
            return sign;
        }
        let new_exp = exp - 127 + 15;
        if new_exp >= 31 {
            return sign | 0x7C00;
        }
        if new_exp <= 0 {
            return sign;
        }
        sign | ((new_exp as u16) << 10) | ((mant >> 13) as u16)
    }

    #[test]
    fn f16_to_f32_handles_zero_one_subnormal_and_hdr_peaks() {
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert!((f16_to_f32(0x3C00) - 1.0).abs() < 1e-6);
        assert!((f16_to_f32(0x4900) - 10.0).abs() < 1e-4);
        let sub = f16_to_f32(0x0001);
        assert!(sub > 0.0 && sub < 1e-6);
    }

    #[test]
    fn hdr_lut_preserves_sdr_and_tonemaps_hdr_peaks_without_clipping() {
        // SDR white = 3.0 (240 nits)
        let lut = HdrToSdrLut::new(3.0);
        let sdr_half = f32_to_f16_simple(1.5);
        let sdr_white = f32_to_f16_simple(3.0);
        let hdr_bright = f32_to_f16_simple(6.0);
        let hdr_peak = f32_to_f16_simple(12.0);

        let out_half = lut.f16_to_srgb[sdr_half as usize];
        let out_white = lut.f16_to_srgb[sdr_white as usize];
        let out_bright = lut.f16_to_srgb[hdr_bright as usize];
        let out_peak = lut.f16_to_srgb[hdr_peak as usize];

        // scRGB 1.5 (normalized 0.5) stays well below white (~188 in sRGB)
        assert!((175..=198).contains(&out_half), "out_half={out_half}");
        // Highlights roll off smoothly and monotonically instead of blowing out to pure 255
        assert!(out_white > out_half);
        assert!(out_bright > out_white);
        assert!(out_peak >= out_bright);
        assert!(out_white < 252, "Expected soft-knee highlight headroom, got {out_white}");
    }

    #[test]
    fn rgba16f_row_conversion_produces_expected_bgra_order() {
        let lut = HdrToSdrLut::new(1.0);
        let r_f16 = f32_to_f16_simple(1.0).to_le_bytes();
        let g_f16 = f32_to_f16_simple(0.25).to_le_bytes();
        let b_f16 = f32_to_f16_simple(0.0).to_le_bytes();
        let a_f16 = f32_to_f16_simple(1.0).to_le_bytes();
        let src = [
            r_f16[0], r_f16[1], g_f16[0], g_f16[1], b_f16[0], b_f16[1], a_f16[0], a_f16[1],
        ];
        let mut dst = [0u8; 4];
        lut.convert_rgba16f_row_to_bgra8(&src, &mut dst, 1);

        assert_eq!(dst[0], 0); // Blue
        assert!(dst[1] > 100 && dst[1] < 170); // Green (~137)
        assert!(dst[2] >= 240); // Red (~245)
        assert_eq!(dst[3], 255); // Opaque alpha
    }
}
