/// Converts tight BGRA (`width * height * 4`) directly into a pre-allocated NV12 slice
/// (`nv12_out.len() >= width * height * 3 / 2`) using AVX2 SIMD when supported.
pub fn bgra_to_nv12_into(bgra: &[u8], width: usize, height: usize, nv12_out: &mut [u8]) {
    assert!(width >= 2 && width.is_multiple_of(2));
    assert!(height >= 2 && height.is_multiple_of(2));
    assert!(bgra.len() >= width * height * 4);
    assert!(nv12_out.len() >= width * height * 3 / 2);

    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            unsafe {
                bgra_to_nv12_avx2(bgra, width, height, nv12_out);
            }
            return;
        }
    }

    bgra_to_nv12_scalar(bgra, width, height, nv12_out);
}

/// Converts tight BGRA (`width * height * 4`) to tight NV12 (`width * height * 3 / 2`).
/// Uses BT.601 studio-range integer math matching Windows Media Foundation defaults,
/// runtime-dispatched to AVX2 SIMD when supported.
pub fn bgra_to_nv12(bgra: &[u8], width: usize, height: usize, nv12_out: &mut Vec<u8>) {
    let total_len = width * height * 3 / 2;
    if nv12_out.len() != total_len {
        nv12_out.resize(total_len, 0);
    }
    bgra_to_nv12_into(bgra, width, height, nv12_out);
}

#[inline]
fn bgra_pixel_y(b: i32, g: i32, r: i32) -> u8 {
    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(16, 235) as u8
}

/// Single-pass 2x2 block scalar kernel reading each BGRA pixel once.
pub(crate) fn bgra_to_nv12_scalar(bgra: &[u8], width: usize, height: usize, nv12_out: &mut [u8]) {
    let y_plane_len = width * height;
    let (y_plane, uv_plane) = nv12_out.split_at_mut(y_plane_len);
    let row_bytes = width * 4;

    for row_pair in 0..(height / 2) {
        let r0_start = (row_pair * 2) * row_bytes;
        let r1_start = r0_start + row_bytes;
        let row_bgra0 = &bgra[r0_start..r0_start + row_bytes];
        let row_bgra1 = &bgra[r1_start..r1_start + row_bytes];

        let y0_start = (row_pair * 2) * width;
        let y1_start = y0_start + width;
        let (y_top, y_bot_and_after) = y_plane.split_at_mut(y1_start);
        let row_y0 = &mut y_top[y0_start..y0_start + width];
        let row_y1 = &mut y_bot_and_after[..width];
        let uv_row = &mut uv_plane[row_pair * width..(row_pair + 1) * width];

        for col_pair in 0..(width / 2) {
            let col = col_pair * 2;
            let c0 = col * 4;

            let b00 = row_bgra0[c0] as i32;
            let g00 = row_bgra0[c0 + 1] as i32;
            let r00 = row_bgra0[c0 + 2] as i32;
            let b01 = row_bgra0[c0 + 4] as i32;
            let g01 = row_bgra0[c0 + 5] as i32;
            let r01 = row_bgra0[c0 + 6] as i32;

            let b10 = row_bgra1[c0] as i32;
            let g10 = row_bgra1[c0 + 1] as i32;
            let r10 = row_bgra1[c0 + 2] as i32;
            let b11 = row_bgra1[c0 + 4] as i32;
            let g11 = row_bgra1[c0 + 5] as i32;
            let r11 = row_bgra1[c0 + 6] as i32;

            row_y0[col] = bgra_pixel_y(b00, g00, r00);
            row_y0[col + 1] = bgra_pixel_y(b01, g01, r01);
            row_y1[col] = bgra_pixel_y(b10, g10, r10);
            row_y1[col + 1] = bgra_pixel_y(b11, g11, r11);

            let b = (b00 + b01 + b10 + b11 + 2) >> 2;
            let g = (g00 + g01 + g10 + g11 + 2) >> 2;
            let r = (r00 + r01 + r10 + r11 + 2) >> 2;

            let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
            uv_row[col] = u.clamp(16, 240) as u8;
            uv_row[col + 1] = v.clamp(16, 240) as u8;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn bgra_to_nv12_avx2(bgra: &[u8], width: usize, height: usize, nv12_out: &mut [u8]) {
    use std::arch::x86_64::*;

    let y_plane_len = width * height;
    let (y_plane, uv_plane) = nv12_out.split_at_mut(y_plane_len);

    let mask_ff = _mm256_set1_epi32(0xFF);
    let c66 = _mm256_set1_epi32(66);
    let c129 = _mm256_set1_epi32(129);
    let c25 = _mm256_set1_epi32(25);
    let c128 = _mm256_set1_epi32(128);
    let c16 = _mm256_set1_epi32(16);
    let c235 = _mm256_set1_epi32(235);

    let u_r = _mm256_set1_epi32(-38);
    let u_g = _mm256_set1_epi32(-74);
    let u_b = _mm256_set1_epi32(112);
    let v_r = _mm256_set1_epi32(112);
    let v_g = _mm256_set1_epi32(-94);
    let v_b = _mm256_set1_epi32(-18);
    let c2 = _mm256_set1_epi32(2);
    let c240 = _mm256_set1_epi32(240);

    let simd_cols = width & !7; // multiples of 8 pixels (even)

    for row_pair in 0..(height / 2) {
        let src_r0 = bgra.as_ptr().add((row_pair * 2) * width * 4);
        let src_r1 = src_r0.add(width * 4);
        let dst_y0 = y_plane.as_mut_ptr().add((row_pair * 2) * width);
        let dst_y1 = dst_y0.add(width);
        let dst_uv = uv_plane.as_mut_ptr().add(row_pair * width);

        let mut col = 0usize;
        while col < simd_cols {
            let px0 = _mm256_loadu_si256(src_r0.add(col * 4).cast());
            let px1 = _mm256_loadu_si256(src_r1.add(col * 4).cast());

            let b0 = _mm256_and_si256(px0, mask_ff);
            let g0 = _mm256_and_si256(_mm256_srli_epi32(px0, 8), mask_ff);
            let r0 = _mm256_and_si256(_mm256_srli_epi32(px0, 16), mask_ff);

            let b1 = _mm256_and_si256(px1, mask_ff);
            let g1 = _mm256_and_si256(_mm256_srli_epi32(px1, 8), mask_ff);
            let r1 = _mm256_and_si256(_mm256_srli_epi32(px1, 16), mask_ff);

            // Compute 8 Y0 and 8 Y1 values
            let sum_y0 = _mm256_add_epi32(
                _mm256_add_epi32(_mm256_mullo_epi32(c66, r0), _mm256_mullo_epi32(c129, g0)),
                _mm256_add_epi32(_mm256_mullo_epi32(c25, b0), c128),
            );
            let y0 = _mm256_min_epi32(
                c235,
                _mm256_max_epi32(c16, _mm256_add_epi32(_mm256_srai_epi32(sum_y0, 8), c16)),
            );

            let sum_y1 = _mm256_add_epi32(
                _mm256_add_epi32(_mm256_mullo_epi32(c66, r1), _mm256_mullo_epi32(c129, g1)),
                _mm256_add_epi32(_mm256_mullo_epi32(c25, b1), c128),
            );
            let y1 = _mm256_min_epi32(
                c235,
                _mm256_max_epi32(c16, _mm256_add_epi32(_mm256_srai_epi32(sum_y1, 8), c16)),
            );

            // Pack 8x i32 -> 8x u8 cleanly across 128-bit lanes
            let y0_16 = _mm256_permute4x64_epi64(_mm256_packs_epi32(y0, y0), 0xD8);
            let y0_8 = _mm256_packus_epi16(y0_16, y0_16);
            std::ptr::write_unaligned(dst_y0.add(col).cast::<u64>(), _mm256_extract_epi64(y0_8, 0) as u64);

            let y1_16 = _mm256_permute4x64_epi64(_mm256_packs_epi32(y1, y1), 0xD8);
            let y1_8 = _mm256_packus_epi16(y1_16, y1_16);
            std::ptr::write_unaligned(dst_y1.add(col).cast::<u64>(), _mm256_extract_epi64(y1_8, 0) as u64);

            // 2x2 block UV sums sit in even i32 lanes (0, 2, 4, 6)
            let b_v = _mm256_add_epi32(b0, b1);
            let g_v = _mm256_add_epi32(g0, g1);
            let r_v = _mm256_add_epi32(r0, r1);

            let b_avg = _mm256_srai_epi32(
                _mm256_add_epi32(_mm256_add_epi32(b_v, _mm256_srli_epi64(b_v, 32)), c2),
                2,
            );
            let g_avg = _mm256_srai_epi32(
                _mm256_add_epi32(_mm256_add_epi32(g_v, _mm256_srli_epi64(g_v, 32)), c2),
                2,
            );
            let r_avg = _mm256_srai_epi32(
                _mm256_add_epi32(_mm256_add_epi32(r_v, _mm256_srli_epi64(r_v, 32)), c2),
                2,
            );

            let sum_u = _mm256_add_epi32(
                _mm256_add_epi32(_mm256_mullo_epi32(u_r, r_avg), _mm256_mullo_epi32(u_g, g_avg)),
                _mm256_add_epi32(_mm256_mullo_epi32(u_b, b_avg), c128),
            );
            let u = _mm256_min_epi32(
                c240,
                _mm256_max_epi32(c16, _mm256_add_epi32(_mm256_srai_epi32(sum_u, 8), c128)),
            );

            let sum_v = _mm256_add_epi32(
                _mm256_add_epi32(_mm256_mullo_epi32(v_r, r_avg), _mm256_mullo_epi32(v_g, g_avg)),
                _mm256_add_epi32(_mm256_mullo_epi32(v_b, b_avg), c128),
            );
            let v = _mm256_min_epi32(
                c240,
                _mm256_max_epi32(c16, _mm256_add_epi32(_mm256_srai_epi32(sum_v, 8), c128)),
            );

            // Even lanes (0, 2, 4, 6) hold u_k and v_k; combine into [u_k, v_k] in low 16 bits of each u64 lane
            let uv_16 = _mm256_or_si256(_mm256_and_si256(u, mask_ff), _mm256_slli_epi32(_mm256_and_si256(v, mask_ff), 8));
            // Shuffle even 16-bit elements across each 128-bit lane -> compress to low 64 bits
            let uv_p32 = _mm256_shuffle_epi32(uv_16, 0xD8); // [lane0, lane2, ?, ?]
            let lo = _mm256_castsi256_si128(uv_p32);
            let hi = _mm256_extracti128_si256(uv_p32, 1);
            let packed_uv = _mm_packus_epi32(_mm_unpacklo_epi64(lo, hi), _mm_setzero_si128());
            std::ptr::write_unaligned(dst_uv.add(col).cast::<u64>(), _mm_cvtsi128_si64(packed_uv) as u64);

            col += 8;
        }

        // Scalar tail for non-multiple-of-8 even widths
        while col < width {
            let c0 = col * 4;
            let b00 = *src_r0.add(c0) as i32;
            let g00 = *src_r0.add(c0 + 1) as i32;
            let r00 = *src_r0.add(c0 + 2) as i32;
            let b01 = *src_r0.add(c0 + 4) as i32;
            let g01 = *src_r0.add(c0 + 5) as i32;
            let r01 = *src_r0.add(c0 + 6) as i32;

            let b10 = *src_r1.add(c0) as i32;
            let g10 = *src_r1.add(c0 + 1) as i32;
            let r10 = *src_r1.add(c0 + 2) as i32;
            let b11 = *src_r1.add(c0 + 4) as i32;
            let g11 = *src_r1.add(c0 + 5) as i32;
            let r11 = *src_r1.add(c0 + 6) as i32;

            *dst_y0.add(col) = bgra_pixel_y(b00, g00, r00);
            *dst_y0.add(col + 1) = bgra_pixel_y(b01, g01, r01);
            *dst_y1.add(col) = bgra_pixel_y(b10, g10, r10);
            *dst_y1.add(col + 1) = bgra_pixel_y(b11, g11, r11);

            let b = (b00 + b01 + b10 + b11 + 2) >> 2;
            let g = (g00 + g01 + g10 + g11 + 2) >> 2;
            let r = (r00 + r01 + r10 + r11 + 2) >> 2;

            let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
            *dst_uv.add(col) = u.clamp(16, 240) as u8;
            *dst_uv.add(col + 1) = v.clamp(16, 240) as u8;
            col += 2;
        }
    }
}

/// Converts NV12 (possibly with row `stride >= width`) to tight RGBA (`width * height * 4`).
pub fn nv12_to_rgba(
    nv12: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    rgba_out: &mut Vec<u8>,
) {
    nv12_to_rgba_cropped(nv12, width, height, height, stride, rgba_out);
}

/// Converts NV12 with explicit `coded_height` (where the UV plane starts at `stride * coded_height`)
/// and `display_width x display_height` visible region to tight RGBA, using AVX2 SIMD when available.
pub fn nv12_to_rgba_cropped(
    nv12: &[u8],
    display_width: usize,
    display_height: usize,
    coded_height: usize,
    stride: usize,
    rgba_out: &mut Vec<u8>,
) {
    let stride = stride.max(display_width);
    let coded_height = coded_height.max(display_height);
    let y_plane_size = stride * coded_height;
    let needed = y_plane_size + stride * (display_height / 2);
    let out_len = display_width * display_height * 4;
    if rgba_out.len() != out_len {
        rgba_out.resize(out_len, 255);
    }
    if nv12.len() < needed {
        rgba_out.fill(0);
        return;
    }

    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            unsafe {
                nv12_to_rgba_avx2(nv12, display_width, display_height, coded_height, stride, rgba_out);
            }
            return;
        }
    }

    nv12_to_rgba_scalar(nv12, display_width, display_height, coded_height, stride, rgba_out);
}

pub(crate) fn nv12_to_rgba_scalar(
    nv12: &[u8],
    display_width: usize,
    display_height: usize,
    coded_height: usize,
    stride: usize,
    rgba_out: &mut [u8],
) {
    let y_plane_size = stride * coded_height;
    let y_plane = &nv12[..y_plane_size];
    let uv_plane = &nv12[y_plane_size..];

    for row in 0..display_height {
        let y_row = &y_plane[row * stride..row * stride + display_width];
        let uv_row = &uv_plane[(row / 2) * stride..(row / 2) * stride + display_width];
        let out_row = &mut rgba_out[row * display_width * 4..(row + 1) * display_width * 4];

        for (col, &y_byte) in y_row.iter().enumerate().take(display_width) {
            let y = y_byte as i32;
            let uv_idx = col & !1;
            let u = uv_row[uv_idx] as i32 - 128;
            let v = uv_row[uv_idx + 1] as i32 - 128;

            let c = y - 16;
            let r = (298 * c + 409 * v + 128) >> 8;
            let g = (298 * c - 100 * u - 208 * v + 128) >> 8;
            let b = (298 * c + 516 * u + 128) >> 8;

            let dst = col * 4;
            out_row[dst] = r.clamp(0, 255) as u8;
            out_row[dst + 1] = g.clamp(0, 255) as u8;
            out_row[dst + 2] = b.clamp(0, 255) as u8;
            out_row[dst + 3] = 255;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn nv12_to_rgba_avx2(
    nv12: &[u8],
    display_width: usize,
    display_height: usize,
    coded_height: usize,
    stride: usize,
    rgba_out: &mut [u8],
) {
    use std::arch::x86_64::*;

    let y_plane_size = stride * coded_height;
    let y_ptr = nv12.as_ptr();
    let uv_ptr = y_ptr.add(y_plane_size);
    let out_ptr = rgba_out.as_mut_ptr();

    let c0 = _mm256_setzero_si256();
    let c255 = _mm256_set1_epi32(255);
    let c16 = _mm256_set1_epi32(16);
    let c128 = _mm256_set1_epi32(128);
    let c298 = _mm256_set1_epi32(298);
    let c409 = _mm256_set1_epi32(409);
    let c_neg100 = _mm256_set1_epi32(-100);
    let c_neg208 = _mm256_set1_epi32(-208);
    let c516 = _mm256_set1_epi32(516);
    let mask_ff = _mm256_set1_epi32(0xFF);
    let alpha_ff = _mm256_set1_epi32(0xFF00_0000_u32 as i32);

    let simd_cols = display_width & !7;

    for row in 0..display_height {
        let y_row = y_ptr.add(row * stride);
        let uv_row = uv_ptr.add((row / 2) * stride);
        let out_row = out_ptr.add(row * display_width * 4);

        let mut col = 0usize;
        while col < simd_cols {
            let y_u64 = std::ptr::read_unaligned(y_row.add(col).cast::<u64>());
            let uv_u64 = std::ptr::read_unaligned(uv_row.add(col).cast::<u64>());

            let y_vec = _mm256_cvtepu8_epi32(_mm_cvtsi64_si128(y_u64 as i64));
            let uv_128 = _mm_cvtsi64_si128(uv_u64 as i64);
            let uv_duped = _mm_unpacklo_epi16(uv_128, uv_128);
            let uv_vec = _mm256_cvtepu16_epi32(uv_duped);

            let c = _mm256_sub_epi32(y_vec, c16);
            let u = _mm256_sub_epi32(_mm256_and_si256(uv_vec, mask_ff), c128);
            let v = _mm256_sub_epi32(_mm256_srli_epi32(uv_vec, 8), c128);

            let y298 = _mm256_add_epi32(_mm256_mullo_epi32(c298, c), c128);
            let r = _mm256_min_epi32(
                c255,
                _mm256_max_epi32(c0, _mm256_srai_epi32(_mm256_add_epi32(y298, _mm256_mullo_epi32(c409, v)), 8)),
            );
            let g = _mm256_min_epi32(
                c255,
                _mm256_max_epi32(
                    c0,
                    _mm256_srai_epi32(
                        _mm256_add_epi32(
                            y298,
                            _mm256_add_epi32(_mm256_mullo_epi32(c_neg100, u), _mm256_mullo_epi32(c_neg208, v)),
                        ),
                        8,
                    ),
                ),
            );
            let b = _mm256_min_epi32(
                c255,
                _mm256_max_epi32(c0, _mm256_srai_epi32(_mm256_add_epi32(y298, _mm256_mullo_epi32(c516, u)), 8)),
            );

            let rgba = _mm256_or_si256(
                r,
                _mm256_or_si256(
                    _mm256_slli_epi32(g, 8),
                    _mm256_or_si256(_mm256_slli_epi32(b, 16), alpha_ff),
                ),
            );
            _mm256_storeu_si256(out_row.add(col * 4).cast(), rgba);
            col += 8;
        }

        while col < display_width {
            let y = *y_row.add(col) as i32;
            let uv_idx = col & !1;
            let u = *uv_row.add(uv_idx) as i32 - 128;
            let v = *uv_row.add(uv_idx + 1) as i32 - 128;

            let c = y - 16;
            let r = (298 * c + 409 * v + 128) >> 8;
            let g = (298 * c - 100 * u - 208 * v + 128) >> 8;
            let b = (298 * c + 516 * u + 128) >> 8;

            let dst = out_row.add(col * 4);
            *dst = r.clamp(0, 255) as u8;
            *dst.add(1) = g.clamp(0, 255) as u8;
            *dst.add(2) = b.clamp(0, 255) as u8;
            *dst.add(3) = 255;
            col += 1;
        }
    }
}

/// Bilinear scaling of BGRA frames into a centered aspect-preserving sub-rectangle with black bars
/// (letterbox / pillarbox) so non-16:9 captured windows never stretch or zoom.
pub fn scale_bgra_fit_letterbox(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    dst: &mut Vec<u8>,
) {
    let dst_len = dst_w * dst_h * 4;
    if dst.len() != dst_len {
        dst.resize(dst_len, 0);
    }

    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        dst.fill(0);
        return;
    }

    if src_w == dst_w && src_h == dst_h {
        dst.copy_from_slice(&src[..dst_len]);
        return;
    }

    let left_cross = src_w * dst_h;
    let right_cross = dst_w * src_h;
    if left_cross == right_cross {
        scale_bgra_bilinear(src, src_w, src_h, dst_w, dst_h, dst);
        return;
    }

    let (fit_w, fit_h) = if left_cross > right_cross {
        (dst_w, ((dst_w * src_h) / src_w).clamp(1, dst_h))
    } else {
        (((dst_h * src_w) / src_h).clamp(1, dst_w), dst_h)
    };
    let off_x = (dst_w - fit_w) / 2;
    let off_y = (dst_h - fit_h) / 2;

    dst.fill(0);
    scale_bgra_bilinear_into_region(src, src_w, src_h, fit_w, fit_h, dst, dst_w, off_x, off_y);
}

/// Bilinear scaling of BGRA frames. Fast pass-through copy when dimensions match,
/// with precomputed X coordinate LUT to avoid per-pixel divisions/branches.
pub fn scale_bgra_bilinear(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    dst: &mut Vec<u8>,
) {
    let dst_len = dst_w * dst_h * 4;
    if dst.len() != dst_len {
        dst.resize(dst_len, 0);
    }

    if src_w == dst_w && src_h == dst_h {
        dst.copy_from_slice(&src[..dst_len]);
        return;
    }

    scale_bgra_bilinear_into_region(src, src_w, src_h, dst_w, dst_h, dst, dst_w, 0, 0);
}

#[allow(clippy::too_many_arguments)]
fn scale_bgra_bilinear_into_region(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    fit_w: usize,
    fit_h: usize,
    dst: &mut [u8],
    dst_stride_px: usize,
    off_x: usize,
    off_y: usize,
) {
    let x_ratio = ((src_w - 1) << 16) / fit_w.max(1);
    let y_ratio = ((src_h - 1) << 16) / fit_h.max(1);

    let x_lut: Vec<(usize, usize, u32, u32)> = (0..fit_w)
        .map(|dx| {
            let sx_fp = dx * x_ratio;
            let sx = (sx_fp >> 16).min(src_w - 1);
            let sx_next = (sx + 1).min(src_w - 1);
            let x_diff = (sx_fp & 0xFFFF) as u32;
            let x_inv = 65536 - x_diff;
            (sx * 4, sx_next * 4, x_inv, x_diff)
        })
        .collect();

    for dy in 0..fit_h {
        let sy_fp = dy * y_ratio;
        let sy = (sy_fp >> 16).min(src_h - 1);
        let sy_next = (sy + 1).min(src_h - 1);
        let y_diff = (sy_fp & 0xFFFF) as u32;
        let y_inv = 65536 - y_diff;

        let srow0 = &src[sy * src_w * 4..(sy + 1) * src_w * 4];
        let srow1 = &src[sy_next * src_w * 4..(sy_next + 1) * src_w * 4];
        let row_start = (off_y + dy) * dst_stride_px * 4 + off_x * 4;
        let drow = &mut dst[row_start..row_start + fit_w * 4];

        for (dx, &(ox0, ox1, x_inv, x_diff)) in x_lut.iter().enumerate() {
            let out_i = dx * 4;
            for c in 0..4 {
                let top = ((srow0[ox0 + c] as u32 * x_inv) + (srow0[ox1 + c] as u32 * x_diff)) >> 16;
                let bot = ((srow1[ox0 + c] as u32 * x_inv) + (srow1[ox1 + c] as u32 * x_diff)) >> 16;
                drow[out_i + c] = ((top * y_inv + bot * y_diff) >> 16) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_nv12_rgba_roundtrip_low_error() {
        let w = 64usize;
        let h = 64usize;
        let mut bgra = vec![0u8; w * h * 4];
        // 4 solid quadrants: Red, Green, Blue, White
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) * 4;
                let (r, g, b) = match (x < w / 2, y < h / 2) {
                    (true, true) => (220u8, 30u8, 30u8),
                    (false, true) => (30u8, 210u8, 40u8),
                    (true, false) => (30u8, 60u8, 220u8),
                    (false, false) => (230u8, 230u8, 230u8),
                };
                bgra[idx] = b;
                bgra[idx + 1] = g;
                bgra[idx + 2] = r;
                bgra[idx + 3] = 255;
            }
        }

        let mut nv12 = Vec::new();
        bgra_to_nv12(&bgra, w, h, &mut nv12);
        assert_eq!(nv12.len(), w * h * 3 / 2);

        let mut rgba = Vec::new();
        nv12_to_rgba(&nv12, w, h, w, &mut rgba);
        assert_eq!(rgba.len(), w * h * 4);

        let mut total_err = 0u64;
        for i in 0..(w * h) {
            let b_orig = bgra[i * 4] as i32;
            let g_orig = bgra[i * 4 + 1] as i32;
            let r_orig = bgra[i * 4 + 2] as i32;

            let r_dec = rgba[i * 4] as i32;
            let g_dec = rgba[i * 4 + 1] as i32;
            let b_dec = rgba[i * 4 + 2] as i32;

            total_err += ((r_orig - r_dec).abs() + (g_orig - g_dec).abs() + (b_orig - b_dec).abs()) as u64;
        }
        let mean_err = total_err as f64 / (w * h * 3) as f64;
        assert!(mean_err < 4.0, "Mean roundtrip error too high: {mean_err:.2}");
    }

    #[test]
    fn scale_bgra_bilinear_resizes_1080p_to_720p() {
        let src_w = 1920;
        let src_h = 1080;
        let dst_w = 1280;
        let dst_h = 720;
        let mut src = vec![0u8; src_w * src_h * 4];
        for px in src.as_chunks_mut::<4>().0 {
            px[0] = 10;
            px[1] = 120;
            px[2] = 200;
            px[3] = 255;
        }

        let mut dst = Vec::new();
        scale_bgra_bilinear(&src, src_w, src_h, dst_w, dst_h, &mut dst);
        assert_eq!(dst.len(), dst_w * dst_h * 4);
        assert_eq!(&dst[0..4], &[10, 120, 200, 255]);
        assert_eq!(&dst[dst.len() - 4..], &[10, 120, 200, 255]);
    }

    #[test]
    fn avx2_matches_scalar_bgra_nv12_rgba() {
        // Non-multiple-of-8 width/height modulo 8 tail check (e.g. 642x362 -> 642 % 8 == 2)
        let w = 642usize;
        let h = 362usize;
        let mut bgra = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                bgra[i] = ((x * 3 + y * 5) & 0xFF) as u8;
                bgra[i + 1] = ((x * 7 + y * 2) & 0xFF) as u8;
                bgra[i + 2] = ((x * 11 + y * 13) & 0xFF) as u8;
                bgra[i + 3] = 255;
            }
        }

        let mut nv12_fast = Vec::new();
        let mut nv12_ref = vec![0u8; w * h * 3 / 2];
        bgra_to_nv12(&bgra, w, h, &mut nv12_fast);
        bgra_to_nv12_scalar(&bgra, w, h, &mut nv12_ref);
        assert_eq!(nv12_fast, nv12_ref);

        let mut rgba_fast = Vec::new();
        let mut rgba_ref = vec![0u8; w * h * 4];
        nv12_to_rgba_cropped(&nv12_fast, w, h, h, w, &mut rgba_fast);
        nv12_to_rgba_scalar(&nv12_fast, w, h, h, w, &mut rgba_ref);
        assert_eq!(rgba_fast, rgba_ref);
    }

    #[test]
    fn scale_bgra_fit_letterbox_preserves_aspect_with_black_bars() {
        // 1) Matching aspect ratio fills entire output with no black bars
        let mut src_16_9 = vec![0u8; 32 * 18 * 4];
        for px in src_16_9.as_chunks_mut::<4>().0 {
            *px = [50, 120, 210, 255];
        }
        let mut dst = Vec::new();
        scale_bgra_fit_letterbox(&src_16_9, 32, 18, 64, 36, &mut dst);
        assert_eq!(&dst[0..4], &[50, 120, 210, 255]);
        assert_eq!(&dst[dst.len() - 4..], &[50, 120, 210, 255]);

        // 2) 1:1 square into 2:1 (128x64) -> centered 64x64 content with 32px left/right black bars
        let mut src_sq = vec![0u8; 64 * 64 * 4];
        for px in src_sq.as_chunks_mut::<4>().0 {
            *px = [20, 180, 90, 255];
        }
        scale_bgra_fit_letterbox(&src_sq, 64, 64, 128, 64, &mut dst);
        assert_eq!(dst.len(), 128 * 64 * 4);
        // Top-left pillarbox bar pixel (x=10, y=32) must be black
        let bar_idx = (32 * 128 + 10) * 4;
        assert_eq!(&dst[bar_idx..bar_idx + 3], &[0, 0, 0]);
        // Center pixel (x=64, y=32) must preserve source color
        let center_idx = (32 * 128 + 64) * 4;
        assert_eq!(&dst[center_idx..center_idx + 4], &[20, 180, 90, 255]);
        // Right pillarbox bar pixel (x=118, y=32) must be black
        let right_bar_idx = (32 * 128 + 118) * 4;
        assert_eq!(&dst[right_bar_idx..right_bar_idx + 3], &[0, 0, 0]);
    }
}
